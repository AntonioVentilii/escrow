use candid::Principal;
use ic_cdk::api::{canister_self, time};

use super::{deals, disputes};
use crate::{
    api::deals::errors::EscrowError,
    ledger::{self, TransferLeg},
    memory::{deal_transfer_key, get_deal, lock_deal, next_deal_batch, with_deal},
    types::{
        deal::{Deal, DealFees, DealId, DealStatus, Signature},
        ledger_types::Account,
    },
    validation::{apply_expiry_policy, tally_signatures, SignatureTally},
};

/// Most expired deals one call handles, for the timer and for any caller of
/// `process_expired_deals`: a larger `limit` is lowered to this.
pub const MAX_EXPIRED_BATCH: u32 = 50;

/// Processes up to `limit` (at most [`MAX_EXPIRED_BATCH`]) expired funded
/// deals by dispatching them to the appropriate terminal flow. Each call
/// starts after the last deal of the previous one, so deals whose dispatch
/// keeps failing cannot hold back the others.
///
/// Two flows depending on whether the deal has a bound recipient:
///
/// - **Tip flow** (`recipient = None`): no signatures apply (signing is bound-deal-only). The deal
///   refunds to the payer — the same behaviour the canister has always had on tip expiry.
/// - **Bound deal**: the deal's expiry policy (`apply_expiry_policy`) fills in any `Empty`
///   signature (by default as `Yes`: the party that didn't act defaults to release); a signature a
///   party gave always stands. The resulting tally dispatches:
///   - both effective `Yes` → settle to recipient (via [`deals::execute_accept`] under a per-deal
///     lock; bypasses `validate_can_accept`'s expiry rejection — the sweep IS the canonical
///     post-expiry dispatcher).
///   - both `No` → abort (via [`deals::execute_refund`] with `target_status = Aborted`, same lock
///     pattern).
///   - mixed → auto-open a dispute (via [`disputes::open_post_expiry`], which bypasses the normal
///     `Expired` gate). The opener is the party whose effective signature is `No`. When too few
///     arbitrators are eligible to fill the deal's panel, the deal stays `Funded`, is marked with
///     `awaiting_arbitrators_since_ns`, and the next sweep tries again.
///
/// Safe to call repeatedly — idempotent and lock-guarded. Returns
/// the list of deal IDs that were successfully dispatched.
pub async fn process_expired(limit: u32) -> Result<Vec<DealId>, EscrowError> {
    let now = time();

    let expired_ids = next_deal_batch(limit.min(MAX_EXPIRED_BATCH), |d| {
        d.status == DealStatus::Funded && d.expires_at_ns <= now
    });

    let mut processed = Vec::new();

    for deal_id in expired_ids {
        if dispatch_one_expired(deal_id, now).await.is_ok() {
            processed.push(deal_id);
        }
    }

    Ok(processed)
}

/// Inspects a single expired `Funded` deal and routes it to the
/// terminal flow dictated by its signatures (bound deal) or directly
/// to refund (tip). Used by the sweep loop above and by
/// `services::deals::reclaim` for the bound-deal post-expiry path.
pub(crate) async fn dispatch_one_expired(deal_id: DealId, now: u64) -> Result<(), EscrowError> {
    let deal = get_deal(deal_id).ok_or(EscrowError::NotFound)?;

    // Concurrent flip after the snapshot was taken — nothing to do.
    if deal.status != DealStatus::Funded {
        return Err(EscrowError::AlreadyFinalised);
    }

    // A payout that stopped after its first transfer finishes as
    // recorded, whatever the signatures say now.
    if let Some(finished) = deals::finish_pending_payout(deal_id, canister_self(), now).await {
        return finished.map(|_| ());
    }

    // Tip flow: refund to payer (legacy behaviour). Signing is
    // disabled for tips so signatures are irrelevant here.
    if deal.recipient.is_none() {
        let _lock = lock_deal(deal_id)?;
        return try_refund_tip(deal_id).await;
    }

    // Bound deal: apply the deal's expiry policy + dispatch. The settle / abort
    // branches call the private `execute_*` helpers directly under
    // a freshly-acquired per-deal lock — going through the public
    // `deals::accept` would re-validate `validate_can_accept`, which
    // rejects expired deals. The expiry sweep IS the canonical
    // post-expiry dispatcher and must bypass that validator. (There
    // is no symmetric `deals::abort` public entry — abort is only
    // ever a consequence of mutual `No`, dispatched here from the
    // tally rather than as a standalone caller-facing primitive.)
    //
    // Mixed dispatches via `disputes::open_post_expiry`, which
    // already takes `allow_expired = true` and acquires its own
    // lock.
    let (eff_payer, eff_recipient) = apply_expiry_policy(
        deal.expiry_policy,
        &deal.payer_signature,
        &deal.recipient_signature,
    );
    match tally_signatures(&eff_payer, &eff_recipient) {
        SignatureTally::BothYes => {
            let recipient = deal.recipient.expect("bound deal in dispatch_one_expired");
            let _lock = lock_deal(deal_id)?;
            let result = deals::execute_accept(deal_id, &deal, recipient).await;
            result.map(|_| ())
        }
        SignatureTally::BothNo => {
            // Use the canister principal as the abort initiator —
            // neither party "won", the system is just dispatching
            // the agreed-upon outcome.
            let _lock = lock_deal(deal_id)?;
            let result =
                deals::execute_refund(deal_id, &deal, canister_self(), now, DealStatus::Aborted)
                    .await;
            result.map(|_| ())
        }
        SignatureTally::Mixed => {
            // The party whose effective signature is `No` is the
            // dispute's opener of record: the explicit `No`-signer, or
            // the silent party when the policy counts silence as `No`.
            let opener = no_signer_for_dispute(&eff_payer, &eff_recipient, &deal).ok_or(
                EscrowError::ValidationError("Mixed tally at expiry has no No-signer".to_owned()),
            )?;
            let opened = disputes::open_post_expiry(opener, deal_id, now).await;
            if matches!(opened, Err(EscrowError::InsufficientArbitrators { .. })) {
                mark_awaiting_arbitrators(deal_id, now);
            }
            opened.map(|_| ())
        }
        SignatureTally::Pending => Err(EscrowError::ValidationError(
            "apply_expiry_policy should never leave Pending".to_owned(),
        )),
    }
}

/// Records that the deal waits for arbitrators, keeping the time of
/// the first failed attempt; the first marking is a change of the
/// deal, so it also sets `updated_at_ns` / `updated_by` (the canister).
/// The deal stays `Funded` with its funds, and the next sweep tries
/// again with the deal's panel size: its locked `panel_size`, or the
/// canister default at that attempt when it has none, as for any
/// dispute. The panel is never shrunk below that.
fn mark_awaiting_arbitrators(deal_id: DealId, now: u64) {
    with_deal(deal_id, |d| {
        if d.awaiting_arbitrators_since_ns.is_none() {
            d.awaiting_arbitrators_since_ns = Some(now);
            d.updated_at_ns = Some(now);
            d.updated_by = Some(canister_self());
        }
    });
}

/// Returns the principal of the party who explicitly signed `No`
/// (i.e. the `Mixed` tally's dissenter). Used to attribute the
/// system-opened dispute to the right party in the audit trail.
///
/// Order of precedence is fixed (payer first, then recipient) — the
/// `Mixed` tally guarantees exactly one explicit `No`, so only one
/// branch matches. Returns `None` if neither side has a `No`
/// (defensive — `Mixed` shouldn't be reachable without one).
fn no_signer_for_dispute(
    payer_sig: &Signature,
    recipient_sig: &Signature,
    deal: &Deal,
) -> Option<Principal> {
    if matches!(payer_sig, Signature::No) {
        return deal.payer;
    }
    if matches!(recipient_sig, Signature::No) {
        return deal.recipient;
    }
    None
}

async fn try_refund_tip(deal_id: DealId) -> Result<(), EscrowError> {
    let (ledger_id, subaccount, payer, recipient, amount, fees) = with_deal(deal_id, |deal| {
        if deal.status != DealStatus::Funded {
            return Err(EscrowError::AlreadyFinalised);
        }
        let payer = deal.payer.ok_or(EscrowError::PayerNotSet)?;
        let ledger_id = deal.asset.as_icrc()?;
        Ok((
            ledger_id,
            deal.escrow_subaccount.clone(),
            payer,
            deal.recipient,
            deal.amount,
            deal.fees.clone(),
        ))
    })
    .ok_or(EscrowError::NotFound)??;

    // Auto-refund mirrors `execute_reclaim`'s fan-out:
    //   - Payer: `amount − EF − LF + (DC/2 − LF)` combined.
    //   - Recipient: `DC/2 − LF` separately.
    // `EF` stays in the deal subaccount as the operator's share.
    let ledger_fee = ledger::fee(ledger_id).await?;
    let (payer_refund, recipient_refund) = refund_amounts(amount, &fees, ledger_fee);

    let key = deal_transfer_key(deal_id, TransferLeg::RefundPayout, time())?;
    let refund_tx = ledger::transfer(
        ledger_id,
        Some(subaccount.clone()),
        Account {
            owner: payer,
            subaccount: None,
        },
        payer_refund,
        key,
    )
    .await?;

    if recipient_refund > 0 {
        if let Some(recipient) = recipient {
            let key = deal_transfer_key(deal_id, TransferLeg::RefundReserveReturn, time())?;
            ledger::transfer(
                ledger_id,
                Some(subaccount),
                Account {
                    owner: recipient,
                    subaccount: None,
                },
                recipient_refund,
                key,
            )
            .await?;
        }
    }

    let now = time();
    let canister = canister_self();
    with_deal(deal_id, |deal| {
        if deal.status == DealStatus::Funded {
            deal.status = DealStatus::Refunded;
            deal.refunded_at_ns = Some(now);
            deal.refund_tx = Some(refund_tx);
            deal.updated_at_ns = Some(now);
            deal.updated_by = Some(canister);
        }
    });

    Ok(())
}

/// Returns `(payer_refund, recipient_reserve_refund)` for a deal
/// being auto-refunded by the housekeeping sweep. Mirrors
/// `services::deals::execute_reclaim`'s split so manual and
/// automatic refunds agree on the math.
fn refund_amounts(amount: u128, fees: &DealFees, ledger_fee: u128) -> (u128, u128) {
    let reserve = fees.dispute_reserve_per_party;
    let payer_refund = amount
        .saturating_sub(fees.escrow_fee)
        .saturating_add(reserve)
        .saturating_sub(ledger_fee);
    let recipient_reserve_refund = reserve.saturating_sub(ledger_fee);
    (payer_refund, recipient_reserve_refund)
}

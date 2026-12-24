//! Ending a funded deal past its deadline.

use candid::Principal;
use ic_cdk::api::canister_self;

use super::{
    payout::{execute_refund, finish_pending_payout},
    signing::dispatch_tally,
};
use crate::{
    api::deals::{errors::EscrowError, results::DealView},
    memory::{get_deal as load_deal, lock_deal, with_deal},
    types::{
        deal::{DealId, DealStatus, Signature},
        dispute::DisputeOpening,
    },
    validation::{self},
};

pub async fn reclaim(
    caller: Principal,
    deal_id: DealId,
    now: u64,
) -> Result<DealView, EscrowError> {
    let deal = load_deal(deal_id).ok_or(EscrowError::NotFound)?;
    if deal.party(caller).is_some() {
        if let Some(finished) = finish_pending_payout(deal_id, caller).await {
            return finished;
        }
    }

    let already_done = validation::validate_can_reclaim(&deal, caller, now)?;
    if already_done {
        return Ok(DealView::from(&deal));
    }

    // Bound deals: route through the expiry dispatcher so a manual
    // `reclaim_deal` after expiry produces the same outcome as the
    // housekeeping sweep would. The deal's expiry policy fills in
    // any `Empty` signature first; under the default
    // `ReleaseToRecipient` (silence = release) the recipient
    // typically wins, NOT the payer, unlike the legacy
    // `reclaim → Refunded` semantics. Without this routing a payer
    // could race the housekeeping sweep and unilaterally refund
    // themselves on a bound deal the policy was about to settle.
    //
    // Under the default policy the dispatch result depends on the
    // signature state (`RefundToPayer` counts `Empty` as `No`
    // instead, `OpenDispute` turns any silence into a dispute; see
    // `validation::apply_expiry_policy`):
    //   - both `Empty` → both auto-`Yes` → settle to recipient.
    //   - one party signed `Yes`, other `Empty` → both effective `Yes` → settle.
    //   - one party signed `No`, other `Empty` → mixed → auto-dispute.
    //   - both signed `No` → abort (refund to payer).
    //   - both signed `Yes` → settle.
    //
    // Tips (recipient unbound) keep the legacy unilateral refund
    // since signatures don't apply to tip flows.
    if deal.recipient.is_some() {
        return resolve_expired(deal_id, now).await;
    }

    let _lock = lock_deal(deal_id)?;
    execute_refund(deal_id, &deal, caller, DealStatus::Refunded).await
}

/// Ends an expired `Funded` deal, for the expiry sweep and for
/// `reclaim_deal` on a two-party deal.
///
/// - A payout already under way finishes as recorded, whatever the signatures or the expiry say now
///   ([`finish_pending_payout`]).
/// - A tip carries no signatures: it refunds the payer.
/// - A two-party deal has its missing signatures filled in by its expiry policy
///   (`validation::apply_expiry_policy`), then the tally decides. The endpoints' own validators
///   refuse an expired deal, so this does not go through them.
pub(crate) async fn resolve_expired(deal_id: DealId, now: u64) -> Result<DealView, EscrowError> {
    let deal = load_deal(deal_id).ok_or(EscrowError::NotFound)?;
    if deal.status != DealStatus::Funded {
        return Err(EscrowError::AlreadyFinalised);
    }
    if let Some(finished) = finish_pending_payout(deal_id, canister_self()).await {
        return finished;
    }
    let Some(recipient) = deal.recipient else {
        let _lock = lock_deal(deal_id)?;
        return execute_refund(deal_id, &deal, canister_self(), DealStatus::Refunded).await;
    };

    let (payer_signature, recipient_signature) = validation::apply_expiry_policy(
        deal.expiry_policy,
        &deal.payer_signature,
        &deal.recipient_signature,
    );
    // Only a mixed tally uses the opener: the party whose signature, given
    // or filled in, is `No`.
    let opener = match payer_signature {
        Signature::No => deal.payer.ok_or(EscrowError::PayerNotSet)?,
        Signature::Yes | Signature::Empty => recipient,
    };
    let tally = validation::tally_signatures(&payer_signature, &recipient_signature);
    let resolved = dispatch_tally(&deal, tally, opener, now, DisputeOpening::AtExpiry).await;
    if matches!(resolved, Err(EscrowError::InsufficientArbitrators { .. })) {
        mark_awaiting_arbitrators(deal_id, now);
    }
    resolved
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

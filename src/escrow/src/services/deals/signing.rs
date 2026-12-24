//! The parties' signatures, their tally, and the claim of a tip.

use candid::Principal;
use ic_cdk::api::canister_self;

use super::{
    payout::{execute_accept, execute_refund, finish_pending_payout},
    queries::view,
};
use crate::{
    api::deals::{errors::EscrowError, results::DealView},
    memory::{get_deal as load_deal, lock_deal, with_deal},
    services::disputes,
    types::{
        deal::{Deal, DealId, DealStatus, Party, Signature},
        dispute::DisputeOpening,
    },
    validation::{self, SignatureTally},
};

pub async fn accept(
    caller: Principal,
    deal_id: DealId,
    now: u64,
    claim_code: Option<String>,
) -> Result<DealView, EscrowError> {
    let deal = load_deal(deal_id).ok_or(EscrowError::NotFound)?;
    // Only the parties may push a half-paid deal to the end, since the
    // answer is the full `DealView`. A tip's claimer whose payout is still unanswered retries it
    // here, after expiry too: the claim was made in time.
    if deal.party(caller).is_some() || validation::pending_tip_claimer(&deal) == Some(caller) {
        if let Some(finished) = finish_pending_payout(deal_id, caller).await {
            return finished;
        }
    }

    let already_done = validation::validate_can_accept(&deal, caller, now, claim_code.as_deref())?;
    if already_done {
        return Ok(DealView::from(&deal));
    }

    // Bound deals route through the two-signature tally: accepting
    // is conceptually the recipient saying "Yes, release to me".
    // The deal only actually settles when the payer has also signed
    // `Yes` (or, at expiry, the deal's expiry policy counts the
    // payer's silence as `Yes`, as the default does); otherwise the
    // signature is recorded and the deal stays `Funded`.
    // `validate_can_accept` already enforced `caller == bound
    // recipient` for bound deals, so the role is fixed.
    //
    // Tip flows (recipient unbound) keep the legacy unilateral
    // claim + settle: the funds release immediately and the caller
    // becomes the recipient once the payout landed (`execute_accept`),
    // so a tip whose payout failed is still a tip on the next claim.
    // Tips have no payer-side signature concept so no tally applies.
    if deal.recipient.is_some() && deal.payer.is_some() {
        return record_signature_and_dispatch(
            deal_id,
            caller,
            Party::Recipient,
            Signature::Yes,
            now,
        )
        .await;
    }

    let _lock = lock_deal(deal_id)?;
    execute_accept(deal_id, &deal, caller).await
}

/// Records the caller's settlement signature on a `Funded` bound
/// deal and dispatches the resulting tally:
///
/// - both `Yes` → settle (release to recipient via [`execute_accept`]).
/// - both `No` → abort (refund to payer via [`execute_refund`] with `target_status = Aborted`).
/// - mixed (`Yes` / `No`) → auto-open a dispute via [`disputes::open`].
/// - one signature still `Empty` → no-op; deal stays `Funded` with the new signature recorded.
///
/// The signature itself is set under the per-deal processing lock
/// (so two concurrent `sign` calls on the same deal serialise their
/// writes). Dispatch happens AFTER releasing the lock — each
/// dispatch path re-acquires the lock and either runs an executor
/// directly (settle / abort) or delegates to `disputes::open` (mixed,
/// which manages its own lock). Each path is idempotent if a racing
/// caller already moved the deal to a terminal state. The signature
/// itself is latest-wins while `Funded` — re-signing with a
/// different vote overwrites; once the tally fires the next sign
/// hits `InvalidState`.
///
/// `vote` must be [`Signature::Yes`] or [`Signature::No`]. The
/// public api wrappers (`sign_yes` / `sign_no`) inject the vote, so
/// `Empty` is unreachable from the Candid boundary; passing `Empty`
/// here from internal code would record an `Empty` signature and
/// always tally to `Pending` (no-op).
pub async fn sign(
    caller: Principal,
    deal_id: DealId,
    vote: Signature,
    now: u64,
) -> Result<DealView, EscrowError> {
    let deal = load_deal(deal_id).ok_or(EscrowError::NotFound)?;
    // Signing the same again is how a party retries a payout that failed.
    // One that is under way finishes; another signature is refused below.
    if deal
        .party(caller)
        .is_some_and(|party| *deal.signature_of(party) == vote)
    {
        if let Some(finished) = finish_pending_payout(deal_id, caller).await {
            return finished;
        }
    }
    let party = validation::validate_can_sign(&deal, caller, now)?;
    record_signature_and_dispatch(deal_id, caller, party, vote, now).await
}

/// Sets `caller`'s signature on a `Funded` bound deal under the
/// per-deal lock and dispatches the resulting tally. Shared between
/// `sign` (full new flow) and `accept` (legacy entry that routes
/// to `sign(Yes)` for bound deals). Kept private — the caller is
/// expected to have already validated `validate_can_sign` (or the
/// `accept`-equivalent) so this helper trusts its inputs.
///
/// Lock semantics:
/// - Phase 1 holds the per-deal lock briefly to set the signature atomically with a status re-check
///   (defends against a racing terminal flip between caller validation and write).
/// - Phase 2 dispatches via the existing private executors (`execute_accept`, `execute_refund`)
///   under their own re-acquired locks, or via the public `disputes::open` (Mixed) which acquires
///   its own. Each dispatch path is idempotent if a racing dispatcher already moved the deal to a
///   terminal state.
async fn record_signature_and_dispatch(
    deal_id: DealId,
    caller: Principal,
    party: Party,
    vote: Signature,
    now: u64,
) -> Result<DealView, EscrowError> {
    let lock = lock_deal(deal_id)?;
    let set_result: Result<(), EscrowError> = with_deal(deal_id, |d| {
        if d.status != DealStatus::Funded {
            return Err(EscrowError::wrong_status("Funded", &d.status));
        }
        *d.signature_of_mut(party) = vote;
        d.updated_at_ns = Some(now);
        d.updated_by = Some(caller);
        Ok(())
    })
    .ok_or(EscrowError::NotFound)?;
    drop(lock);
    set_result?;

    let updated = load_deal(deal_id).ok_or(EscrowError::NotFound)?;
    let tally =
        validation::tally_signatures(&updated.payer_signature, &updated.recipient_signature);
    dispatch_tally(&updated, tally, caller, now, DisputeOpening::ByParty).await
}

/// Ends a `Funded` two-party deal as the tally of its signatures says.
///
/// A mixed tally opens a dispute on behalf of `opener`. When that fails
/// (`InsufficientArbitrators`, `AmountTooSmallForArbitration`) the deal
/// stays `Funded` with its signatures: a party can sign again or call
/// `open_dispute`, and the expiry sweep tries on every round.
pub(super) async fn dispatch_tally(
    deal: &Deal,
    tally: SignatureTally,
    opener: Principal,
    now: u64,
    opening: DisputeOpening,
) -> Result<DealView, EscrowError> {
    match tally {
        SignatureTally::BothYes => {
            let recipient = deal.recipient.ok_or(EscrowError::NeitherPartySet)?;
            let _lock = lock_deal(deal.id)?;
            execute_accept(deal.id, deal, recipient).await
        }
        SignatureTally::BothNo => {
            // At expiry nobody acted: the canister applies the outcome.
            let actor = match opening {
                DisputeOpening::ByParty => opener,
                DisputeOpening::AtExpiry => canister_self(),
            };
            let _lock = lock_deal(deal.id)?;
            execute_refund(deal.id, deal, actor, DealStatus::Aborted).await
        }
        SignatureTally::Mixed => {
            disputes::open(opener, deal.id, now, opening).await?;
            view(deal.id)
        }
        SignatureTally::Pending => Ok(DealView::from(deal)),
    }
}

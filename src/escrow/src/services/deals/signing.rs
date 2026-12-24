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
    // answer is the full `DealView`. A tip's claimer whose payout is still
    // unanswered retries it here, after expiry too: the claim was made in
    // time.
    if deal.party(caller).is_some() || validation::pending_tip_claimer(&deal) == Some(caller) {
        if let Some(finished) = finish_pending_payout(deal_id, caller).await {
            return finished;
        }
    }

    let already_done = validation::validate_can_accept(&deal, caller, now, claim_code.as_deref())?;
    if already_done {
        return Ok(DealView::from(&deal));
    }

    // On a two-party deal, accepting is the recipient signing `Yes`: it
    // settles only once the payer signed `Yes` too, or at expiry if the
    // policy counts the payer's silence as `Yes`. A tip has no second
    // signature to wait for.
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

/// Records the caller's settlement signature on a `Funded` two-party deal
/// and ends the deal if the tally says so ([`dispatch_tally`]).
///
/// The latest signature counts while the deal is `Funded`, so a party can
/// change its mind until the other one signs.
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

/// Stores the signature of `party` and applies the tally, for `sign` and for
/// `accept` on a two-party deal. The caller has validated the deal in this
/// same message.
///
/// The lock is released before the dispatch, which takes it again: a payout
/// needs it across its ledger calls, and `disputes::open` takes its own.
async fn record_signature_and_dispatch(
    deal_id: DealId,
    caller: Principal,
    party: Party,
    vote: Signature,
    now: u64,
) -> Result<DealView, EscrowError> {
    let updated = {
        let _lock = lock_deal(deal_id)?;
        with_deal(deal_id, |d| {
            *d.signature_of_mut(party) = vote;
            d.updated_at_ns = Some(now);
            d.updated_by = Some(caller);
            d.clone()
        })
        .ok_or(EscrowError::NotFound)?
    };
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

//! Closing a dispute past its voting deadline.

use candid::Principal;

use super::{
    panel::{apply_score_updates, has_binding_vote, start_new_round},
    payout::resolve,
    queries::authorize_dispute_view,
    voting::{outcome_majority_vote, tally_votes},
    withdrawal::withdraw_finalize_locked,
};
use crate::{
    api::{deals::errors::EscrowError, disputes::results::DisputeView},
    memory::{get_deal, get_dispute as load_dispute, lock_deal, next_dispute_batch},
    types::{
        deal::Deal,
        dispute::{Dispute, DisputeId, DisputeOutcome, DisputePhase},
    },
};

/// Finalises a dispute past its `voting_deadline_ns`.
///
/// Idempotent: after a successful finalize it returns the resolved view,
/// and after a partial one it pays only what is still owed.
///
/// Sequence:
///
/// 1. A `Resolved` dispute is returned as it is. A withdrawal the parties agreed on whose payouts
///    failed is finished, whatever the deadline: its recorded outcome refuses every vote. Otherwise
///    the voting deadline must have passed (else `InvalidDisputePhase`).
/// 2. The votes are tallied. Without a majority a new round starts ([`start_new_round`]), no funds
///    move and the dispute stays open, however many rounds it takes.
/// 3. The arbitrators who voted, the unused reserve and the prevailing party are paid, and the deal
///    and the dispute are closed ([`resolve`]).
/// 4. The scores of the arbitrators are updated ([`apply_score_updates`]).
///
/// Only a party of the deal or an arbitrator on the panel may call it
/// (`NotAuthorised` otherwise), the same callers `get_dispute` answers:
/// the reply carries the parties, the evidence and, once resolved, the
/// votes. Nobody else needs to: the housekeeping sweep finalizes every
/// dispute past its deadline on its own. The view is built for
/// `caller`: when the round ends without a majority the dispute is
/// still open and its votes stay hidden from them.
pub async fn finalize(
    caller: Principal,
    dispute_id: DisputeId,
    now_ns: u64,
) -> Result<DisputeView, EscrowError> {
    let dispute = load_dispute(dispute_id).ok_or(EscrowError::DisputeNotFound)?;
    let deal = get_deal(dispute.deal_id).ok_or(EscrowError::NotFound)?;
    authorize_dispute_view(&dispute, &deal, caller)?;
    finalize_inner(dispute_id, now_ns)
        .await
        .map(|dispute| DisputeView::for_viewer(&dispute, caller))
}

async fn finalize_inner(dispute_id: DisputeId, now_ns: u64) -> Result<Dispute, EscrowError> {
    let dispute = load_dispute(dispute_id).ok_or(EscrowError::DisputeNotFound)?;
    let deal = get_deal(dispute.deal_id).ok_or(EscrowError::NotFound)?;

    if matches!(dispute.phase, DisputePhase::Resolved) {
        return Ok(dispute);
    }

    // The parties agreed and the payouts failed: finish them. A tally
    // here would open new rounds in which nobody can vote.
    if let Some(DisputeOutcome::Withdrawn { agreed }) = dispute.outcome.clone() {
        let _lock = lock_deal(deal.id)?;
        return withdraw_finalize_locked(deal, dispute, agreed, now_ns).await;
    }

    if now_ns < dispute.voting_deadline_ns {
        return Err(EscrowError::wrong_phase(
            "Voting (deadline passed)",
            format!("{:?} (voting still open)", dispute.phase),
        ));
    }

    let _lock = lock_deal(deal.id)?;
    finalize_locked(dispute, deal, now_ns).await
}

async fn finalize_locked(
    dispute: Dispute,
    deal: Deal,
    now_ns: u64,
) -> Result<Dispute, EscrowError> {
    let outcome = tally_votes(
        &dispute.panel,
        u32::try_from(dispute.panel.len()).unwrap_or(0),
    );
    if matches!(outcome, DisputeOutcome::NoQuorum { .. }) {
        return start_new_round(&dispute, &deal, now_ns).await;
    }
    let majority = outcome_majority_vote(&outcome);
    let voters: Vec<Principal> = dispute
        .panel
        .iter()
        .filter(|m| has_binding_vote(m))
        .map(|m| m.principal)
        .collect();
    let resolved = resolve(
        &deal,
        &dispute,
        &voters,
        dispute.arbitration_fee,
        outcome,
        now_ns,
    )
    .await?;

    // Only once every payout went through: a failed attempt returns
    // earlier, and once `Resolved` a retry stops at the idempotency
    // check, so each dispute counts exactly once in the scores that
    // weigh the panel draw.
    apply_score_updates(&dispute.panel, majority.as_ref());

    Ok(resolved)
}

/// Returns up to `limit` IDs of open disputes whose `voting_deadline_ns`
/// has passed, or whose parties already agreed on a withdrawal that is
/// still to be paid, taking them in turn (see [`next_dispute_batch`]).
/// Used by the auto-finalize sweep. Changes no dispute; it only moves
/// the sweep's cursor.
#[must_use]
pub(super) fn due_for_finalization(limit: u32, now_ns: u64) -> Vec<DisputeId> {
    next_dispute_batch(limit, |d| {
        !matches!(d.phase, DisputePhase::Resolved)
            && (d.outcome.is_some() || d.voting_deadline_ns <= now_ns)
    })
}

/// Auto-finalizes up to `limit` disputes whose voting deadline has
/// passed. Returns the IDs it resolved or moved to a new voting round.
///
/// A dispute that fails (the ledger does not answer, another call holds the
/// deal's lock) does not stop the others and is tried again on a later
/// cycle. Each cycle starts after the last dispute of the previous one, so
/// disputes that keep failing cannot hold back the rest.
pub async fn auto_finalize_due(limit: u32, now_ns: u64) -> Vec<DisputeId> {
    let due = due_for_finalization(limit, now_ns);
    let mut processed = Vec::new();

    for dispute_id in due {
        if finalize_inner(dispute_id, now_ns).await.is_ok() {
            processed.push(dispute_id);
        }
    }

    processed
}

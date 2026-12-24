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
/// Anyone (non-anonymous) can call. Idempotent — replays after a
/// successful finalize return the resolved view; partial replays
/// (e.g. some arbitrator transfers succeeded, others traped) skip
/// the already-paid panel members via `paid_at_ns`.
///
/// Sequence:
///
/// 1. Load + auth-free dispute / deal lookups.
/// 2. Phase gate: must be past `voting_deadline_ns` (else `InvalidDisputePhase`). `Resolved`
///    returns the existing view. A withdrawal the parties agreed on whose payouts failed is
///    finished instead, whatever the deadline: its recorded outcome refuses every vote.
/// 3. Tally votes (`tally_votes`). Without a majority the round ends here: [`start_new_round`]
///    replaces the arbitrators who did not vote and opens a new voting window. No funds move and
///    the dispute stays open, however many rounds it takes.
/// 4. Per-arbitrator fan-out: for each non-abstain voter that hasn't been paid yet, transfer
///    `fee_per_arbitrator` from the escrow subaccount; record `paid_at_ns`, `payout_tx` and the
///    `payout_ledger_fee` the transfer cost. That fee is the one read for the attempt that landed
///    the transfer ([`send_deal_payout`]): a retry whose resend the ledger answers with `Duplicate`
///    after a fee change records the fee of the first attempt, not the new one. The prevailing
///    payout deducts these recorded fees ([`paid_panel_ledger_fees`]), so a retry after the ledger
///    fee changed still closes.
/// 5. Reserve and prevailing party transfers: the reserve the panel was not paid is split between
///    the parties ([`split_unused_reserve`]); the other party's half goes out first and is recorded
///    on the dispute, then `prevailing_payout` (full amount plus its half, minus ledger fees) goes
///    to recipient (`Settled`) or payer (`Refunded`). It never asks for more than the subaccount
///    holds less its own ledger fee ([`PayoutSize::AtMostBalance`]), so a recorded fee that is
///    wrong cannot leave the dispute unable to close.
/// 6. Mark deal as `ArbitratedSettled` / `ArbitratedRefunded`.
/// 7. Mark dispute as `Resolved` with the outcome.
/// 8. Update arbitrator score counters, only now that every payout succeeded: bump `disputes_voted`
///    for non-abstain voters; bump `disputes_with_majority` for those whose vote matched the
///    outcome. Arbitrators replaced in an earlier round only have `disputes_assigned` (bumped when
///    they were drawn); they don't touch `voted` / `with_majority`.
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

    // Idempotent: already resolved → just return it.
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
        return Err(EscrowError::InvalidDisputePhase {
            expected: "Voting (deadline passed)".to_owned(),
            actual: format!("{:?} (voting still open)", dispute.phase),
        });
    }

    // Per-deal lock — finalize is async + multiple-step ledger calls.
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
fn due_for_finalization(limit: u32, now_ns: u64) -> Vec<DisputeId> {
    next_dispute_batch(limit, |d| {
        !matches!(d.phase, DisputePhase::Resolved)
            && (d.outcome.is_some() || d.voting_deadline_ns <= now_ns)
    })
}

/// Auto-finalizes up to `limit` disputes whose voting deadline has
/// passed. Returns the IDs it resolved or moved to a new voting round.
///
/// The sweep scans `due_for_finalization` for eligible disputes and
/// then calls `finalize_inner(dispute_id, now_ns)` per ID, which
/// acquires the per-deal lock internally — the sweep itself does
/// not take a lock; serialisation against concurrent
/// `finalize_dispute` / `withdraw_dispute` calls is delegated to
/// the lock acquired inside `finalize_inner`. Errors per-dispute are
/// swallowed so a single failed dispute (e.g. ledger temporarily
/// unreachable) doesn't block the sweep — failed disputes are
/// retried on a later cycle. Each cycle starts after the last dispute
/// of the previous one, so disputes that keep failing cannot hold back
/// the others.
pub async fn auto_finalize_due(limit: u32, now_ns: u64) -> Vec<DisputeId> {
    let due = due_for_finalization(limit, now_ns);
    let mut processed = Vec::new();

    for dispute_id in due {
        // `finalize_inner` itself acquires the per-deal lock; we call it and
        // swallow the per-dispute error so a single failed dispute (e.g.
        // ledger is temporarily unreachable) doesn't block the sweep —
        // it gets retried on the next cycle.
        if finalize_inner(dispute_id, now_ns).await.is_ok() {
            processed.push(dispute_id);
        }
    }

    processed
}

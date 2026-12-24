//! An agreement between the parties, instead of a verdict.

use candid::Principal;

use super::payout::resolve;
use crate::{
    api::{deals::errors::EscrowError, disputes::results::DisputeView},
    memory::{get_deal, get_dispute as load_dispute, lock_deal, with_dispute},
    types::{
        deal::{Deal, Party},
        dispute::{Dispute, DisputeId, DisputeOutcome, DisputePhase, Vote},
    },
};

/// Submits or retracts a party's out-of-band withdrawal proposal.
///
/// Caller must be `payer` or `recipient` of the parent deal. Allowed
/// during the `Evidence` phase only — once voting opens, arbitrators
/// have begun receiving signal and out-of-band withdrawal would waste
/// that work.
///
/// `proposal: Some(ConcludedCorrectly | IncorrectlyConcluded)` records
/// the caller's proposed outcome (latest-wins overwrite). `None`
/// retracts. `Some(Abstain)` is rejected (Abstain is a vote concept,
/// not an out-of-band agreement).
///
/// **Resolution fires** when both party fields are `Some` and equal.
/// On match: dispute moves to `Resolved` with
/// `DisputeOutcome::Withdrawn { agreed }`, deal moves to
/// `ArbitratedSettled` / `ArbitratedRefunded` per the agreed outcome,
/// and arbitrators receive a reduced fee
/// (`DisputeConfig::withdraw_fee_pct` of `arbitration_fee`, default
/// 25%). The reduced-fee fan-out is replay-safe — it reuses the
/// per-`PanelMember.paid_at_ns` mechanism from finalize.
///
/// Disagreement is silent (both proposals stay recorded; no
/// resolution fires). Either party can call again to change or retract.
pub async fn withdraw(
    caller: Principal,
    dispute_id: DisputeId,
    proposal: Option<Vote>,
    now_ns: u64,
) -> Result<DisputeView, EscrowError> {
    if matches!(proposal, Some(Vote::Abstain)) {
        return Err(EscrowError::ValidationError(
            "Abstain is not a valid out-of-band proposal".to_owned(),
        ));
    }

    let dispute = load_dispute(dispute_id).ok_or(EscrowError::DisputeNotFound)?;
    let deal = get_deal(dispute.deal_id).ok_or(EscrowError::NotFound)?;

    // Caller must be payer or recipient (not a panel member).
    let party = deal.party(caller).ok_or(EscrowError::NotAuthorised)?;

    // Phase + deadline gate. The stored `phase` is lazily advanced
    // (it only flips to `Voting` on the first `cast_vote`), so a
    // dispute with no votes can sit in `Evidence` indefinitely past
    // both deadlines. We must reject withdrawals based on the *real*
    // time-based phase, not just the stored phase, otherwise withdrawal
    // would race with `finalize` after the voting deadline has passed.
    if matches!(dispute.phase, DisputePhase::Resolved) {
        return Err(EscrowError::wrong_phase(
            "Evidence (within deadline)",
            "Resolved",
        ));
    }
    // A previous attempt already recorded an agreement but its
    // payouts failed. Retry exactly that agreement: the proposals can
    // no longer change who prevails, or a retry could refund one side
    // as the losing party and then pay it again as the winner. It runs
    // before the phase and deadline gates below: the agreement was made
    // in time, and it blocks the votes, so nothing else could close the
    // dispute.
    if let Some(DisputeOutcome::Withdrawn { agreed }) = dispute.outcome.clone() {
        let _lock = lock_deal(deal.id)?;
        return withdraw_finalize_locked(deal, dispute, agreed, now_ns)
            .await
            .map(|resolved| DisputeView::for_viewer(&resolved, caller));
    }

    if !matches!(dispute.phase, DisputePhase::Evidence) {
        return Err(EscrowError::wrong_phase(
            "Evidence (within deadline)",
            format!("{:?}", dispute.phase),
        ));
    }
    if now_ns >= dispute.evidence_deadline_ns {
        return Err(EscrowError::wrong_phase(
            "Evidence (within deadline)",
            "Evidence (deadline passed)",
        ));
    }

    // Update the proposal record. Idempotent (same value twice = no-op).
    let snapshot = with_dispute(dispute_id, move |d| {
        match party {
            Party::Payer => d.payer_withdraw_proposal = proposal,
            Party::Recipient => d.recipient_withdraw_proposal = proposal,
        }
        d.clone()
    })
    .ok_or(EscrowError::DisputeNotFound)?;

    // Resolution check: do both proposals match?
    let agreed = match (
        snapshot.payer_withdraw_proposal.clone(),
        snapshot.recipient_withdraw_proposal.clone(),
    ) {
        (Some(p), Some(r)) if p == r => Some(p),
        _ => None,
    };

    if let Some(agreed_outcome) = agreed {
        // Mark the resolution intent SYNC, before any await. Sets
        // `outcome = Some(Withdrawn { agreed })` on the dispute so
        // concurrent `submit_evidence` / `cast_vote` calls (both
        // gated on `outcome.is_none()`) reject — without this, those
        // sync calls could interleave between awaits inside
        // `withdraw_finalize_locked` and pollute the resolved dispute
        // with new evidence or votes.
        //
        // Retries of a failed payout take the early return above, so
        // this records the first agreement; `get_or_insert` keeps it
        // that way defensively.
        let outcome_for_storage = DisputeOutcome::Withdrawn {
            agreed: agreed_outcome.clone(),
        };
        let snapshot = with_dispute(dispute_id, move |d| {
            d.outcome.get_or_insert(outcome_for_storage);
            d.clone()
        })
        .ok_or(EscrowError::DisputeNotFound)?;

        let _lock = lock_deal(deal.id)?;
        return withdraw_finalize_locked(deal, snapshot, agreed_outcome, now_ns)
            .await
            .map(|resolved| DisputeView::for_viewer(&resolved, caller));
    }

    Ok(DisputeView::for_viewer(&snapshot, caller))
}

pub(super) async fn withdraw_finalize_locked(
    deal: Deal,
    dispute: Dispute,
    agreed: Vote,
    now_ns: u64,
) -> Result<Dispute, EscrowError> {
    // The percentage comes from the deal's snapshot, not the live
    // `DisputeConfig`, so `update_config` cannot change it for a dispute
    // in flight. `.min(100)` keeps a bad snapshot from paying the panel
    // more than the reserves.
    let pct = u128::from(deal.fees.withdraw_fee_pct.min(100));
    let pool = dispute.arbitration_fee.saturating_mul(pct) / 100;

    // Every seat is paid, whatever it voted: they were all assigned the
    // work before the parties made peace.
    let panel: Vec<Principal> = dispute.panel.iter().map(|m| m.principal).collect();
    resolve(
        &deal,
        &dispute,
        &panel,
        pool,
        DisputeOutcome::Withdrawn { agreed },
        now_ns,
    )
    .await
}

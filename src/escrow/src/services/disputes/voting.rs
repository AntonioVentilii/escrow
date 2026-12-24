//! The votes, their tally and what an outcome means.

use core::cmp::Ordering;

use candid::Principal;

use crate::{
    api::{deals::errors::EscrowError, disputes::results::DisputeView},
    memory::{get_arbitrator, get_dispute as load_dispute, with_dispute},
    types::{
        arbitrator::ArbitratorStatus,
        deal::DealStatus,
        dispute::{DisputeId, DisputeOutcome, DisputePhase, PanelMember, Vote},
    },
};

/// Casts an arbitrator's vote on a dispute.
///
/// Caller must be on the dispute's `panel` (else
/// `NotAssignedArbitrator`) and currently `Active` in the arbitrator
/// registry (else `ArbitratorNotActive`).
///
/// **Phase rules** — voting opens at `evidence_deadline_ns` and
/// closes at `voting_deadline_ns`:
///
/// - Phase `Evidence`, deadline not yet reached → `InvalidDisputePhase` (vote arrived before voting
///   opens).
/// - Phase `Evidence`, deadline reached → lazy-advance to `Voting`, then record the vote (this is
///   the canonical entry path).
/// - Phase `Voting`, deadline not yet reached → record the vote.
/// - Phase `Voting`, deadline reached → `InvalidDisputePhase` (vote arrived after voting closes;
///   finalize takes over in step 7).
/// - Phase `Resolved` → `InvalidDisputePhase`.
///
/// **Idempotency / overwrite** — only the *eventual majority* counter
/// is incremented at finalize time, which lets us treat votes as
/// latest-wins: an arbitrator can change their vote any time during
/// the open voting window. Recording the same vote twice is a no-op
/// success.
pub fn cast_vote(
    caller: Principal,
    dispute_id: DisputeId,
    vote: Vote,
    now_ns: u64,
) -> Result<DisputeView, EscrowError> {
    let dispute = load_dispute(dispute_id).ok_or(EscrowError::DisputeNotFound)?;

    // Caller must be on the panel.
    if !dispute.panel.iter().any(|m| m.principal == caller) {
        return Err(EscrowError::NotAssignedArbitrator);
    }

    // Arbitrator must be Active. Suspended / Deregistered arbitrators
    // can't vote — their non-vote then counts as Abstain at finalize.
    let profile = get_arbitrator(caller).ok_or(EscrowError::ArbitratorNotActive)?;
    if !matches!(profile.status, ArbitratorStatus::Active) {
        return Err(EscrowError::ArbitratorNotActive);
    }

    // Phase / deadline gates.
    if matches!(dispute.phase, DisputePhase::Resolved) {
        return Err(EscrowError::wrong_phase("Voting", "Resolved"));
    }
    if now_ns < dispute.evidence_deadline_ns {
        // Voting hasn't opened yet.
        return Err(EscrowError::wrong_phase(
            "Voting",
            "Evidence (voting not yet open)",
        ));
    }
    if now_ns >= dispute.voting_deadline_ns {
        // Voting has closed; finalize takes over (step 7).
        return Err(EscrowError::wrong_phase(
            "Voting (within deadline)",
            "Voting (deadline passed)",
        ));
    }
    if dispute.outcome.is_some() {
        // A resolution has already been recorded (e.g. `withdraw_dispute`
        // matched both party proposals during the Evidence phase). The
        // deadline check above protects most cases since voting opens
        // at the evidence deadline, but a Withdrawn outcome can be set
        // mid-Evidence-phase before voting ever opens — guard against
        // it explicitly here for symmetry with `submit_evidence`.
        return Err(EscrowError::wrong_phase(
            "Voting (no outcome set)",
            "Resolution in progress",
        ));
    }

    let updated = with_dispute(dispute_id, move |d| {
        // Lazy-advance phase.
        if !matches!(d.phase, DisputePhase::Voting) {
            d.phase = DisputePhase::Voting;
        }
        if let Some(member) = d.panel.iter_mut().find(|m| m.principal == caller) {
            member.vote = Some(vote);
        }
        d.clone()
    })
    .ok_or(EscrowError::DisputeNotFound)?;

    Ok(DisputeView::for_viewer(&updated, caller))
}

/// Pure tally function — applies the quorum + tie rules to a panel
/// snapshot and returns the resulting `DisputeOutcome`.
///
/// - Non-voted panel members are counted as `Abstain` at finalize time (deregistered / suspended /
///   silent arbitrators contribute no non-abstain vote).
/// - Quorum = `floor(panel_size / 2) + 1` non-abstain votes.
/// - If quorum is met: majority by greater of `cc` / `ic`. Ties resolve to `NoQuorum`.
/// - Below quorum or on a tie: `NoQuorum`, which ends the round without a decision: [`finalize`]
///   then starts a new one ([`start_new_round`]).
#[must_use]
pub(super) fn tally_votes(panel: &[PanelMember], panel_size: u32) -> DisputeOutcome {
    let mut cc: u32 = 0;
    let mut ic: u32 = 0;
    let mut explicit_abstain: u32 = 0;
    let mut not_voted: u32 = 0;

    for member in panel {
        match &member.vote {
            Some(Vote::ConcludedCorrectly) => cc = cc.saturating_add(1),
            Some(Vote::IncorrectlyConcluded) => ic = ic.saturating_add(1),
            Some(Vote::Abstain) => explicit_abstain = explicit_abstain.saturating_add(1),
            None => not_voted = not_voted.saturating_add(1),
        }
    }

    let abstain = explicit_abstain.saturating_add(not_voted);
    let non_abstain = cc.saturating_add(ic);
    let quorum_required = (panel_size / 2).saturating_add(1);

    if non_abstain < quorum_required {
        return DisputeOutcome::NoQuorum { cc, ic, abstain };
    }
    match cc.cmp(&ic) {
        Ordering::Greater => DisputeOutcome::Settled { cc, ic, abstain },
        Ordering::Less => DisputeOutcome::Refunded { cc, ic, abstain },
        // Tie: no majority → NoQuorum fallthrough. NOT a tiebreaker —
        // an asymmetric tiebreak rule (e.g. "disputer loses on tie")
        // would chill legitimate disputes.
        Ordering::Equal => DisputeOutcome::NoQuorum { cc, ic, abstain },
    }
}

/// Returns whether a `DisputeOutcome` corresponds to a panel that
/// reached a binding majority (i.e. arbitrators who voted with the
/// majority should have their `disputes_with_majority` counter
/// incremented at finalize time).
#[must_use]
pub(super) fn outcome_majority_vote(outcome: &DisputeOutcome) -> Option<Vote> {
    match outcome {
        DisputeOutcome::Settled { .. } => Some(Vote::ConcludedCorrectly),
        DisputeOutcome::Refunded { .. } => Some(Vote::IncorrectlyConcluded),
        DisputeOutcome::NoQuorum { .. } | DisputeOutcome::Withdrawn { .. } => None,
    }
}

/// Maps a `DisputeOutcome` to the resulting `DealStatus`.
///
/// Both arbitrated outcomes (`Settled` / `Refunded`) and
/// the out-of-band `Withdrawn` outcome funnel into the
/// `ArbitratedSettled` / `ArbitratedRefunded` deal-status pair —
/// callers can distinguish the resolution mechanism via `Dispute.outcome`.
pub(super) fn outcome_to_deal_status(outcome: &DisputeOutcome) -> DealStatus {
    match outcome {
        DisputeOutcome::Settled { .. } => DealStatus::ArbitratedSettled,
        DisputeOutcome::Refunded { .. } => DealStatus::ArbitratedRefunded,
        // No majority decides nothing: the deal stays in dispute.
        DisputeOutcome::NoQuorum { .. } => DealStatus::Disputed,
        DisputeOutcome::Withdrawn { agreed } => match agreed {
            Vote::ConcludedCorrectly => DealStatus::ArbitratedSettled,
            Vote::IncorrectlyConcluded | Vote::Abstain => DealStatus::ArbitratedRefunded,
        },
    }
}

#[cfg(test)]
mod tests {

    use super::{
        super::{
            fixtures::*,
            queries::{get, list_for_caller},
        },
        cast_vote, tally_votes,
    };
    use crate::{
        api::{deals::errors::EscrowError, Page},
        memory::with_arbitrator,
        types::{
            arbitrator::ArbitratorStatus,
            deal::DealStatus,
            dispute::{DisputeOutcome, DisputePhase, Vote},
        },
    };

    #[test]
    fn cast_vote_records_panel_vote() {
        let (_, arbs, dispute_id) =
            make_dispute_with_panel(10, 11, &[20, 21, 22], DisputePhase::Voting, 100, 1_000);
        let view = cast_vote(arbs[0], dispute_id, Vote::ConcludedCorrectly, 200).unwrap();
        let member = view.panel.iter().find(|m| m.principal == arbs[0]).unwrap();
        assert_eq!(member.vote, Some(Vote::ConcludedCorrectly));
    }

    #[test]
    fn cast_vote_lazy_advances_phase() {
        let (_, arbs, dispute_id) =
            make_dispute_with_panel(30, 31, &[32, 33, 34], DisputePhase::Evidence, 100, 1_000);
        // now_ns = 200 → past evidence deadline → lazy-advance should set Voting.
        let view = cast_vote(arbs[0], dispute_id, Vote::IncorrectlyConcluded, 200).unwrap();
        assert_eq!(view.phase, DisputePhase::Voting);
    }

    #[test]
    fn cast_vote_latest_wins_overwrite() {
        let (_, arbs, dispute_id) =
            make_dispute_with_panel(40, 41, &[42, 43, 44], DisputePhase::Voting, 100, 1_000);
        cast_vote(arbs[0], dispute_id, Vote::ConcludedCorrectly, 200).unwrap();
        let view2 = cast_vote(arbs[0], dispute_id, Vote::IncorrectlyConcluded, 300).unwrap();
        let member = view2.panel.iter().find(|m| m.principal == arbs[0]).unwrap();
        assert_eq!(member.vote, Some(Vote::IncorrectlyConcluded));
    }

    #[test]
    fn votes_stay_hidden_from_everyone_but_their_author_while_open() {
        let (payer, arbs, dispute_id) =
            make_dispute_with_panel(45, 46, &[47, 48, 49], DisputePhase::Voting, 100, 1_000);
        let first = cast_vote(arbs[0], dispute_id, Vote::ConcludedCorrectly, 200).unwrap();
        let second = cast_vote(arbs[1], dispute_id, Vote::IncorrectlyConcluded, 300).unwrap();

        let votes = |view: &super::DisputeView| -> Vec<Option<Vote>> {
            view.panel.iter().map(|m| m.vote.clone()).collect()
        };
        assert_eq!(
            votes(&first),
            vec![Some(Vote::ConcludedCorrectly), None, None]
        );
        assert_eq!(
            votes(&second),
            vec![None, Some(Vote::IncorrectlyConcluded), None]
        );
        assert_eq!(
            votes(&get(arbs[2], dispute_id).unwrap()),
            vec![None, None, None]
        );
        assert_eq!(
            votes(&get(payer, dispute_id).unwrap()),
            vec![None, None, None]
        );
        let listed = list_for_caller(payer, None, Page::new(None, None));
        let mine = listed.iter().find(|d| d.id == dispute_id).unwrap();
        assert_eq!(votes(mine), vec![None, None, None]);
        let listed = list_for_caller(arbs[0], None, Page::new(None, None));
        let mine = listed.iter().find(|d| d.id == dispute_id).unwrap();
        assert_eq!(
            votes(mine),
            vec![Some(Vote::ConcludedCorrectly), None, None]
        );
    }

    #[test]
    fn cast_vote_rejects_non_panel_caller() {
        let (_, _, dispute_id) =
            make_dispute_with_panel(50, 51, &[52, 53, 54], DisputePhase::Voting, 100, 1_000);
        let stranger = make_arbitrator(99, None, ArbitratorStatus::Active);
        let err = cast_vote(stranger, dispute_id, Vote::ConcludedCorrectly, 200).unwrap_err();
        assert_eq!(err, EscrowError::NotAssignedArbitrator);
    }

    #[test]
    fn cast_vote_rejects_suspended_arbitrator() {
        let (_, arbs, dispute_id) =
            make_dispute_with_panel(60, 61, &[62, 63, 64], DisputePhase::Voting, 100, 1_000);
        with_arbitrator(arbs[0], |a| a.status = ArbitratorStatus::Suspended);
        let err = cast_vote(arbs[0], dispute_id, Vote::ConcludedCorrectly, 200).unwrap_err();
        assert_eq!(err, EscrowError::ArbitratorNotActive);
    }

    #[test]
    fn cast_vote_rejects_before_voting_opens() {
        let (_, arbs, dispute_id) =
            make_dispute_with_panel(70, 71, &[72, 73, 74], DisputePhase::Evidence, 1_000, 5_000);
        // now_ns = 500 → still inside Evidence window.
        let err = cast_vote(arbs[0], dispute_id, Vote::ConcludedCorrectly, 500).unwrap_err();
        match err {
            EscrowError::InvalidDisputePhase { expected, actual } => {
                assert_eq!(expected, "Voting");
                assert!(actual.contains("not yet open"), "actual: {actual}");
            }
            other => panic!("wrong error: {other:?}"),
        }
    }

    #[test]
    fn cast_vote_rejects_after_voting_closes() {
        let (_, arbs, dispute_id) =
            make_dispute_with_panel(80, 81, &[82, 83, 84], DisputePhase::Voting, 100, 1_000);
        let err = cast_vote(arbs[0], dispute_id, Vote::ConcludedCorrectly, 1_500).unwrap_err();
        match err {
            EscrowError::InvalidDisputePhase { expected, actual } => {
                assert!(expected.contains("Voting"));
                assert!(actual.contains("deadline passed"), "actual: {actual}");
            }
            other => panic!("wrong error: {other:?}"),
        }
    }

    #[test]
    fn cast_vote_rejects_resolved_dispute() {
        let (_, arbs, dispute_id) =
            make_dispute_with_panel(90, 91, &[92, 93, 94], DisputePhase::Resolved, 100, 1_000);
        let err = cast_vote(arbs[0], dispute_id, Vote::ConcludedCorrectly, 200).unwrap_err();
        match err {
            EscrowError::InvalidDisputePhase { expected, actual } => {
                assert_eq!(expected, "Voting");
                assert_eq!(actual, "Resolved");
            }
            other => panic!("wrong error: {other:?}"),
        }
    }

    #[test]
    fn cast_vote_returns_dispute_not_found_for_unknown_id() {
        let arb = make_arbitrator(199, None, ArbitratorStatus::Active);
        let err = cast_vote(arb, 999_999, Vote::Abstain, 200).unwrap_err();
        assert_eq!(err, EscrowError::DisputeNotFound);
    }

    #[test]
    fn no_majority_keeps_the_deal_in_dispute() {
        let outcome = DisputeOutcome::NoQuorum {
            cc: 1,
            ic: 1,
            abstain: 1,
        };
        assert_eq!(
            super::outcome_to_deal_status(&outcome),
            DealStatus::Disputed
        );
    }

    #[test]
    fn tally_two_cc_one_ic_settles() {
        let panel = vec![
            pm(Some(Vote::ConcludedCorrectly)),
            pm(Some(Vote::ConcludedCorrectly)),
            pm(Some(Vote::IncorrectlyConcluded)),
        ];
        match tally_votes(&panel, 3) {
            DisputeOutcome::Settled { cc, ic, abstain } => {
                assert_eq!((cc, ic, abstain), (2, 1, 0));
            }
            other => panic!("wrong outcome: {other:?}"),
        }
    }

    #[test]
    fn tally_two_cc_one_abstain_settles_with_quorum() {
        let panel = vec![
            pm(Some(Vote::ConcludedCorrectly)),
            pm(Some(Vote::ConcludedCorrectly)),
            pm(Some(Vote::Abstain)),
        ];
        match tally_votes(&panel, 3) {
            DisputeOutcome::Settled { cc, ic, abstain } => {
                assert_eq!((cc, ic, abstain), (2, 0, 1));
            }
            other => panic!("wrong outcome: {other:?}"),
        }
    }

    #[test]
    fn tally_two_ic_refunds() {
        let panel = vec![
            pm(Some(Vote::IncorrectlyConcluded)),
            pm(Some(Vote::IncorrectlyConcluded)),
            pm(Some(Vote::Abstain)),
        ];
        match tally_votes(&panel, 3) {
            DisputeOutcome::Refunded { cc, ic, abstain } => {
                assert_eq!((cc, ic, abstain), (0, 2, 1));
            }
            other => panic!("wrong outcome: {other:?}"),
        }
    }

    #[test]
    fn tally_one_cc_one_ic_one_abstain_no_quorum() {
        let panel = vec![
            pm(Some(Vote::ConcludedCorrectly)),
            pm(Some(Vote::IncorrectlyConcluded)),
            pm(Some(Vote::Abstain)),
        ];
        match tally_votes(&panel, 3) {
            DisputeOutcome::NoQuorum { cc, ic, abstain } => {
                assert_eq!((cc, ic, abstain), (1, 1, 1));
            }
            other => panic!("wrong outcome: {other:?}"),
        }
    }

    #[test]
    fn tally_one_cc_two_abstain_no_quorum() {
        let panel = vec![
            pm(Some(Vote::ConcludedCorrectly)),
            pm(Some(Vote::Abstain)),
            pm(Some(Vote::Abstain)),
        ];
        match tally_votes(&panel, 3) {
            DisputeOutcome::NoQuorum { cc, ic, abstain } => {
                assert_eq!((cc, ic, abstain), (1, 0, 2));
            }
            other => panic!("wrong outcome: {other:?}"),
        }
    }

    #[test]
    fn tally_three_abstain_no_quorum() {
        let panel = vec![
            pm(Some(Vote::Abstain)),
            pm(Some(Vote::Abstain)),
            pm(Some(Vote::Abstain)),
        ];
        match tally_votes(&panel, 3) {
            DisputeOutcome::NoQuorum { cc, ic, abstain } => {
                assert_eq!((cc, ic, abstain), (0, 0, 3));
            }
            other => panic!("wrong outcome: {other:?}"),
        }
    }

    #[test]
    fn tally_non_voted_treated_as_abstain() {
        // A non-vote (vote = None) from a deregistered or
        // suspended arbitrator counts as Abstain at finalize time.
        let panel = vec![
            pm(Some(Vote::ConcludedCorrectly)),
            pm(Some(Vote::ConcludedCorrectly)),
            pm(None),
        ];
        match tally_votes(&panel, 3) {
            DisputeOutcome::Settled { cc, ic, abstain } => {
                // The None counts toward `abstain` rolled up.
                assert_eq!((cc, ic, abstain), (2, 0, 1));
            }
            other => panic!("wrong outcome: {other:?}"),
        }
    }

    #[test]
    fn tally_panel_5_two_two_one_no_quorum() {
        // Panel of 5: quorum = 3 non-abstain. 2-2-1 with one abstain
        // → tie → NoQuorum.
        let panel = vec![
            pm(Some(Vote::ConcludedCorrectly)),
            pm(Some(Vote::ConcludedCorrectly)),
            pm(Some(Vote::IncorrectlyConcluded)),
            pm(Some(Vote::IncorrectlyConcluded)),
            pm(Some(Vote::Abstain)),
        ];
        match tally_votes(&panel, 5) {
            DisputeOutcome::NoQuorum { cc, ic, abstain } => {
                assert_eq!((cc, ic, abstain), (2, 2, 1));
            }
            other => panic!("wrong outcome: {other:?}"),
        }
    }

    #[test]
    fn tally_panel_5_three_two_settles() {
        let panel = vec![
            pm(Some(Vote::ConcludedCorrectly)),
            pm(Some(Vote::ConcludedCorrectly)),
            pm(Some(Vote::ConcludedCorrectly)),
            pm(Some(Vote::IncorrectlyConcluded)),
            pm(Some(Vote::IncorrectlyConcluded)),
        ];
        match tally_votes(&panel, 5) {
            DisputeOutcome::Settled { cc, ic, abstain } => {
                assert_eq!((cc, ic, abstain), (3, 2, 0));
            }
            other => panic!("wrong outcome: {other:?}"),
        }
    }
}

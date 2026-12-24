//! Each phase of a dispute ends exactly at its deadline: the next one starts
//! at that instant, with no gap and no overlap.

use core::{
    fmt::Debug,
    future::Future,
    pin::pin,
    task::{Context, Poll, Waker},
};

use candid::Principal;

use super::{
    cast_vote, finalize, finalize::due_for_finalization, fixtures::*, submit_evidence, withdraw,
};
use crate::{
    api::deals::errors::EscrowError,
    memory::with_dispute,
    types::dispute::{DisputeId, DisputeOutcome, DisputePhase, Vote},
};

const EVIDENCE_ENDS: u64 = 1_000;
const VOTING_ENDS: u64 = 5_000;

/// The result of a call that never leaves the canister.
fn at_once<T>(call: impl Future<Output = T>) -> T {
    match pin!(call).poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(result) => result,
        Poll::Pending => panic!("the call waits for another canister"),
    }
}

/// An open dispute whose panel is every arbitrator there is, so a round
/// without votes asks nobody for random numbers.
fn dispute() -> (Principal, Vec<Principal>, DisputeId) {
    make_dispute_with_panel(
        70,
        71,
        &[72, 73, 74],
        DisputePhase::Evidence,
        EVIDENCE_ENDS,
        VOTING_ENDS,
    )
}

fn note() -> Option<String> {
    Some("a note".to_owned())
}

fn is_wrong_phase<T: Debug>(result: &Result<T, EscrowError>) -> bool {
    matches!(result, Err(EscrowError::InvalidDisputePhase { .. }))
}

#[test]
fn evidence_and_withdrawal_end_when_the_voting_starts() {
    let (payer, panel, id) = dispute();
    let agree = Some(Vote::ConcludedCorrectly);
    let vote = |now| cast_vote(panel[0], id, Vote::ConcludedCorrectly, now);

    let last = EVIDENCE_ENDS - 1;
    assert!(submit_evidence(payer, id, note(), None, None, last).is_ok());
    assert!(at_once(withdraw(payer, id, agree.clone(), last)).is_ok());
    assert!(is_wrong_phase(&vote(last)));

    assert!(is_wrong_phase(&submit_evidence(
        payer,
        id,
        note(),
        None,
        None,
        EVIDENCE_ENDS
    )));
    assert!(is_wrong_phase(&at_once(withdraw(
        payer,
        id,
        agree,
        EVIDENCE_ENDS
    ))));
    assert!(vote(EVIDENCE_ENDS).is_ok());
}

#[test]
fn the_voting_ends_when_the_dispute_can_be_finalized() {
    let (payer, panel, id) = dispute();
    let vote = |now| cast_vote(panel[0], id, Vote::Abstain, now);

    assert!(vote(VOTING_ENDS - 1).is_ok());
    assert!(is_wrong_phase(&at_once(finalize(
        payer,
        id,
        VOTING_ENDS - 1
    ))));

    assert!(is_wrong_phase(&vote(VOTING_ENDS)));
    let next_round = at_once(finalize(payer, id, VOTING_ENDS)).unwrap();
    assert_eq!(next_round.phase, DisputePhase::Voting);
    assert!(next_round.voting_deadline_ns > VOTING_ENDS);
}

#[test]
fn the_sweep_takes_a_dispute_at_its_voting_deadline_or_once_it_has_an_outcome() {
    let (_, _, id) = dispute();

    assert!(due_for_finalization(10, VOTING_ENDS - 1).is_empty());
    assert_eq!(due_for_finalization(10, VOTING_ENDS), vec![id]);

    with_dispute(id, |d| {
        d.outcome = Some(DisputeOutcome::Withdrawn {
            agreed: Vote::ConcludedCorrectly,
        });
    });
    assert_eq!(due_for_finalization(10, EVIDENCE_ENDS), vec![id]);
}

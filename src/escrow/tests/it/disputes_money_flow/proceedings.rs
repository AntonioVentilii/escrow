//! What happens while a dispute is open: rounds, evidence, who sees what, upgrades.

use candid::{Nat, Principal};
use escrow::{
    api::{
        deals::{
            errors::EscrowError,
            results::{DealView, GetDealResult},
        },
        disputes::{
            params::{CastVoteArgs, FinalizeDisputeArgs, OpenDisputeArgs},
            results::{
                CastVoteResult, FinalizeDisputeResult, OpenDisputeResult, SubmitEvidenceResult,
            },
        },
    },
    types::{
        deal::{DealStatus, ExpiryPolicy, Signature},
        dispute::{DisputePhase, Vote},
    },
    validation::MAX_EVIDENCE_PER_SUBMITTER,
};

use super::{
    arbitrators, spare_arbitrators, votes, Env, AMOUNT, PAST_DEAL_EXPIRY, PAST_EVIDENCE,
    PAST_VOTING,
};
use crate::utils::{
    pic_canister::PicCanisterTrait,
    setup::{payer, recipient},
};

#[test]
fn a_round_without_a_majority_moves_no_funds_and_keeps_the_dispute_open() {
    let env = Env::new();
    let deal = env.funded_deal();
    let dispute_id = env.open_dispute(deal.id);
    let held = env.subaccount_balance(&deal);
    let first_deadline_ns = env.dispute(dispute_id).voting_deadline_ns;

    env.advance(PAST_EVIDENCE);
    let round = env.close_round(dispute_id);

    // Every registered arbitrator is already on the panel: nobody to
    // draw, so the silent ones keep their seat for another round.
    assert_eq!(env.deal(deal.id).status, DealStatus::Disputed);
    assert_eq!(round.phase, DisputePhase::Voting);
    assert!(round.voting_deadline_ns > first_deadline_ns);
    assert!(round.replaced_arbitrators.is_empty());
    assert_eq!(env.subaccount_balance(&deal), held);

    // Closing again before the new deadline starts no further round.
    let again: FinalizeDisputeResult = env
        .escrow
        .update(
            payer(),
            "finalize_dispute",
            (FinalizeDisputeArgs { dispute_id },),
        )
        .expect("finalize_dispute call");
    assert!(matches!(
        again,
        FinalizeDisputeResult::Err(EscrowError::InvalidDisputePhase { .. })
    ));
    assert_eq!(
        env.dispute(dispute_id).voting_deadline_ns,
        round.voting_deadline_ns
    );

    let [first, second, _] = arbitrators();
    env.vote(first, dispute_id, Vote::IncorrectlyConcluded);
    env.vote(second, dispute_id, Vote::IncorrectlyConcluded);
    let resolved = env.close_round(dispute_id);

    assert_eq!(resolved.phase, DisputePhase::Resolved);
    assert_eq!(env.deal(deal.id).status, DealStatus::ArbitratedRefunded);
}

#[test]
fn a_new_round_replaces_the_silent_arbitrators_and_keeps_the_votes_cast() {
    let env = Env::new();
    for spare in spare_arbitrators() {
        env.register_arbitrator(spare);
    }
    let lf = env.ledger.fee;
    let deal = env.funded_deal();
    let dispute_id = env.open_dispute(deal.id);
    let drawn: Vec<Principal> = env
        .dispute(dispute_id)
        .panel
        .iter()
        .map(|m| m.principal)
        .collect();
    let [for_recipient, for_payer, silent] = [drawn[0], drawn[1], drawn[2]];

    env.advance(PAST_EVIDENCE);
    env.vote(for_recipient, dispute_id, Vote::ConcludedCorrectly);
    env.vote(for_payer, dispute_id, Vote::IncorrectlyConcluded);
    let round = env.close_round(dispute_id);

    assert_eq!(env.deal(deal.id).status, DealStatus::Disputed);
    assert_eq!(round.replaced_arbitrators, vec![silent]);
    assert_eq!(round.panel[0].principal, for_recipient);
    assert_eq!(round.panel[1].principal, for_payer);
    // The votes stay hidden into the new round: each is read back by its author.
    assert_eq!(votes(&round), vec![None, None, None]);
    assert_eq!(
        env.dispute_as(for_recipient, dispute_id).panel[0].vote,
        Some(Vote::ConcludedCorrectly)
    );
    assert_eq!(
        env.dispute_as(for_payer, dispute_id).panel[1].vote,
        Some(Vote::IncorrectlyConcluded)
    );
    let newcomer = round.panel[2].principal;
    assert!(!drawn.contains(&newcomer));
    assert_eq!(round.panel[2].vote, None);
    assert_eq!(env.arbitrator(newcomer).disputes_assigned, 1);

    let late: CastVoteResult = env
        .escrow
        .update(
            silent,
            "cast_vote",
            (CastVoteArgs {
                dispute_id,
                vote: Vote::IncorrectlyConcluded,
            },),
        )
        .expect("cast_vote call");
    assert!(matches!(
        late,
        CastVoteResult::Err(EscrowError::NotAssignedArbitrator)
    ));

    let recipient_before = env.balance(recipient());
    env.vote(newcomer, dispute_id, Vote::ConcludedCorrectly);
    let resolved = env.close_round(dispute_id);

    assert_eq!(resolved.phase, DisputePhase::Resolved);
    assert_eq!(env.deal(deal.id).status, DealStatus::ArbitratedSettled);
    // The winner absorbs the ledger fees of the three panel transfers
    // and of its own.
    assert!(env.balance(recipient()) - recipient_before >= AMOUNT - 4 * lf);
    assert_eq!(env.arbitrator(silent).disputes_voted, 0);
    assert_eq!(env.arbitrator(newcomer).disputes_voted, 1);
}

#[test]
fn evidence_is_capped_per_submitter() {
    let env = Env::new();
    let deal = env.funded_deal();
    let dispute_id = env.open_dispute(deal.id);

    for _ in 0..MAX_EVIDENCE_PER_SUBMITTER {
        let result = env.submit_evidence(payer(), dispute_id);
        assert!(
            matches!(result, SubmitEvidenceResult::Ok(_)),
            "submit_evidence: {result:?}"
        );
    }
    let refused = env.submit_evidence(payer(), dispute_id);
    assert!(
        matches!(
            refused,
            SubmitEvidenceResult::Err(EscrowError::TooMuchEvidence { max })
                if max == MAX_EVIDENCE_PER_SUBMITTER
        ),
        "submit_evidence: {refused:?}"
    );

    let other_party = env.submit_evidence(recipient(), dispute_id);
    assert!(
        matches!(other_party, SubmitEvidenceResult::Ok(_)),
        "the cap of one party leaves the other's room untouched: {other_party:?}"
    );
}

#[test]
fn deals_disputes_and_arbitrators_survive_an_upgrade_and_the_sweep_still_runs() {
    let env = Env::new();
    let disputed = env.funded_deal();
    let dispute_id = env.open_dispute(disputed.id);
    let expiring = env.funded_deal_with(Some(ExpiryPolicy::RefundToPayer));
    let snapshot = || {
        (
            format!("{:?}", env.deal(disputed.id)),
            format!("{:?}", env.deal(expiring.id)),
            format!("{:?}", env.dispute(dispute_id)),
            format!("{:?}", arbitrators().map(|a| env.arbitrator(a))),
            // Read from the indexes, which live in stable memory too.
            format!("{:?}", env.my_deals(recipient())),
            format!("{:?}", env.my_disputes(arbitrators()[0])),
            format!("{:?}", env.tokens_owned_by(payer())),
        )
    };
    let before = snapshot();
    let ids = |deals: Vec<DealView>| deals.into_iter().map(|d| d.id).collect::<Vec<_>>();
    let mut listed = ids(env.my_deals(recipient()));
    listed.sort_unstable();
    assert_eq!(listed, vec![disputed.id, expiring.id]);
    assert_eq!(env.my_disputes(arbitrators()[0]).len(), 1);
    assert_eq!(env.tokens_owned_by(payer()), vec![Nat::from(2_u64)]);

    // Twice: a canister that was itself upgraded upgrades just as well.
    env.upgrade();
    env.upgrade();

    assert_eq!(snapshot(), before);

    // The ID counters survived, and so did the configuration: the test
    // ledger is still allowed, or `create_deal` would refuse it.
    let next = env.funded_deal();
    assert_eq!(next.id, expiring.id + 1);
    assert_eq!(env.open_dispute(next.id), dispute_id + 1);

    // The expiry sweep `post_upgrade` re-armed settles the expired deal
    // on its own, without a call to `process_expired_deals`.
    env.advance(PAST_DEAL_EXPIRY);
    env.settle_sweeps();
    assert_eq!(env.deal(expiring.id).status, DealStatus::Aborted);
}

#[test]
fn a_party_opens_a_dispute_once_and_before_the_deal_expires() {
    let env = Env::new();
    let deal = env.funded_deal();
    let held = env.subaccount_balance(&deal);
    let open = |deal_id| -> OpenDisputeResult {
        env.escrow
            .update(recipient(), "open_dispute", (OpenDisputeArgs { deal_id },))
            .expect("open_dispute call")
    };

    let OpenDisputeResult::Ok(opened) = open(deal.id) else {
        panic!("open_dispute refused");
    };

    assert_eq!(opened.opened_by, recipient());
    let disputed = env.deal(deal.id);
    assert_eq!(disputed.status, DealStatus::Disputed);
    assert_eq!(disputed.dispute, Some(opened.id));
    assert_eq!(disputed.recipient_signature, Signature::No);
    assert_eq!(disputed.payer_signature, Signature::Empty);
    assert_eq!(env.subaccount_balance(&deal), held, "no funds move");

    let OpenDisputeResult::Ok(again) = open(deal.id) else {
        panic!("a second call refused");
    };
    assert_eq!(again.id, opened.id);
    assert_eq!(again.voting_deadline_ns, opened.voting_deadline_ns);

    let expired = env.funded_deal();
    env.pic.advance_time(PAST_DEAL_EXPIRY);
    let refused = open(expired.id);
    assert!(
        matches!(refused, OpenDisputeResult::Err(EscrowError::Expired)),
        "{refused:?}"
    );
}

#[test]
fn a_dispute_the_deal_cannot_pay_for_is_refused() {
    let env = Env::new();
    let deal = env.funded_deal();
    let held = env.subaccount_balance(&deal);
    // Three seats and the payout: four ledger fees above the amount.
    env.ledger.change_transfer_fee(AMOUNT / 4);

    let refused: OpenDisputeResult = env
        .escrow
        .update(
            payer(),
            "open_dispute",
            (OpenDisputeArgs { deal_id: deal.id },),
        )
        .expect("open_dispute call");

    assert!(
        matches!(
            refused,
            OpenDisputeResult::Err(EscrowError::AmountTooSmallForArbitration { min }) if min > AMOUNT
        ),
        "{refused:?}"
    );
    assert_eq!(env.deal(deal.id).status, DealStatus::Funded);
    assert_eq!(env.subaccount_balance(&deal), held);
}

#[test]
fn two_parties_opening_at_once_open_one_dispute() {
    let env = Env::with_ledger_on_another_subnet();
    let deal = env.funded_deal();
    let submit = |who| {
        env.escrow
            .submit(who, "open_dispute", OpenDisputeArgs { deal_id: deal.id })
    };

    let calls = [submit(payer()), submit(recipient())];

    let opened = calls
        .into_iter()
        .map(|call| env.escrow.reply(call))
        .filter(|result| matches!(result, OpenDisputeResult::Ok(_)))
        .count();
    assert_eq!(opened, 1);
    assert_eq!(env.my_disputes(payer()).len(), 1);
}

#[test]
fn the_sweep_still_decides_disputes_after_an_upgrade() {
    let env = Env::new();
    let deal = env.funded_deal();
    let dispute_id = env.open_dispute(deal.id);

    env.upgrade();

    env.advance(PAST_EVIDENCE);
    for arbitrator in arbitrators() {
        env.vote(arbitrator, dispute_id, Vote::ConcludedCorrectly);
    }
    env.advance(PAST_VOTING);
    env.settle_sweeps();
    assert_eq!(env.deal(deal.id).status, DealStatus::ArbitratedSettled);
}

#[test]
fn votes_stay_hidden_until_the_dispute_is_resolved() {
    let env = Env::new();
    let deal = env.funded_deal();
    let dispute_id = env.open_dispute(deal.id);
    let [first, second, third] = arbitrators();
    let seat = |principal: Principal| {
        env.dispute(dispute_id)
            .panel
            .iter()
            .position(|m| m.principal == principal)
            .expect("arbitrator on the panel")
    };
    let only = |at: usize, vote: Vote| {
        let mut expected = vec![None, None, None];
        expected[at] = Some(vote);
        expected
    };

    env.advance(PAST_EVIDENCE);
    let cast = env.vote(first, dispute_id, Vote::ConcludedCorrectly);
    assert_eq!(
        votes(&cast),
        only(seat(first), Vote::ConcludedCorrectly),
        "the reply to cast_vote shows only the caller's vote"
    );
    env.vote(second, dispute_id, Vote::IncorrectlyConcluded);

    // An arbitrator sees only their own vote, one who has not voted sees none.
    assert_eq!(
        votes(&env.dispute_as(second, dispute_id)),
        only(seat(second), Vote::IncorrectlyConcluded)
    );
    assert_eq!(
        votes(&env.dispute_as(third, dispute_id)),
        vec![None, None, None]
    );
    // The parties see the panel but no vote, in every view.
    for party in [payer(), recipient()] {
        let view = env.dispute_as(party, dispute_id);
        assert_eq!(view.panel.len(), 3);
        assert_eq!(votes(&view), vec![None, None, None]);
        let listed = env.my_disputes(party);
        let mine = listed
            .iter()
            .find(|d| d.id == dispute_id)
            .expect("dispute listed for a party");
        assert_eq!(votes(mine), vec![None, None, None]);
    }
    let listed = env.my_disputes(first);
    let mine = listed
        .iter()
        .find(|d| d.id == dispute_id)
        .expect("dispute listed for its arbitrator");
    assert_eq!(votes(mine), only(seat(first), Vote::ConcludedCorrectly));

    env.vote(third, dispute_id, Vote::ConcludedCorrectly);
    env.advance(PAST_VOTING);
    let resolved = env.finalize(dispute_id);
    assert_eq!(resolved.phase, DisputePhase::Resolved);

    let mut all = vec![None, None, None];
    all[seat(first)] = Some(Vote::ConcludedCorrectly);
    all[seat(second)] = Some(Vote::IncorrectlyConcluded);
    all[seat(third)] = Some(Vote::ConcludedCorrectly);
    assert_eq!(votes(&resolved), all, "finalize replies with every vote");
    for viewer in [payer(), recipient(), first, second, third] {
        assert_eq!(votes(&env.dispute_as(viewer, dispute_id)), all);
    }
}

#[test]
fn the_panel_reads_the_deal_it_judges_and_other_arbitrators_do_not() {
    let env = Env::new();
    let deal = env.funded_deal();
    env.open_dispute(deal.id);
    env.register_arbitrator(spare_arbitrators()[0]);

    let read = |caller: Principal| -> GetDealResult {
        env.escrow
            .query(caller, "get_deal", (deal.id,))
            .expect("get_deal call")
    };
    for arbitrator in arbitrators() {
        match read(arbitrator) {
            GetDealResult::Ok(view) => assert_eq!(view.amount, AMOUNT),
            GetDealResult::Err(e) => panic!("panel member {arbitrator}: {e:?}"),
        }
    }
    assert!(matches!(
        read(spare_arbitrators()[0]),
        GetDealResult::Err(EscrowError::NotAuthorised)
    ));
}

#[test]
fn only_the_parties_and_the_panel_may_finalize_a_dispute() {
    let env = Env::new();
    let deal = env.funded_deal();
    let dispute_id = env.open_dispute(deal.id);
    env.advance(PAST_EVIDENCE);
    for arbitrator in arbitrators() {
        env.vote(arbitrator, dispute_id, Vote::ConcludedCorrectly);
    }
    env.advance(PAST_VOTING);
    env.settle_sweeps();

    // A stranger learns nothing about the dispute, whatever its phase.
    let stranger = Principal::from_slice(&[77]);
    let refused: FinalizeDisputeResult = env
        .escrow
        .update(
            stranger,
            "finalize_dispute",
            (FinalizeDisputeArgs { dispute_id },),
        )
        .expect("finalize_dispute call");
    assert!(
        matches!(
            refused,
            FinalizeDisputeResult::Err(EscrowError::NotAuthorised)
        ),
        "{refused:?}"
    );

    // An arbitrator on the panel may.
    let finalized: FinalizeDisputeResult = env
        .escrow
        .update(
            arbitrators()[0],
            "finalize_dispute",
            (FinalizeDisputeArgs { dispute_id },),
        )
        .expect("finalize_dispute call");
    match finalized {
        FinalizeDisputeResult::Ok(view) => assert_eq!(view.phase, DisputePhase::Resolved),
        FinalizeDisputeResult::Err(e) => panic!("finalize_dispute: {e:?}"),
    }
}

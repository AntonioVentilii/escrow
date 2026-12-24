//! A majority of the panel decides.

use candid::encode_one;
use escrow::{
    api::disputes::params::FinalizeDisputeArgs,
    types::{
        deal::DealStatus,
        dispute::{DisputePhase, Vote},
        ledger_types::TransferLeg,
    },
};

use super::{arbitrators, paid_seats, recorded_seat_fee, Env, AMOUNT, PAST_EVIDENCE, PAST_VOTING};
use crate::utils::{
    setup::{payer, recipient},
    unanswered::land_as_escrow,
};

#[test]
fn finalize_majority_pays_panel_from_reserves_and_winner_the_full_amount() {
    let env = Env::new();
    let lf = env.ledger.fee;
    let deal = env.funded_deal();
    let reserve = deal.fees.dispute_reserve_per_party;
    assert_eq!(env.subaccount_balance(&deal), AMOUNT + 2 * reserve);

    let dispute_id = env.open_dispute(deal.id);
    let recipient_before = env.balance(recipient());
    let payer_before = env.balance(payer());

    env.advance(PAST_EVIDENCE);
    for arbitrator in arbitrators() {
        env.vote(arbitrator, dispute_id, Vote::ConcludedCorrectly);
    }
    env.advance(PAST_VOTING);
    env.finalize(dispute_id);

    let pool = 2 * reserve;
    let fee_per_arbitrator = pool / 3;
    let unused = pool - 3 * fee_per_arbitrator;
    let other_share = unused / 2;
    let prevailing_share = unused - other_share;

    let settled = env.deal(deal.id);
    assert_eq!(settled.status, DealStatus::ArbitratedSettled);
    assert!(settled.settled_at_ns.is_some() && settled.refunded_at_ns.is_none());
    for arbitrator in arbitrators() {
        assert_eq!(env.balance(arbitrator), fee_per_arbitrator);
    }
    assert_eq!(
        env.balance(recipient()) - recipient_before,
        AMOUNT + prevailing_share - 3 * lf - lf,
        "the winner gets the full amount; the panel is paid from the reserves"
    );
    // The loser's share of the rounding dust does not cover a ledger fee.
    assert_eq!(env.balance(payer()), payer_before);
    assert_eq!(env.subaccount_balance(&deal), other_share);
}

#[test]
fn finalize_twice_moves_no_more_funds() {
    let env = Env::new();
    let deal = env.funded_deal();
    let dispute_id = env.open_dispute(deal.id);

    env.advance(PAST_EVIDENCE);
    for arbitrator in arbitrators() {
        env.vote(arbitrator, dispute_id, Vote::IncorrectlyConcluded);
    }
    let payer_before = env.balance(payer());
    let recipient_before = env.balance(recipient());
    env.advance(PAST_VOTING);
    env.finalize(dispute_id);

    // The payer won: it gets the amount, minus the ledger fees of the three
    // seats and its own. What is left of the reserves is rounding dust.
    let payer_after = env.balance(payer());
    let recipient_after = env.balance(recipient());
    let subaccount_after = env.subaccount_balance(&deal);
    let dust = 2 * deal.fees.dispute_reserve_per_party % 3;
    assert_eq!(
        payer_after - payer_before,
        AMOUNT + dust - dust / 2 - 4 * env.ledger.fee
    );
    assert_eq!(recipient_after, recipient_before);

    env.finalize(dispute_id);

    let refunded = env.deal(deal.id);
    assert_eq!(refunded.status, DealStatus::ArbitratedRefunded);
    assert!(refunded.refunded_at_ns.is_some() && refunded.settled_at_ns.is_none());
    assert_eq!(env.balance(payer()), payer_after);
    assert_eq!(env.balance(recipient()), recipient_after);
    assert_eq!(env.subaccount_balance(&deal), subaccount_after);
}

#[test]
fn finalize_scores_each_arbitrator_once() {
    let env = Env::new();
    let deal = env.funded_deal();
    let dispute_id = env.open_dispute(deal.id);
    let [first, second, dissenter] = arbitrators();

    env.advance(PAST_EVIDENCE);
    env.vote(first, dispute_id, Vote::ConcludedCorrectly);
    env.vote(second, dispute_id, Vote::ConcludedCorrectly);
    env.vote(dissenter, dispute_id, Vote::IncorrectlyConcluded);
    env.advance(PAST_VOTING);
    env.finalize(dispute_id);
    env.finalize(dispute_id);

    for (arbitrator, with_majority) in [(first, 1), (second, 1), (dissenter, 0)] {
        let profile = env.arbitrator(arbitrator);
        assert_eq!(profile.disputes_voted, 1, "{arbitrator}");
        assert_eq!(
            profile.disputes_with_majority, with_majority,
            "{arbitrator}"
        );
    }
}

#[test]
fn finalize_retried_after_a_partial_panel_payout_closes_when_the_ledger_fee_drops() {
    let mut env = Env::with_ledger_on_another_subnet();
    let old_fee = env.ledger.fee;
    let deal = env.funded_deal();
    let reserve = deal.fees.dispute_reserve_per_party;
    let dispute_id = env.open_dispute(deal.id);
    let recipient_before = env.balance(recipient());

    env.advance(PAST_EVIDENCE);
    for arbitrator in arbitrators() {
        env.vote(arbitrator, dispute_id, Vote::ConcludedCorrectly);
    }
    // Past the voting deadline the sweep starts the finalize. The
    // ledger stops once it has paid the first arbitrator.
    env.pic.advance_time(PAST_VOTING);
    env.stop_ledger_after_the_first_panel_payout();
    env.settle_sweeps();
    let half_paid = env.dispute(dispute_id);
    assert_ne!(half_paid.phase, DisputePhase::Resolved);
    let paid_at_old_fee = paid_seats(&half_paid);
    assert!((1..3).contains(&paid_at_old_fee), "{paid_at_old_fee}");

    // The ledger comes back with a lower fee.
    let new_fee = old_fee / 2;
    env.ledger.set_transfer_fee(new_fee);
    env.ledger.start();
    env.finalize(dispute_id);

    let pool = 2 * reserve;
    let fee_per_arbitrator = pool / 3;
    let unused = pool - 3 * fee_per_arbitrator;
    let other_share = unused / 2;
    let prevailing_share = unused - other_share;
    let panel_fees = paid_at_old_fee * old_fee + (3 - paid_at_old_fee) * new_fee;

    assert_eq!(env.deal(deal.id).status, DealStatus::ArbitratedSettled);
    for arbitrator in arbitrators() {
        assert_eq!(env.balance(arbitrator), fee_per_arbitrator);
    }
    assert_eq!(
        env.balance(recipient()) - recipient_before,
        AMOUNT + prevailing_share - panel_fees - new_fee,
        "the winner bears the fees the panel transfers actually cost"
    );
    assert_eq!(env.subaccount_balance(&deal), other_share);

    let recipient_after = env.balance(recipient());
    env.finalize(dispute_id);
    assert_eq!(env.balance(recipient()), recipient_after);
    assert_eq!(env.subaccount_balance(&deal), other_share);
}

#[test]
fn finalize_closes_after_a_panel_payout_landed_unanswered_and_the_ledger_fee_dropped() {
    let env = Env::with_ledger_on_the_nns_subnet();
    let old_fee = env.ledger.fee;
    let deal = env.funded_deal();
    let reserve = deal.fees.dispute_reserve_per_party;
    let dispute_id = env.open_dispute(deal.id);
    let recipient_before = env.balance(recipient());
    let payer_before = env.balance(payer());

    env.advance(PAST_EVIDENCE);
    for arbitrator in arbitrators() {
        env.vote(arbitrator, dispute_id, Vote::ConcludedCorrectly);
    }
    // The first panel transfer lands, but its reply never reaches the
    // escrow: the seat stays unpaid and the transfer stays recorded.
    let finalize_call = (
        payer(),
        "finalize_dispute",
        encode_one(FinalizeDisputeArgs { dispute_id }).expect("encode"),
    );
    let pending = env.leave_unanswered(deal.id, PAST_VOTING, finalize_call);
    assert_eq!(pending.leg, TransferLeg::ArbitratorFee);
    assert_eq!(paid_seats(&env.dispute(dispute_id)), 0);
    land_as_escrow(&env.escrow, &env.ledger, &deal, &pending);

    // The fee drops before the retry, which resends the landed transfer
    // and gets `Duplicate`: that transfer paid the old fee.
    let new_fee = old_fee / 2;
    env.ledger.change_transfer_fee(new_fee);
    let resolved = env.finalize(dispute_id);

    let pool = 2 * reserve;
    let fee_per_arbitrator = pool / 3;
    let unused = pool - 3 * fee_per_arbitrator;
    let other_share = unused / 2;
    let prevailing_share = unused - other_share;

    assert_eq!(resolved.phase, DisputePhase::Resolved);
    assert_eq!(env.deal(deal.id).status, DealStatus::ArbitratedSettled);
    assert_eq!(env.deal(deal.id).pending_transfer, None);
    assert_eq!(recorded_seat_fee(&resolved, &pending), Some(old_fee));
    for arbitrator in arbitrators() {
        assert_eq!(env.balance(arbitrator), fee_per_arbitrator);
    }
    assert_eq!(
        env.balance(recipient()) - recipient_before,
        AMOUNT + prevailing_share - old_fee - 2 * new_fee - new_fee,
        "the winner bears the fees the panel transfers actually cost"
    );
    // The loser's share of the rounding dust does not cover a ledger fee.
    assert_eq!(env.balance(payer()), payer_before);
    assert_eq!(env.subaccount_balance(&deal), other_share);

    let recipient_after = env.balance(recipient());
    env.finalize(dispute_id);
    assert_eq!(env.balance(recipient()), recipient_after);
    assert_eq!(env.balance(payer()), payer_before);
    for arbitrator in arbitrators() {
        assert_eq!(env.balance(arbitrator), fee_per_arbitrator);
    }
    assert_eq!(env.subaccount_balance(&deal), other_share);
}

#[test]
fn finalize_records_the_new_fee_for_a_panel_payout_that_never_reached_the_ledger() {
    let env = Env::with_ledger_on_the_nns_subnet();
    let old_fee = env.ledger.fee;
    let deal = env.funded_deal();
    let reserve = deal.fees.dispute_reserve_per_party;
    let dispute_id = env.open_dispute(deal.id);
    let recipient_before = env.balance(recipient());
    let payer_before = env.balance(payer());

    env.advance(PAST_EVIDENCE);
    for arbitrator in arbitrators() {
        env.vote(arbitrator, dispute_id, Vote::ConcludedCorrectly);
    }
    // The first panel transfer meets a stopped ledger and gets no
    // answer, but unlike a lost reply it never lands.
    let finalize_call = (
        payer(),
        "finalize_dispute",
        encode_one(FinalizeDisputeArgs { dispute_id }).expect("encode"),
    );
    let pending = env.leave_unanswered(deal.id, PAST_VOTING, finalize_call);
    assert_eq!(pending.leg, TransferLeg::ArbitratorFee);
    assert_eq!(pending.ledger_fee, Some(old_fee));

    // The fee drops before the retry, whose resend lands as a new
    // transaction: it pays the new fee, not the one recorded with the
    // first attempt.
    let new_fee = old_fee / 2;
    env.ledger.change_transfer_fee(new_fee);
    let resolved = env.finalize(dispute_id);

    let pool = 2 * reserve;
    let fee_per_arbitrator = pool / 3;
    let unused = pool - 3 * fee_per_arbitrator;
    let other_share = unused / 2;
    let prevailing_share = unused - other_share;

    assert_eq!(resolved.phase, DisputePhase::Resolved);
    assert_eq!(env.deal(deal.id).pending_transfer, None);
    assert_eq!(recorded_seat_fee(&resolved, &pending), Some(new_fee));
    for arbitrator in arbitrators() {
        assert_eq!(env.balance(arbitrator), fee_per_arbitrator);
    }
    assert_eq!(
        env.balance(recipient()) - recipient_before,
        AMOUNT + prevailing_share - 3 * new_fee - new_fee,
        "the winner bears the fees the panel transfers actually cost"
    );
    assert_eq!(env.balance(payer()), payer_before);
    assert_eq!(env.subaccount_balance(&deal), other_share);
}

#[test]
fn finalize_with_a_free_panel_charges_no_panel_ledger_fees() {
    let env = Env::new();
    let lf = env.ledger.fee;
    env.configure(|config| {
        config.dispute_config.arbitration_fee_bps = 0;
        config.dispute_config.arbitration_min_fee = 0;
    });

    let deal = env.funded_deal();
    assert_eq!(deal.fees.dispute_reserve_per_party, 0);
    let dispute_id = env.open_dispute(deal.id);
    let recipient_before = env.balance(recipient());

    env.advance(PAST_EVIDENCE);
    for arbitrator in arbitrators() {
        env.vote(arbitrator, dispute_id, Vote::ConcludedCorrectly);
    }
    env.advance(PAST_VOTING);
    env.finalize(dispute_id);

    assert_eq!(env.deal(deal.id).status, DealStatus::ArbitratedSettled);
    assert_eq!(env.balance(recipient()) - recipient_before, AMOUNT - lf);
    assert_eq!(env.subaccount_balance(&deal), 0);
}

//! The parties agree on an outcome themselves.

use core::time::Duration;

use candid::{decode_one, encode_one, Principal};
use escrow::{
    api::{
        deals::{errors::EscrowError, results::DealView},
        disputes::{params::WithdrawDisputeArgs, results::WithdrawDisputeResult},
    },
    types::{
        deal::DealStatus,
        dispute::{DisputeId, DisputeOutcome, DisputePhase, Vote},
        ledger_types::TransferLeg,
    },
};

use super::{arbitrators, paid_seats, recorded_seat_fee, Env, AMOUNT, PAST_EVIDENCE, PAST_VOTING};
use crate::utils::{
    pic_canister::PicCanisterTrait,
    setup::{claimer, payer, recipient, INITIAL_BALANCE},
    unanswered::land_as_escrow,
};

#[test]
fn withdraw_pays_reduced_fee_and_returns_the_rest_of_the_reserves() {
    let env = Env::new();
    let lf = env.ledger.fee;
    let deal = env.funded_deal();
    let reserve = deal.fees.dispute_reserve_per_party;

    let dispute_id = env.open_dispute(deal.id);
    let recipient_before = env.balance(recipient());
    let payer_before = env.balance(payer());

    env.propose_withdraw(payer(), dispute_id, Vote::ConcludedCorrectly);
    env.propose_withdraw(recipient(), dispute_id, Vote::ConcludedCorrectly);

    let pool = 2 * reserve * u128::from(deal.fees.withdraw_fee_pct) / 100;
    let fee_per_arbitrator = pool / 3;
    let unused = 2 * reserve - 3 * fee_per_arbitrator;
    let other_share = unused / 2;
    let prevailing_share = unused - other_share;

    assert_eq!(env.deal(deal.id).status, DealStatus::ArbitratedSettled);
    for arbitrator in arbitrators() {
        assert_eq!(env.balance(arbitrator), fee_per_arbitrator);
    }
    assert_eq!(
        env.balance(recipient()) - recipient_before,
        AMOUNT + prevailing_share - 3 * lf - lf
    );
    assert_eq!(env.balance(payer()) - payer_before, other_share - lf);
    assert_eq!(env.subaccount_balance(&deal), 0);
}

#[test]
fn withdraw_retry_after_ledger_failure_keeps_the_recorded_agreement() {
    let env = Env::new();
    let lf = env.ledger.fee;
    let ledger_controller = Principal::from_slice(&[10, 0, 1]);
    let deal = env.funded_deal();
    let reserve = deal.fees.dispute_reserve_per_party;
    let dispute_id = env.open_dispute(deal.id);
    let recipient_before = env.balance(recipient());

    // Both parties agree the deal concluded correctly, but the ledger
    // is down: the agreement is recorded and the payouts fail.
    env.propose_withdraw(payer(), dispute_id, Vote::ConcludedCorrectly);
    env.pic
        .stop_canister(env.ledger.principal(), Some(ledger_controller))
        .expect("stop ledger");
    let failed: WithdrawDisputeResult = env
        .escrow
        .update(
            recipient(),
            "withdraw_dispute",
            (WithdrawDisputeArgs {
                dispute_id,
                proposal: Some(Vote::ConcludedCorrectly),
            },),
        )
        .expect("withdraw_dispute call");
    assert!(matches!(failed, WithdrawDisputeResult::Err(_)));

    // The payer then tries to flip the agreement, which retries it.
    env.pic
        .start_canister(env.ledger.principal(), Some(ledger_controller))
        .expect("start ledger");
    env.propose_withdraw(payer(), dispute_id, Vote::IncorrectlyConcluded);

    let pool = 2 * reserve * u128::from(deal.fees.withdraw_fee_pct) / 100;
    let fee_per_arbitrator = pool / 3;
    let unused = 2 * reserve - 3 * fee_per_arbitrator;
    let prevailing_share = unused - unused / 2;

    assert_eq!(
        env.deal(deal.id).status,
        DealStatus::ArbitratedSettled,
        "the retry settles the recorded agreement, not the changed proposal"
    );
    assert_eq!(
        env.balance(recipient()) - recipient_before,
        AMOUNT + prevailing_share - 3 * lf - lf
    );
    assert_eq!(env.subaccount_balance(&deal), 0);
}

/// A dispute whose parties agreed on `ConcludedCorrectly` while the
/// ledger was down, now past the evidence window with the ledger back.
fn agreed_but_unpaid(env: &Env) -> (DealView, DisputeId) {
    let deal = env.funded_deal();
    let dispute_id = env.open_dispute(deal.id);
    env.propose_withdraw(payer(), dispute_id, Vote::ConcludedCorrectly);
    env.pic
        .stop_canister(env.ledger.principal(), Some(env.ledger.controller))
        .expect("stop ledger");
    let failed: WithdrawDisputeResult = env
        .escrow
        .update(
            recipient(),
            "withdraw_dispute",
            (WithdrawDisputeArgs {
                dispute_id,
                proposal: Some(Vote::ConcludedCorrectly),
            },),
        )
        .expect("withdraw_dispute call");
    assert!(matches!(failed, WithdrawDisputeResult::Err(_)));
    env.advance(PAST_EVIDENCE);
    env.settle_sweeps();
    env.start_ledger();
    assert_eq!(env.deal(deal.id).status, DealStatus::Disputed);
    (deal, dispute_id)
}

fn assert_withdrawn_to_recipient(env: &Env, deal: &DealView, dispute_id: DisputeId) {
    let lf = env.ledger.fee;
    let reserves = 2 * deal.fees.dispute_reserve_per_party;
    let fee_per_arbitrator = reserves * u128::from(deal.fees.withdraw_fee_pct) / 100 / 3;
    let unused = reserves - 3 * fee_per_arbitrator;
    assert_eq!(
        env.dispute(dispute_id).outcome,
        Some(DisputeOutcome::Withdrawn {
            agreed: Vote::ConcludedCorrectly
        })
    );
    assert_eq!(env.deal(deal.id).status, DealStatus::ArbitratedSettled);
    assert_eq!(
        env.balance(recipient()),
        INITIAL_BALANCE - deal.fees.dispute_reserve_per_party - 2 * lf + AMOUNT + unused
            - unused / 2
            - 4 * lf
    );
    assert_eq!(env.subaccount_balance(deal), 0);
}

#[test]
fn the_sweep_finishes_an_agreed_withdrawal_after_the_evidence_window() {
    let env = Env::new();
    let (deal, dispute_id) = agreed_but_unpaid(&env);

    env.advance(PAST_VOTING);
    env.settle_sweeps();

    assert_withdrawn_to_recipient(&env, &deal, dispute_id);
}

#[test]
fn a_party_finishes_an_agreed_withdrawal_after_the_evidence_window() {
    let env = Env::new();
    let (deal, dispute_id) = agreed_but_unpaid(&env);

    env.propose_withdraw(payer(), dispute_id, Vote::ConcludedCorrectly);

    assert_withdrawn_to_recipient(&env, &deal, dispute_id);
}

#[test]
fn finalize_finishes_an_agreed_withdrawal_before_the_voting_deadline() {
    let env = Env::new();
    let (deal, dispute_id) = agreed_but_unpaid(&env);

    env.finalize(dispute_id);

    assert_withdrawn_to_recipient(&env, &deal, dispute_id);
}

#[test]
fn withdraw_retried_after_a_partial_panel_payout_leaves_nothing_when_the_ledger_fee_rises() {
    let mut env = Env::with_ledger_on_another_subnet();
    let old_fee = env.ledger.fee;
    let deal = env.funded_deal();
    let reserve = deal.fees.dispute_reserve_per_party;
    let dispute_id = env.open_dispute(deal.id);
    let recipient_before = env.balance(recipient());
    let payer_before = env.balance(payer());

    // The parties agree; the ledger stops once the first arbitrator
    // has been paid.
    env.propose_withdraw(payer(), dispute_id, Vote::ConcludedCorrectly);
    let message = env
        .pic
        .submit_call(
            env.escrow.canister_id(),
            recipient(),
            "withdraw_dispute",
            encode_one(WithdrawDisputeArgs {
                dispute_id,
                proposal: Some(Vote::ConcludedCorrectly),
            })
            .expect("encode"),
        )
        .expect("submit withdraw_dispute");
    env.stop_ledger_after_the_first_panel_payout();
    let reply = env.pic.await_call(message).expect("escrow reply");
    let stopped: WithdrawDisputeResult = decode_one(&reply).expect("decode");
    assert!(
        matches!(stopped, WithdrawDisputeResult::Err(_)),
        "{stopped:?}"
    );
    let paid_at_old_fee = paid_seats(&env.dispute(dispute_id));
    assert!((1..3).contains(&paid_at_old_fee), "{paid_at_old_fee}");

    // The ledger comes back with a higher fee.
    let new_fee = old_fee * 2;
    env.ledger.set_transfer_fee(new_fee);
    env.start_ledger();
    env.propose_withdraw(recipient(), dispute_id, Vote::ConcludedCorrectly);

    let pool = 2 * reserve * u128::from(deal.fees.withdraw_fee_pct) / 100;
    let fee_per_arbitrator = pool / 3;
    let unused = 2 * reserve - 3 * fee_per_arbitrator;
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
    assert_eq!(env.balance(payer()) - payer_before, other_share - new_fee);
    assert_eq!(env.subaccount_balance(&deal), 0);
}

#[test]
fn withdraw_leaves_nothing_after_a_panel_payout_landed_unanswered_and_the_ledger_fee_rose() {
    let env = Env::with_ledger_on_the_nns_subnet();
    let old_fee = env.ledger.fee;
    let deal = env.funded_deal();
    let reserve = deal.fees.dispute_reserve_per_party;
    let dispute_id = env.open_dispute(deal.id);
    let recipient_before = env.balance(recipient());
    let payer_before = env.balance(payer());

    // The parties agree; the first panel transfer lands, but its reply
    // never reaches the escrow.
    env.propose_withdraw(payer(), dispute_id, Vote::ConcludedCorrectly);
    let agree_call = (
        recipient(),
        "withdraw_dispute",
        encode_one(WithdrawDisputeArgs {
            dispute_id,
            proposal: Some(Vote::ConcludedCorrectly),
        })
        .expect("encode"),
    );
    let pending = env.leave_unanswered(deal.id, Duration::ZERO, agree_call);
    assert_eq!(pending.leg, TransferLeg::ArbitratorFee);
    assert_eq!(paid_seats(&env.dispute(dispute_id)), 0);
    land_as_escrow(&env.escrow, &env.ledger, &deal, &pending);

    // The fee rises before the retry. Recording the new fee for the
    // landed transfer would deduct too much from the winner and leave
    // the difference in the subaccount.
    let new_fee = old_fee * 2;
    env.ledger.change_transfer_fee(new_fee);
    env.propose_withdraw(recipient(), dispute_id, Vote::ConcludedCorrectly);

    let pool = 2 * reserve * u128::from(deal.fees.withdraw_fee_pct) / 100;
    let fee_per_arbitrator = pool / 3;
    let unused = 2 * reserve - 3 * fee_per_arbitrator;
    let other_share = unused / 2;
    let prevailing_share = unused - other_share;

    let resolved = env.dispute(dispute_id);
    assert_eq!(resolved.phase, DisputePhase::Resolved);
    assert_eq!(env.deal(deal.id).status, DealStatus::ArbitratedSettled);
    assert_eq!(recorded_seat_fee(&resolved, &pending), Some(old_fee));
    for arbitrator in arbitrators() {
        assert_eq!(env.balance(arbitrator), fee_per_arbitrator);
    }
    assert_eq!(
        env.balance(recipient()) - recipient_before,
        AMOUNT + prevailing_share - old_fee - 2 * new_fee - new_fee,
        "the winner bears the fees the panel transfers actually cost"
    );
    assert_eq!(env.balance(payer()) - payer_before, other_share - new_fee);
    assert_eq!(env.subaccount_balance(&deal), 0);
}

fn propose(
    env: &Env,
    caller: Principal,
    dispute_id: DisputeId,
    proposal: Option<Vote>,
) -> WithdrawDisputeResult {
    env.escrow
        .update(
            caller,
            "withdraw_dispute",
            (WithdrawDisputeArgs {
                dispute_id,
                proposal,
            },),
        )
        .expect("withdraw_dispute call")
}

#[test]
fn only_the_parties_agree_on_a_withdrawal() {
    let env = Env::new();
    let deal = env.funded_deal();
    let dispute_id = env.open_dispute(deal.id);
    env.propose_withdraw(recipient(), dispute_id, Vote::ConcludedCorrectly);

    for outsider in [arbitrators()[0], claimer()] {
        let refused = propose(&env, outsider, dispute_id, Some(Vote::ConcludedCorrectly));
        assert!(
            matches!(
                refused,
                WithdrawDisputeResult::Err(EscrowError::NotAuthorised)
            ),
            "{refused:?}"
        );
    }

    let open = env.dispute(dispute_id);
    assert_eq!(open.payer_withdraw_proposal, None);
    assert_eq!(open.outcome, None);
    assert_eq!(env.deal(deal.id).status, DealStatus::Disputed);
}

#[test]
fn a_retracted_proposal_binds_nobody() {
    let env = Env::new();
    let deal = env.funded_deal();
    let held = env.subaccount_balance(&deal);
    let dispute_id = env.open_dispute(deal.id);
    env.propose_withdraw(payer(), dispute_id, Vote::ConcludedCorrectly);

    let retracted = propose(&env, payer(), dispute_id, None);
    assert!(
        matches!(retracted, WithdrawDisputeResult::Ok(_)),
        "{retracted:?}"
    );
    env.propose_withdraw(recipient(), dispute_id, Vote::ConcludedCorrectly);

    let open = env.dispute(dispute_id);
    assert_eq!(open.phase, DisputePhase::Evidence);
    assert_eq!(open.payer_withdraw_proposal, None);
    assert_eq!(env.subaccount_balance(&deal), held, "no funds move");
}

#[test]
fn the_unused_reserve_goes_back_once_when_the_main_payout_is_retried() {
    let env = Env::with_ledger_on_another_subnet();
    let lf = env.ledger.fee;
    let deal = env.funded_deal();
    let reserve = deal.fees.dispute_reserve_per_party;
    let dispute_id = env.open_dispute(deal.id);
    let recipient_before = env.balance(recipient());
    let payer_before = env.balance(payer());
    env.propose_withdraw(payer(), dispute_id, Vote::ConcludedCorrectly);

    // The ledger stops once the payer has its half of the unused reserve,
    // before the recipient is paid.
    let message = env
        .pic
        .submit_call(
            env.escrow.canister_id(),
            recipient(),
            "withdraw_dispute",
            encode_one(WithdrawDisputeArgs {
                dispute_id,
                proposal: Some(Vote::ConcludedCorrectly),
            })
            .expect("encode"),
        )
        .expect("submit withdraw_dispute");
    for _ in 0..300 {
        if env.balance(payer()) > payer_before {
            break;
        }
        env.pic.tick();
    }
    env.ledger.stop();
    let reply = env.pic.await_call(message).expect("escrow reply");
    let stopped: WithdrawDisputeResult = decode_one(&reply).expect("decode");
    assert!(
        matches!(stopped, WithdrawDisputeResult::Err(_)),
        "{stopped:?}"
    );
    env.ledger.start();

    env.propose_withdraw(recipient(), dispute_id, Vote::ConcludedCorrectly);

    let panel = 3 * (2 * reserve * u128::from(deal.fees.withdraw_fee_pct) / 100 / 3);
    let unused = 2 * reserve - panel;
    assert_eq!(env.balance(payer()) - payer_before, unused / 2 - lf);
    assert_eq!(
        env.balance(recipient()) - recipient_before,
        AMOUNT + unused - unused / 2 - 4 * lf
    );
    assert_eq!(env.deal(deal.id).status, DealStatus::ArbitratedSettled);
}

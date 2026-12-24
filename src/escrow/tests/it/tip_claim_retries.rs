//! A tip claim whose payout got no answer: its claimer, and nobody else, is
//! paid once, by a retry or by the expiry sweep.

use core::time::Duration;

use candid::{encode_one, Principal};
use escrow::{
    api::deals::{
        errors::EscrowError,
        results::{AcceptDealResult, DealView},
    },
    types::{deal::DealStatus, ledger_types::TransferLeg},
};

use crate::{
    ledger_dedup::{
        claim, claim_args, claim_as, create_tip, deal_account, hours, leave_unanswered, pass,
        pending_transfer, setup,
    },
    utils::{
        setup::{get_deal, payer, recipient},
        unanswered::land_as_escrow,
    },
};

fn stranger() -> Principal {
    Principal::from_slice(&[5])
}

fn claim_call(tip: &DealView) -> (Principal, &'static str, Vec<u8>) {
    (
        recipient(),
        "accept_deal",
        encode_one(claim_args(tip)).expect("encode"),
    )
}

#[test]
fn an_unanswered_tip_claim_is_retried_by_its_claimer_and_refused_to_anyone_else() {
    let (pic, escrow, ledger) = setup();
    let tip = create_tip(&pic, &escrow, &ledger, hours(1));
    let claimer_before = ledger.balance_of_owner(recipient());

    let pending = leave_unanswered(
        &pic,
        &escrow,
        &ledger,
        tip.id,
        Duration::ZERO,
        claim_call(&tip),
    );
    assert_eq!(pending.leg, TransferLeg::SettlementPayout);
    assert_eq!(pending.to.owner, recipient());
    // The claimer is bound only with a payout that landed.
    let in_flight = get_deal(&escrow, payer(), tip.id);
    assert_eq!(in_flight.status, DealStatus::Funded);
    assert_eq!(in_flight.recipient, None);

    // The recorded payout may have landed: the tip is the claimer's.
    let hijack = claim_as(&escrow, &tip, stranger());
    assert!(
        matches!(
            hijack,
            AcceptDealResult::Err(EscrowError::RecipientMismatch)
        ),
        "{hijack:?}"
    );
    assert_eq!(
        get_deal(&escrow, payer(), tip.id).pending_transfer,
        Some(pending.clone())
    );

    let retried = claim(&escrow, &tip);

    assert!(matches!(retried, AcceptDealResult::Ok(_)), "{retried:?}");
    let settled = get_deal(&escrow, payer(), tip.id);
    assert_eq!(settled.status, DealStatus::Settled);
    assert_eq!(settled.recipient, Some(recipient()));
    assert_eq!(settled.pending_transfer, None);
    assert_eq!(
        ledger.balance_of_owner(recipient()) - claimer_before,
        pending.amount
    );

    let again = claim(&escrow, &tip);

    assert!(matches!(again, AcceptDealResult::Ok(_)), "{again:?}");
    assert_eq!(
        ledger.balance_of_owner(recipient()) - claimer_before,
        pending.amount
    );
    assert_eq!(ledger.balance_of_owner(stranger()), 0);
}

#[test]
fn a_tip_claim_that_landed_unanswered_is_paid_once() {
    let (pic, escrow, ledger) = setup();
    let tip = create_tip(&pic, &escrow, &ledger, hours(1));
    let claimer_before = ledger.balance_of_owner(recipient());
    let pending = leave_unanswered(
        &pic,
        &escrow,
        &ledger,
        tip.id,
        Duration::ZERO,
        claim_call(&tip),
    );
    land_as_escrow(&escrow, &ledger, &tip, &pending);

    let retried = claim(&escrow, &tip);

    assert!(matches!(retried, AcceptDealResult::Ok(_)), "{retried:?}");
    let settled = get_deal(&escrow, payer(), tip.id);
    assert_eq!(settled.status, DealStatus::Settled);
    assert_eq!(settled.recipient, Some(recipient()));
    assert_eq!(
        ledger.balance_of_owner(recipient()) - claimer_before,
        pending.amount
    );
    assert_eq!(
        ledger.balance_of(deal_account(&escrow, &tip)),
        tip.fees.escrow_fee
    );
}

#[test]
fn a_tip_claimed_in_time_is_paid_by_a_retry_after_expiry() {
    let (pic, escrow, ledger) = setup();
    let lifetime = Duration::from_mins(2);
    let tip = create_tip(&pic, &escrow, &ledger, lifetime);
    let claimer_before = ledger.balance_of_owner(recipient());
    let pending = leave_unanswered(
        &pic,
        &escrow,
        &ledger,
        tip.id,
        Duration::ZERO,
        claim_call(&tip),
    );
    // Too soon for the housekeeping sweep, which would pay the claim itself.
    pic.advance_time(lifetime);

    let late = claim_as(&escrow, &tip, stranger());
    assert!(
        matches!(late, AcceptDealResult::Err(EscrowError::Expired)),
        "{late:?}"
    );
    assert_eq!(pending_transfer(&escrow, tip.id), pending);

    let retried = claim(&escrow, &tip);

    assert!(matches!(retried, AcceptDealResult::Ok(_)), "{retried:?}");
    assert_eq!(
        ledger.balance_of_owner(recipient()) - claimer_before,
        pending.amount
    );
}

#[test]
fn the_expiry_sweep_pays_an_unanswered_tip_claim_to_its_claimer() {
    let (pic, escrow, ledger) = setup();
    let tip = create_tip(&pic, &escrow, &ledger, hours(1));
    let claimer_before = ledger.balance_of_owner(recipient());
    let pending = leave_unanswered(
        &pic,
        &escrow,
        &ledger,
        tip.id,
        Duration::ZERO,
        claim_call(&tip),
    );
    land_as_escrow(&escrow, &ledger, &tip, &pending);
    let payer_before = ledger.balance_of_owner(payer());

    // The expiry sweep finds the claim in flight and resends it rather
    // than refunding the tip.
    pass(&pic, hours(2));

    let settled = get_deal(&escrow, payer(), tip.id);
    assert_eq!(settled.status, DealStatus::Settled);
    assert_eq!(settled.recipient, Some(recipient()));
    assert_eq!(
        ledger.balance_of_owner(recipient()) - claimer_before,
        pending.amount
    );
    assert_eq!(ledger.balance_of_owner(payer()), payer_before);
}

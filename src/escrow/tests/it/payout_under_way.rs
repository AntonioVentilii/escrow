//! A two-party deal whose outcome is decided but not paid yet: the outcome
//! can no longer change, and the payout can always be finished.

use core::time::Duration;
use std::sync::Arc;

use candid::{encode_one, Principal};
use escrow::{
    api::{
        admin::results::UpdateConfigResult,
        deals::{
            errors::EscrowError,
            params::{CancelDealArgs, ConsentDealArgs, FundDealArgs},
            results::{CancelDealResult, ConsentDealResult, DealView, SignDealResult},
        },
        disputes::{params::OpenDisputeArgs, results::OpenDisputeResult},
    },
    types::{
        deal::{Consent, DealStatus},
        ledger_types::TransferLeg,
        state::Config,
    },
};
use pocket_ic::PocketIc;

use crate::{
    ledger_dedup::{cancel, consent, create_bound, leave_unanswered, setup, AMOUNT},
    utils::{
        icrc_ledger::IcrcLedger,
        pic_canister::{tick_until, PicCanister, PicCanisterTrait},
        setup::{admin, get_deal, payer, recipient},
        unanswered::land_as_escrow,
    },
};

/// A deal both parties have paid into, with the ledger where a test can stop
/// it before a transfer arrives.
pub fn funded() -> (Arc<PocketIc>, PicCanister, IcrcLedger, DealView) {
    let (pic, escrow, ledger) = setup();
    let deal = create_bound(&pic, &escrow, &ledger);
    let reserve = deal.fees.dispute_reserve_per_party;
    ledger.approve(recipient(), escrow.canister_id(), reserve + ledger.fee);
    consent(&escrow, deal.id);
    (pic, escrow, ledger, deal)
}

pub fn sign(escrow: &PicCanister, who: Principal, endpoint: &str, deal_id: u64) -> SignDealResult {
    escrow
        .update(who, endpoint, (FundDealArgs { deal_id },))
        .expect("sign call")
}

fn refuses_a_dispute(escrow: &PicCanister, deal_id: u64) {
    let disputed: OpenDisputeResult = escrow
        .update(payer(), "open_dispute", (OpenDisputeArgs { deal_id },))
        .expect("open_dispute call");
    assert!(
        matches!(
            disputed,
            OpenDisputeResult::Err(EscrowError::InvalidState { .. })
        ),
        "{disputed:?}"
    );
}

/// Both parties sign through `endpoint`, the first transfer of the payout
/// lands and its reply is lost. The other signature and a dispute are
/// refused; the same signature finishes the payout, once.
fn the_outcome_stands(endpoint: &str, other: &str, leg: TransferLeg, outcome: &DealStatus) {
    let (pic, escrow, ledger, deal) = funded();
    let before = balances(&ledger);
    let first = sign(&escrow, recipient(), endpoint, deal.id);
    assert!(matches!(first, SignDealResult::Ok(_)), "{first:?}");

    let pending = leave_unanswered(
        &pic,
        &escrow,
        &ledger,
        deal.id,
        Duration::ZERO,
        (
            payer(),
            endpoint,
            encode_one(FundDealArgs { deal_id: deal.id }).expect("encode"),
        ),
    );
    assert_eq!(pending.leg, leg);
    land_as_escrow(&escrow, &ledger, &deal, &pending);

    let changed = sign(&escrow, payer(), other, deal.id);
    assert!(
        matches!(
            changed,
            SignDealResult::Err(EscrowError::InvalidState { .. })
        ),
        "{changed:?}"
    );
    refuses_a_dispute(&escrow, deal.id);

    let repeated = sign(&escrow, payer(), endpoint, deal.id);

    assert!(matches!(repeated, SignDealResult::Ok(_)), "{repeated:?}");
    let ended = get_deal(&escrow, payer(), deal.id);
    assert_eq!(&ended.status, outcome);
    assert_eq!(ended.pending_transfer, None);
    let after = balances(&ledger);
    let reserve = deal.fees.dispute_reserve_per_party;
    let main = AMOUNT - deal.fees.escrow_fee + reserve - ledger.fee;
    let returned = reserve - ledger.fee;
    let paid = (after.0 - before.0, after.1 - before.1);
    let expected = if *outcome == DealStatus::Settled {
        (returned, main)
    } else {
        (main, returned)
    };
    assert_eq!(paid, expected, "each party is paid once");
}

/// What the payer and the recipient hold.
fn balances(ledger: &IcrcLedger) -> (u128, u128) {
    (
        ledger.balance_of_owner(payer()),
        ledger.balance_of_owner(recipient()),
    )
}

#[test]
fn a_settlement_whose_reply_was_lost_cannot_become_a_dispute() {
    the_outcome_stands(
        "sign_yes",
        "sign_no",
        TransferLeg::SettlementPayout,
        &DealStatus::Settled,
    );
}

#[test]
fn a_refund_whose_reply_was_lost_cannot_become_a_dispute() {
    the_outcome_stands(
        "sign_no",
        "sign_yes",
        TransferLeg::RefundPayout,
        &DealStatus::Aborted,
    );
}

#[test]
fn an_outcome_both_signed_stands_when_the_ledger_was_down() {
    for (endpoint, other, outcome) in [
        ("sign_yes", "sign_no", DealStatus::Settled),
        ("sign_no", "sign_yes", DealStatus::Aborted),
    ] {
        let (_pic, escrow, ledger, deal) = funded();
        sign(&escrow, recipient(), endpoint, deal.id);
        ledger.stop();
        let unpaid = sign(&escrow, payer(), endpoint, deal.id);
        assert!(matches!(unpaid, SignDealResult::Err(_)), "{unpaid:?}");
        ledger.start();
        let waiting = get_deal(&escrow, payer(), deal.id);
        assert_eq!(waiting.status, DealStatus::Funded);
        assert_eq!(waiting.pending_transfer, None);

        let changed = sign(&escrow, recipient(), other, deal.id);
        assert!(
            matches!(
                changed,
                SignDealResult::Err(EscrowError::InvalidState { .. })
            ),
            "{changed:?}"
        );

        refuses_a_dispute(&escrow, deal.id);

        let repeated = sign(&escrow, recipient(), endpoint, deal.id);
        assert!(matches!(repeated, SignDealResult::Ok(_)), "{repeated:?}");
        assert_eq!(get_deal(&escrow, payer(), deal.id).status, outcome);
    }
}

/// A cancel returned the payer's deposit, its reply was lost, and then the
/// recipient consents.
fn cancel_stands_against_a_consent(arbitration_fee_bps: u32, expected: &EscrowError) {
    let (pic, escrow, ledger) = setup();
    let mut config: Config = escrow.query(admin(), "config", ()).expect("config");
    config.dispute_config.arbitration_fee_bps = arbitration_fee_bps;
    let updated: UpdateConfigResult = escrow
        .update(admin(), "update_config", (config,))
        .expect("update_config call");
    assert!(matches!(updated, UpdateConfigResult::Ok), "{updated:?}");
    let deal = create_bound(&pic, &escrow, &ledger);
    let reserve = deal.fees.dispute_reserve_per_party;
    ledger.approve(recipient(), escrow.canister_id(), reserve + ledger.fee);
    let pending = leave_unanswered(
        &pic,
        &escrow,
        &ledger,
        deal.id,
        Duration::ZERO,
        (
            payer(),
            "cancel_deal",
            encode_one(CancelDealArgs { deal_id: deal.id }).expect("encode"),
        ),
    );
    assert_eq!(pending.leg, TransferLeg::PayerDepositReturn);
    land_as_escrow(&escrow, &ledger, &deal, &pending);

    let consented = consent(&escrow, deal.id);

    let ConsentDealResult::Err(refusal) = consented else {
        panic!("the consent went through: {consented:?}");
    };
    assert_eq!(&refusal, expected);
    assert_eq!(
        get_deal(&escrow, payer(), deal.id).status,
        DealStatus::Created
    );
    let cancelled = cancel(&escrow, payer(), deal.id);
    assert!(
        matches!(cancelled, CancelDealResult::Ok(_)),
        "{cancelled:?}"
    );
}

#[test]
fn a_cancel_that_paid_the_payer_back_cannot_become_a_funded_deal() {
    cancel_stands_against_a_consent(500, &EscrowError::DisputeReserveRequired);
}

/// Without a reserve the recipient has no deposit to make.
#[test]
fn a_cancel_stands_when_the_consent_moves_no_money() {
    let expected = EscrowError::InvalidState {
        expected: "the PayerDepositReturn transfer to finish".to_owned(),
        actual: "no deposit to make".to_owned(),
    };
    cancel_stands_against_a_consent(0, &expected);
}

/// The deposit of a consent lands without an answer, and a cancel that finds
/// it stops before it returns anything.
#[test]
fn a_consent_finishes_when_a_cancel_stopped_with_both_deposits_in() {
    let (pic, escrow, ledger) = setup();
    let deal = create_bound(&pic, &escrow, &ledger);
    let reserve = deal.fees.dispute_reserve_per_party;
    ledger.approve(recipient(), escrow.canister_id(), reserve + ledger.fee);
    let consent_call = encode_one(ConsentDealArgs { deal_id: deal.id }).expect("encode");
    let pending = leave_unanswered(
        &pic,
        &escrow,
        &ledger,
        deal.id,
        Duration::ZERO,
        (recipient(), "consent_deal", consent_call),
    );
    land_as_escrow(&escrow, &ledger, &deal, &pending);
    let args = CancelDealArgs { deal_id: deal.id };
    let cancelling = escrow.submit(payer(), "cancel_deal", args);
    tick_until(&pic, || {
        get_deal(&escrow, payer(), deal.id).recipient_consent == Consent::Accepted
    });
    ledger.stop();
    let failed: CancelDealResult = escrow.reply(cancelling);
    assert!(matches!(failed, CancelDealResult::Err(_)), "{failed:?}");
    ledger.start();
    let stopped = get_deal(&escrow, payer(), deal.id);
    assert_eq!(stopped.status, DealStatus::Created);
    assert_eq!(stopped.recipient_consent, Consent::Accepted);

    let before = balances(&ledger);
    let consented = consent(&escrow, deal.id);

    assert!(
        matches!(consented, ConsentDealResult::Ok(_)),
        "{consented:?}"
    );
    let funded = get_deal(&escrow, payer(), deal.id);
    assert_eq!(funded.status, DealStatus::Funded);
    assert_eq!(balances(&ledger), before, "nothing is pulled twice");
}

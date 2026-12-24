//! The ledger raises its fee between a transfer that got no answer and its
//! retry. The retry sends the recorded amount and pays the new fee, so less
//! is left for the second transfer than its own sum says.

use core::time::Duration;

use candid::encode_one;
use escrow::{
    api::deals::{
        params::{CancelDealArgs, FundDealArgs},
        results::{CancelDealResult, SignDealResult},
    },
    types::{deal::DealStatus, ledger_types::TransferLeg},
};

use crate::{
    ledger_dedup::{
        cancel, consent, create_bound, deal_account, leave_unanswered, lose_consent_reply, setup,
    },
    utils::{
        pic_canister::PicCanisterTrait,
        setup::{get_deal, payer, recipient},
        unanswered,
    },
};

/// Both parties sign through `endpoint` and the first transfer of the payout
/// never reaches the ledger, whose fee is then higher than the old one and
/// the escrow fee together.
fn the_deal_ends(endpoint: &str, outcome: &DealStatus) {
    let (pic, escrow, ledger) = setup();
    let deal = create_bound(&pic, &escrow, &ledger);
    let reserve = deal.fees.dispute_reserve_per_party;
    ledger.approve(recipient(), escrow.canister_id(), reserve + ledger.fee);
    consent(&escrow, deal.id);
    let args = FundDealArgs { deal_id: deal.id };
    let first: SignDealResult = escrow
        .update(recipient(), endpoint, (args.clone(),))
        .expect("sign call");
    assert!(matches!(first, SignDealResult::Ok(_)), "{first:?}");
    let call = (payer(), endpoint, encode_one(&args).expect("encode"));
    leave_unanswered(&pic, &escrow, &ledger, deal.id, Duration::ZERO, call);

    ledger.change_transfer_fee(ledger.fee + deal.fees.escrow_fee + 1);
    let retried: SignDealResult = escrow
        .update(payer(), endpoint, (args,))
        .expect("sign call");

    assert!(matches!(retried, SignDealResult::Ok(_)), "{retried:?}");
    assert_eq!(&get_deal(&escrow, payer(), deal.id).status, outcome);
    assert_eq!(ledger.balance_of(deal_account(&escrow, &deal)), 0);
}

#[test]
fn a_settlement_ends_after_the_fee_rose() {
    the_deal_ends("sign_yes", &DealStatus::Settled);
}

#[test]
fn an_abort_ends_after_the_fee_rose() {
    the_deal_ends("sign_no", &DealStatus::Aborted);
}

/// No escrow fee is left in a cancelled deal, so any rise is too much.
#[test]
fn a_cancel_ends_after_the_fee_rose() {
    let (pic, escrow, ledger) = setup();
    let deal = create_bound(&pic, &escrow, &ledger);
    lose_consent_reply(&pic, &escrow, &ledger, &deal);
    let args = encode_one(CancelDealArgs { deal_id: deal.id }).expect("encode");
    unanswered::leave_unanswered(
        &pic,
        &escrow,
        &ledger,
        || {
            get_deal(&escrow, payer(), deal.id)
                .pending_transfer
                .filter(|pending| pending.leg == TransferLeg::PayerDepositReturn)
        },
        Duration::ZERO,
        (payer(), "cancel_deal", args),
    );

    ledger.change_transfer_fee(ledger.fee + 1);
    let retried = cancel(&escrow, payer(), deal.id);

    assert!(matches!(retried, CancelDealResult::Ok(_)), "{retried:?}");
    let cancelled = get_deal(&escrow, payer(), deal.id);
    assert_eq!(cancelled.status, DealStatus::Cancelled);
    assert_eq!(ledger.balance_of(deal_account(&escrow, &deal)), 0);
}

//! A deal so small that its dispute reserve does not cover one ledger fee
//! can still be ended before the payer funds it.

use escrow::{
    api::deals::results::{CancelDealResult, CreateDealResult, DealView, RejectDealResult},
    types::deal::DealStatus,
};
use pocket_ic::PocketIc;

use crate::{
    ledger_dedup::{cancel, now_ns, reject, setup},
    utils::{
        icrc_ledger::IcrcLedger,
        pic_canister::{PicCanister, PicCanisterTrait},
        setup::{bound_deal_args, payer, recipient},
    },
};

const ONE_HOUR_NS: u64 = 3_600_000_000_000;

/// A deal of ten ledger fees, created by its recipient.
fn create_small(pic: &PocketIc, escrow: &PicCanister, ledger: &IcrcLedger) -> DealView {
    ledger.approve(recipient(), escrow.canister_id(), 10 * ledger.fee);
    let args = bound_deal_args(ledger, 10 * ledger.fee, now_ns(pic) + ONE_HOUR_NS);
    let created: CreateDealResult = escrow
        .update(recipient(), "create_deal", (args,))
        .expect("create_deal call");
    let CreateDealResult::Ok(deal) = created else {
        panic!("create_deal: {created:?}");
    };
    assert!(deal.fees.dispute_reserve_per_party > 0);
    assert!(deal.fees.dispute_reserve_per_party < ledger.fee);
    *deal
}

#[test]
fn a_reserve_below_the_ledger_fee_does_not_keep_a_deal_open() {
    let (pic, escrow, ledger) = setup();
    let to_cancel = create_small(&pic, &escrow, &ledger);
    let to_reject = create_small(&pic, &escrow, &ledger);
    let before = ledger.balance_of_owner(recipient());

    let cancelled = cancel(&escrow, recipient(), to_cancel.id);
    let rejected = reject(&escrow, payer(), to_reject.id);

    let CancelDealResult::Ok(cancelled) = cancelled else {
        panic!("cancel_deal: {cancelled:?}");
    };
    assert_eq!(cancelled.status, DealStatus::Cancelled);
    let RejectDealResult::Ok(rejected) = rejected else {
        panic!("reject_deal: {rejected:?}");
    };
    assert_eq!(rejected.status, DealStatus::Rejected);
    assert_eq!(
        ledger.balance_of_owner(recipient()),
        before,
        "the ledger fee would take more than the reserve"
    );
}

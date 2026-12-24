//! A deal so small that its dispute reserve does not cover one ledger fee
//! can still be ended before the payer funds it.

use escrow::{
    api::deals::{
        params::CreateDealArgs,
        results::{CancelDealResult, CreateDealResult, DealView, RejectDealResult},
    },
    types::{asset::Asset, deal::DealStatus},
};
use pocket_ic::PocketIc;

use crate::{
    ledger_dedup::{cancel, now_ns, payer, recipient, reject, setup},
    utils::{
        icrc_ledger::IcrcLedger,
        pic_canister::{PicCanister, PicCanisterTrait},
    },
};

const ONE_HOUR_NS: u64 = 3_600_000_000_000;

/// A deal of ten ledger fees, created by its recipient.
fn create_small(pic: &PocketIc, escrow: &PicCanister, ledger: &IcrcLedger) -> DealView {
    ledger.approve(recipient(), escrow.canister_id(), 10 * ledger.fee);
    let args = CreateDealArgs {
        amount: 10 * ledger.fee,
        asset: Asset::Icrc(ledger.principal()),
        expires_at_ns: now_ns(pic) + ONE_HOUR_NS,
        payer: Some(payer()),
        recipient: Some(recipient()),
        title: None,
        note: None,
        panel_size: None,
        expiry_policy: None,
    };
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

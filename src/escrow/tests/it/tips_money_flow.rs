//! Integration tests for the tip flow (`recipient = None`), driven
//! against a real ICRC-1 / ICRC-2 ledger installed in pocket-ic.
//!
//! A tip cannot be disputed, so it carries no dispute reserve and no
//! creation fee: the payer deposits `amount`, the claimer receives
//! `amount − escrow_fee − ledger_fee`, and an unclaimed tip refunds
//! the payer the same net amount after expiry.

use core::time::Duration;
use std::sync::Arc;

use candid::Principal;
use escrow::{
    api::deals::{
        params::{AcceptDealArgs, CreateDealArgs, ReclaimDealArgs},
        results::{AcceptDealResult, CreateDealResult, DealView, GetDealResult, ReclaimDealResult},
    },
    types::{asset::Asset, deal::DealStatus},
};
use pocket_ic::PocketIc;

use crate::utils::{
    icrc_ledger::{IcrcLedger, IcrcLedgerBuilder},
    pic_canister::{PicCanister, PicCanisterBuilder, PicCanisterTrait},
};

const AMOUNT: u128 = 1_000_000_000;

fn payer() -> Principal {
    Principal::from_slice(&[1])
}

fn claimer() -> Principal {
    Principal::from_slice(&[3])
}

fn setup() -> (Arc<PocketIc>, PicCanister, IcrcLedger) {
    let pic = Arc::new(PocketIc::new());
    let escrow = PicCanisterBuilder::new("escrow").deploy_to(&pic);
    let ledger = IcrcLedgerBuilder::new()
        .with_initial_balance(payer(), 1_000_000_000_000)
        .deploy_to(&pic);
    (pic, escrow, ledger)
}

fn create_tip(pic: &PocketIc, escrow: &PicCanister, ledger: &IcrcLedger) -> DealView {
    ledger.approve(payer(), escrow.canister_id(), AMOUNT + ledger.fee);
    let now_ns = pic.get_time().as_nanos_since_unix_epoch();
    let args = CreateDealArgs {
        amount: AMOUNT,
        asset: Asset::Icrc(ledger.principal()),
        expires_at_ns: now_ns + 3_600_000_000_000,
        payer: None,
        recipient: None,
        title: None,
        note: None,
        panel_size: None,
    };
    let result: CreateDealResult = escrow
        .update(payer(), "create_deal", (args,))
        .expect("create_deal call");
    match result {
        CreateDealResult::Ok(view) => *view,
        CreateDealResult::Err(e) => panic!("create_deal: {e:?}"),
    }
}

fn claim(escrow: &PicCanister, tip: &DealView) -> AcceptDealResult {
    escrow
        .update(
            claimer(),
            "accept_deal",
            (AcceptDealArgs {
                deal_id: tip.id,
                claim_code: tip.claim_code.clone(),
            },),
        )
        .expect("accept_deal call")
}

fn get_deal(escrow: &PicCanister, deal_id: u64) -> DealView {
    let result: GetDealResult = escrow
        .query(payer(), "get_deal", (deal_id,))
        .expect("get_deal call");
    match result {
        GetDealResult::Ok(view) => *view,
        GetDealResult::Err(e) => panic!("get_deal: {e:?}"),
    }
}

fn subaccount_balance(escrow: &PicCanister, ledger: &IcrcLedger, tip: &DealView) -> u128 {
    ledger.balance_of_subaccount(escrow.canister_id(), tip.escrow_subaccount.clone())
}

#[test]
fn create_tip_pulls_only_the_amount() {
    let (pic, escrow, ledger) = setup();
    let payer_before = ledger.balance_of_owner(payer());

    let tip = create_tip(&pic, &escrow, &ledger);

    assert_eq!(tip.status, DealStatus::Funded);
    assert_eq!(tip.fees.dispute_reserve_per_party, 0);
    assert_eq!(tip.fees.creation_fee, 0);
    assert_eq!(subaccount_balance(&escrow, &ledger, &tip), AMOUNT);
    // One fee for the approve, one for the transfer_from.
    assert_eq!(
        payer_before - ledger.balance_of_owner(payer()),
        AMOUNT + 2 * ledger.fee
    );
}

#[test]
fn claim_tip_settles_and_pays_amount_minus_fees() {
    let (pic, escrow, ledger) = setup();
    let tip = create_tip(&pic, &escrow, &ledger);

    let result = claim(&escrow, &tip);

    assert!(
        matches!(result, AcceptDealResult::Ok(_)),
        "accept_deal: {result:?}"
    );
    let settled = get_deal(&escrow, tip.id);
    assert_eq!(settled.status, DealStatus::Settled);
    assert_eq!(settled.recipient, Some(claimer()));
    assert_eq!(
        ledger.balance_of_owner(claimer()),
        AMOUNT - tip.fees.escrow_fee - ledger.fee
    );
    assert_eq!(
        subaccount_balance(&escrow, &ledger, &tip),
        tip.fees.escrow_fee
    );
}

#[test]
fn claim_tip_twice_moves_no_more_funds() {
    let (pic, escrow, ledger) = setup();
    let tip = create_tip(&pic, &escrow, &ledger);
    let first = claim(&escrow, &tip);
    assert!(matches!(first, AcceptDealResult::Ok(_)), "first: {first:?}");
    let claimer_after = ledger.balance_of_owner(claimer());

    let second = claim(&escrow, &tip);

    assert!(
        matches!(second, AcceptDealResult::Ok(_)),
        "second: {second:?}"
    );
    assert_eq!(get_deal(&escrow, tip.id).status, DealStatus::Settled);
    assert_eq!(ledger.balance_of_owner(claimer()), claimer_after);
}

#[test]
fn unclaimed_tip_refunds_payer_after_expiry() {
    let (pic, escrow, ledger) = setup();
    let tip = create_tip(&pic, &escrow, &ledger);
    let payer_before = ledger.balance_of_owner(payer());

    pic.advance_time(Duration::from_hours(2));
    pic.tick();
    let result: ReclaimDealResult = escrow
        .update(
            payer(),
            "reclaim_deal",
            (ReclaimDealArgs { deal_id: tip.id },),
        )
        .expect("reclaim_deal call");

    assert!(
        matches!(result, ReclaimDealResult::Ok(_)),
        "reclaim_deal: {result:?}"
    );
    assert_eq!(get_deal(&escrow, tip.id).status, DealStatus::Refunded);
    assert_eq!(
        ledger.balance_of_owner(payer()) - payer_before,
        AMOUNT - tip.fees.escrow_fee - ledger.fee
    );
}

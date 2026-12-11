//! Integration tests for the ledger deduplication of the escrow's
//! transfers, driven against a real ICRC-1 / ICRC-2 ledger installed
//! in pocket-ic.
//!
//! Every transfer the escrow sends carries a memo naming the deal and
//! the leg, and the `created_at_time` recorded on the deal. A retry
//! inside the ledger's window is then the same transaction, and the
//! ledger answers `Duplicate` instead of paying twice. The tests stand
//! in for an attempt whose reply was lost by sending that exact
//! transaction to the ledger as the escrow canister itself, then let
//! the escrow make its own attempt.

use core::time::Duration;
use std::sync::Arc;

use candid::Principal;
use escrow::{
    api::deals::{
        params::{AcceptDealArgs, ConsentDealArgs, CreateDealArgs, FundDealArgs, ReclaimDealArgs},
        results::{
            AcceptDealResult, ConsentDealResult, CreateDealResult, DealView, GetDealResult,
            ReclaimDealResult, SignDealResult,
        },
    },
    ledger::{TransferKey, TransferLeg, CREATED_AT_TIME_REUSE_NS},
    types::{asset::Asset, deal::DealStatus},
};
use pocket_ic::PocketIc;

use crate::utils::{
    icrc_ledger::{Account, IcrcLedger, IcrcLedgerBuilder},
    pic_canister::{PicCanister, PicCanisterBuilder, PicCanisterTrait},
};

const AMOUNT: u128 = 1_000_000_000;

/// Default creation fee on the test ledger: two of its `10_000`
/// transfer fees.
const CREATION_FEE: u128 = 20_000;

fn payer() -> Principal {
    Principal::from_slice(&[1])
}

fn recipient() -> Principal {
    Principal::from_slice(&[2])
}

fn admin() -> Principal {
    Principal::from_slice(&[200])
}

fn setup() -> (Arc<PocketIc>, PicCanister, IcrcLedger) {
    let pic = Arc::new(PocketIc::new());
    let escrow = PicCanisterBuilder::new("escrow")
        .with_controllers(vec![admin()])
        .deploy_to(&pic);
    let ledger = IcrcLedgerBuilder::new()
        .with_initial_balance(payer(), 1_000_000_000_000)
        .with_initial_balance(recipient(), 1_000_000_000_000)
        .deploy_to(&pic);
    ledger.allow_in(&escrow, admin());
    (pic, escrow, ledger)
}

fn in_one_hour(pic: &PocketIc) -> u64 {
    let now_ns = pic.get_time().as_nanos_since_unix_epoch();
    let bump = u64::try_from(Duration::from_hours(1).as_nanos()).expect("1h fits in u64 ns");
    now_ns + bump
}

fn create(
    pic: &PocketIc,
    escrow: &PicCanister,
    ledger: &IcrcLedger,
    recipient: Option<Principal>,
) -> DealView {
    let args = CreateDealArgs {
        amount: AMOUNT,
        asset: Asset::Icrc(ledger.principal()),
        expires_at_ns: in_one_hour(pic),
        payer: recipient.map(|_| payer()),
        recipient,
        title: None,
        note: None,
        panel_size: None,
        expiry_policy: None,
    };
    let result: CreateDealResult = escrow
        .update(payer(), "create_deal", (args,))
        .expect("create_deal call");
    match result {
        CreateDealResult::Ok(view) => *view,
        CreateDealResult::Err(e) => panic!("create_deal: {e:?}"),
    }
}

fn create_tip(pic: &PocketIc, escrow: &PicCanister, ledger: &IcrcLedger) -> DealView {
    ledger.approve(payer(), escrow.canister_id(), AMOUNT + ledger.fee);
    create(pic, escrow, ledger, None)
}

/// A bound deal created by the payer, still waiting for the
/// recipient's consent.
fn create_bound(pic: &PocketIc, escrow: &PicCanister, ledger: &IcrcLedger) -> DealView {
    ledger.approve(
        payer(),
        escrow.canister_id(),
        AMOUNT + AMOUNT / 40 + CREATION_FEE + 2 * ledger.fee + 1,
    );
    create(pic, escrow, ledger, Some(recipient()))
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

fn consent(escrow: &PicCanister, deal_id: u64) {
    let result: ConsentDealResult = escrow
        .update(recipient(), "consent_deal", (ConsentDealArgs { deal_id },))
        .expect("consent_deal call");
    if let ConsentDealResult::Err(e) = result {
        panic!("consent_deal: {e:?}");
    }
}

fn sign_yes(escrow: &PicCanister, caller: Principal, deal_id: u64) -> DealView {
    let result: SignDealResult = escrow
        .update(caller, "sign_yes", (FundDealArgs { deal_id },))
        .expect("sign_yes call");
    match result {
        SignDealResult::Ok(view) => *view,
        SignDealResult::Err(e) => panic!("sign_yes: {e:?}"),
    }
}

fn deal_account(escrow: &PicCanister, deal: &DealView) -> Account {
    Account {
        owner: escrow.canister_id(),
        subaccount: Some(deal.escrow_subaccount.clone()),
    }
}

/// The `created_at_time` the deal recorded, read from the last
/// transfer `create_deal` sent: the creator's deposit for a tip, the
/// creation fee for a bound deal.
fn recorded_time(ledger: &IcrcLedger, deal: &DealView, last_leg: TransferLeg) -> u64 {
    let deposit = ledger.last_transfer();
    assert_eq!(
        deposit.memo,
        Some(TransferKey::for_deal(deal.id, last_leg, 0).memo)
    );
    deposit
        .created_at_time
        .expect("the escrow's transfers carry a created_at_time")
}

#[test]
fn every_leg_carries_the_deal_memo_and_the_recorded_time() {
    let (pic, escrow, ledger) = setup();
    let tip = create_tip(&pic, &escrow, &ledger);
    let created_at = recorded_time(&ledger, &tip, TransferLeg::CreatorDeposit);

    let result: AcceptDealResult = escrow
        .update(
            recipient(),
            "accept_deal",
            (AcceptDealArgs {
                deal_id: tip.id,
                claim_code: tip.claim_code.clone(),
            },),
        )
        .expect("accept_deal call");
    assert!(matches!(result, AcceptDealResult::Ok(_)), "{result:?}");

    let payout = ledger.last_transfer();
    assert_eq!(payout.to.owner, recipient());
    assert_eq!(
        payout.memo,
        Some(TransferKey::for_deal(tip.id, TransferLeg::SettlementPayout, 0).memo)
    );
    assert_eq!(payout.created_at_time, Some(created_at));
}

#[test]
fn a_tip_payout_that_landed_unrecorded_is_not_paid_again() {
    let (pic, escrow, ledger) = setup();
    let tip = create_tip(&pic, &escrow, &ledger);
    let created_at = recorded_time(&ledger, &tip, TransferLeg::CreatorDeposit);
    let payout = AMOUNT - tip.fees.escrow_fee - ledger.fee;

    // The escrow's first attempt: it reached the ledger, but its reply
    // never came back, so nothing is recorded on the deal.
    ledger
        .transfer_as(
            escrow.canister_id(),
            Some(tip.escrow_subaccount.clone()),
            Account::for_owner(recipient()),
            payout,
            TransferKey::for_deal(tip.id, TransferLeg::SettlementPayout, created_at).memo,
            created_at,
        )
        .expect("first attempt lands");
    assert_eq!(get_deal(&escrow, tip.id).status, DealStatus::Funded);

    let result: AcceptDealResult = escrow
        .update(
            recipient(),
            "accept_deal",
            (AcceptDealArgs {
                deal_id: tip.id,
                claim_code: tip.claim_code.clone(),
            },),
        )
        .expect("accept_deal call");

    // The ledger answered `Duplicate`: the deal settles and the
    // recipient is paid once.
    assert!(matches!(result, AcceptDealResult::Ok(_)), "{result:?}");
    assert_eq!(get_deal(&escrow, tip.id).status, DealStatus::Settled);
    assert_eq!(
        ledger.balance_of_owner(recipient()),
        1_000_000_000_000 + payout
    );
    assert_eq!(
        ledger.balance_of(deal_account(&escrow, &tip)),
        tip.fees.escrow_fee
    );
}

#[test]
fn a_settlement_whose_first_leg_landed_unrecorded_pays_each_party_once() {
    let (pic, escrow, ledger) = setup();
    let deal = create_bound(&pic, &escrow, &ledger);
    let created_at = recorded_time(&ledger, &deal, TransferLeg::CreationFee);
    let reserve = deal.fees.dispute_reserve_per_party;
    ledger.approve(recipient(), escrow.canister_id(), reserve + ledger.fee);
    consent(&escrow, deal.id);
    let recipient_before = ledger.balance_of_owner(recipient());
    let payer_before = ledger.balance_of_owner(payer());
    let recipient_payout = AMOUNT - deal.fees.escrow_fee + reserve - ledger.fee;

    ledger
        .transfer_as(
            escrow.canister_id(),
            Some(deal.escrow_subaccount.clone()),
            Account::for_owner(recipient()),
            recipient_payout,
            TransferKey::for_deal(deal.id, TransferLeg::SettlementPayout, created_at).memo,
            created_at,
        )
        .expect("first attempt lands");

    sign_yes(&escrow, payer(), deal.id);
    let settled = sign_yes(&escrow, recipient(), deal.id);

    assert_eq!(settled.status, DealStatus::Settled);
    assert_eq!(
        ledger.balance_of_owner(recipient()) - recipient_before,
        recipient_payout
    );
    assert_eq!(
        ledger.balance_of_owner(payer()) - payer_before,
        reserve - ledger.fee
    );
    assert_eq!(
        ledger.balance_of(deal_account(&escrow, &deal)),
        deal.fees.escrow_fee
    );
}

#[test]
fn a_consent_deposit_that_landed_unrecorded_is_not_pulled_again() {
    let (pic, escrow, ledger) = setup();
    let deal = create_bound(&pic, &escrow, &ledger);
    let created_at = recorded_time(&ledger, &deal, TransferLeg::CreationFee);
    let reserve = deal.fees.dispute_reserve_per_party;
    // Enough allowance for one pull only.
    ledger.approve(recipient(), escrow.canister_id(), reserve + ledger.fee);
    let recipient_before = ledger.balance_of_owner(recipient());

    ledger
        .transfer_from_as(
            escrow.canister_id(),
            Account::for_owner(recipient()),
            deal_account(&escrow, &deal),
            reserve,
            TransferKey::for_deal(deal.id, TransferLeg::CounterpartyDeposit, created_at).memo,
            created_at,
        )
        .expect("first attempt lands");

    consent(&escrow, deal.id);

    let funded = get_deal(&escrow, deal.id);
    assert_eq!(funded.status, DealStatus::Funded);
    assert_eq!(
        recipient_before - ledger.balance_of_owner(recipient()),
        reserve + ledger.fee
    );
}

#[test]
fn a_transfer_a_day_after_the_recorded_time_takes_a_fresh_one() {
    let (pic, escrow, ledger) = setup();
    let tip = create_tip(&pic, &escrow, &ledger);
    let created_at = recorded_time(&ledger, &tip, TransferLeg::CreatorDeposit);

    // Past the tip's expiry and past the ledger's 24 hour window: the
    // recorded time would be refused as `TooOld`.
    pic.advance_time(Duration::from_hours(25));
    pic.tick();
    let result: ReclaimDealResult = escrow
        .update(
            payer(),
            "reclaim_deal",
            (ReclaimDealArgs { deal_id: tip.id },),
        )
        .expect("reclaim_deal call");

    assert!(matches!(result, ReclaimDealResult::Ok(_)), "{result:?}");
    assert_eq!(get_deal(&escrow, tip.id).status, DealStatus::Refunded);
    let refund = ledger.last_transfer();
    assert_eq!(
        refund.memo,
        Some(TransferKey::for_deal(tip.id, TransferLeg::RefundPayout, 0).memo)
    );
    let fresh = refund.created_at_time.expect("created_at_time");
    assert!(fresh >= created_at + CREATED_AT_TIME_REUSE_NS, "{fresh}");
}

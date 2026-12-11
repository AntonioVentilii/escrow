//! Integration tests for the controller-only treasury endpoints,
//! the create-time `creation_fee → treasury` deposit and the
//! collection of the `escrow_fee` concluded deals leave behind.

use core::time::Duration;
use std::sync::Arc;

use candid::Principal;
use escrow::{
    api::{
        admin::{
            params::{
                AdminCollectEscrowFeesArgs, AdminTreasuryBalanceArgs, AdminTreasuryWithdrawArgs,
            },
            results::{
                AdminCollectEscrowFeesResult, AdminTreasuryBalanceResult,
                AdminTreasuryWithdrawResult, CollectedEscrowFee, EscrowFeeCollection, FeesView,
            },
        },
        deals::{
            params::{AcceptDealArgs, CreateDealArgs},
            results::{AcceptDealResult, CreateDealResult, DealView},
        },
    },
    types::{asset::Asset, deal::DealStatus, ledger_types::Account},
};
use pocket_ic::PocketIc;

use crate::utils::{
    icrc_ledger::{IcrcLedger, IcrcLedgerBuilder},
    pic_canister::{PicCanister, PicCanisterBuilder, PicCanisterTrait},
};

const CREATION_FEE: u128 = 20_000;

fn admin() -> Principal {
    Principal::from_slice(&[200])
}

fn payer() -> Principal {
    Principal::from_slice(&[1])
}

fn recipient() -> Principal {
    Principal::from_slice(&[2])
}

fn claimer() -> Principal {
    Principal::from_slice(&[3])
}

fn drain_target() -> Principal {
    Principal::from_slice(&[210])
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

/// Returns the canonical treasury subaccount (mirrors
/// `escrow::subaccounts::treasury_subaccount`). Hard-coded here
/// rather than re-imported because the helper is `pub` in the lib
/// — keeping a copy here documents the expected layout at the
/// test boundary.
fn treasury_subaccount() -> Vec<u8> {
    let mut subaccount = vec![0_u8; 32];
    let domain = b"escrow-treasury";
    subaccount[..domain.len()].copy_from_slice(domain);
    subaccount
}

fn far_future(pic: &PocketIc) -> u64 {
    let now_ns = pic.get_time().as_nanos_since_unix_epoch();
    let bump = u64::try_from(Duration::from_hours(1).as_nanos()).expect("1h fits in u64 ns");
    now_ns + bump
}

fn create_3a_bound(
    escrow: &PicCanister,
    ledger: &IcrcLedger,
    amount: u128,
    expires_at_ns: u64,
) -> DealView {
    let lf = ledger.fee;
    // Worst-case: amount + DC/2 (= amount/40 under default DisputeConfig)
    // + creation_fee + 2*LF.
    ledger.approve(
        payer(),
        escrow.canister_id(),
        amount + amount / 40 + CREATION_FEE + 2 * lf + 1,
    );
    let args = CreateDealArgs {
        amount,
        asset: Asset::Icrc(ledger.principal()),
        expires_at_ns,
        payer: Some(payer()),
        recipient: Some(recipient()),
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

fn admin_treasury_balance(escrow: &PicCanister, caller: Principal, ledger: Principal) -> u128 {
    let result: AdminTreasuryBalanceResult = escrow
        .update(
            caller,
            "admin_treasury_balance",
            (AdminTreasuryBalanceArgs {
                asset: Asset::Icrc(ledger),
            },),
        )
        .expect("admin_treasury_balance call");
    match result {
        AdminTreasuryBalanceResult::Ok(b) => *b,
        AdminTreasuryBalanceResult::Err(e) => panic!("admin_treasury_balance: {e:?}"),
    }
}

#[test]
fn creation_fee_lands_in_treasury_on_3a_create() {
    let (pic, escrow, ledger) = setup();
    let amount: u128 = 1_000_000_000;

    let treasury_pre = ledger.balance_of_subaccount(escrow.canister_id(), treasury_subaccount());
    assert_eq!(treasury_pre, 0, "treasury empty on a fresh canister");

    let _ = create_3a_bound(&escrow, &ledger, amount, far_future(&pic));

    let treasury_post = ledger.balance_of_subaccount(escrow.canister_id(), treasury_subaccount());
    assert_eq!(
        treasury_post, CREATION_FEE,
        "treasury subaccount holds exactly the creation_fee after one bound deal create",
    );
}

#[test]
fn creation_fee_follows_the_ledger_fee_on_a_bound_create() {
    // A ledger whose transfer fee is 100 times ICP's: nothing about it
    // is configured, yet the creation fee and the escrow fee come out
    // in its units and the creation fee lands in the treasury.
    let ledger_fee: u128 = 1_000_000;
    let amount: u128 = 1_000_000_000_000;
    let pic = Arc::new(PocketIc::new());
    let escrow = PicCanisterBuilder::new("escrow")
        .with_controllers(vec![admin()])
        .deploy_to(&pic);
    let ledger = IcrcLedgerBuilder::new()
        .with_transfer_fee(ledger_fee)
        .with_initial_balance(payer(), 10 * amount)
        .deploy_to(&pic);
    ledger.allow_in(&escrow, admin());
    let fees: FeesView = escrow
        .query(payer(), "get_fees", ())
        .expect("get_fees call");
    let creation_fee = ledger_fee * u128::from(fees.creation_fee_multiplier);
    let escrow_fee = ledger_fee * u128::from(fees.escrow_fee_multiplier);
    ledger.approve(
        payer(),
        escrow.canister_id(),
        amount + amount / 40 + creation_fee + 2 * ledger_fee + 1,
    );
    let args = CreateDealArgs {
        amount,
        asset: Asset::Icrc(ledger.principal()),
        expires_at_ns: far_future(&pic),
        payer: Some(payer()),
        recipient: Some(recipient()),
        title: None,
        note: None,
        panel_size: None,
        expiry_policy: None,
    };

    let result: CreateDealResult = escrow
        .update(payer(), "create_deal", (args,))
        .expect("create_deal call");

    let CreateDealResult::Ok(deal) = result else {
        panic!("create_deal: {result:?}");
    };
    assert_eq!(deal.fees.creation_fee, creation_fee);
    assert_eq!(deal.fees.escrow_fee, escrow_fee);
    assert_eq!(
        ledger.balance_of_subaccount(escrow.canister_id(), treasury_subaccount()),
        creation_fee
    );
}

#[test]
fn admin_treasury_balance_returns_live_balance() {
    let (pic, escrow, ledger) = setup();
    let amount: u128 = 1_000_000_000;

    // Two bound deals → treasury accumulates `2 * CREATION_FEE`.
    let _ = create_3a_bound(&escrow, &ledger, amount, far_future(&pic));
    let _ = create_3a_bound(&escrow, &ledger, amount, far_future(&pic));

    let balance = admin_treasury_balance(&escrow, admin(), ledger.principal());
    assert_eq!(
        balance,
        2 * CREATION_FEE,
        "admin_treasury_balance reflects the cumulative creation_fees",
    );
}

#[test]
fn admin_treasury_balance_rejects_non_controller() {
    let (_pic, escrow, ledger) = setup();
    // Non-controller principal: the payer test principal, definitely
    // not in the controllers list (we only added `admin()` above).
    let result: Result<AdminTreasuryBalanceResult, String> = escrow.update(
        payer(),
        "admin_treasury_balance",
        (AdminTreasuryBalanceArgs {
            asset: Asset::Icrc(ledger.principal()),
        },),
    );
    let err = result.expect_err("non-controller call must be rejected by guard");
    assert!(
        err.contains("not a controller"),
        "expected guard rejection, got: {err}",
    );
}

#[test]
fn admin_treasury_withdraw_drains_to_destination() {
    let (pic, escrow, ledger) = setup();
    let amount: u128 = 1_000_000_000;
    let lf = ledger.fee;

    // Seed the treasury with one bound deal's creation_fee.
    let _ = create_3a_bound(&escrow, &ledger, amount, far_future(&pic));
    assert_eq!(
        admin_treasury_balance(&escrow, admin(), ledger.principal()),
        CREATION_FEE,
    );

    let drain_pre = ledger.balance_of_owner(drain_target());

    // Drain (CREATION_FEE - lf) so the ledger fee fits.
    let drain_amount = CREATION_FEE - lf;
    let result = withdraw(&escrow, &ledger, drain_amount, None);
    match result {
        AdminTreasuryWithdrawResult::Ok(_block) => {}
        AdminTreasuryWithdrawResult::Err(e) => panic!("admin_treasury_withdraw: {e:?}"),
    }

    // Destination wallet credited the drained amount.
    assert_eq!(
        ledger.balance_of_owner(drain_target()) - drain_pre,
        drain_amount,
        "drain target received the requested amount",
    );
    // Treasury subaccount balance: started at CREATION_FEE, sent
    // (drain_amount + lf) = CREATION_FEE → ends at 0.
    assert_eq!(
        admin_treasury_balance(&escrow, admin(), ledger.principal()),
        0,
        "treasury fully drained",
    );
}

fn withdraw(
    escrow: &PicCanister,
    ledger: &IcrcLedger,
    amount: u128,
    created_at_time_ns: Option<u64>,
) -> AdminTreasuryWithdrawResult {
    escrow
        .update(
            admin(),
            "admin_treasury_withdraw",
            (AdminTreasuryWithdrawArgs {
                asset: Asset::Icrc(ledger.principal()),
                to: Account {
                    owner: drain_target(),
                    subaccount: None,
                },
                amount,
                created_at_time_ns,
            },),
        )
        .expect("admin_treasury_withdraw call")
}

fn withdrawn_block(result: AdminTreasuryWithdrawResult) -> u128 {
    match result {
        AdminTreasuryWithdrawResult::Ok(block) => *block,
        AdminTreasuryWithdrawResult::Err(e) => panic!("admin_treasury_withdraw: {e:?}"),
    }
}

#[test]
fn admin_treasury_withdraw_retried_with_the_same_time_pays_once() {
    let (pic, escrow, ledger) = setup();
    let lf = ledger.fee;
    let _ = create_3a_bound(&escrow, &ledger, 1_000_000_000, far_future(&pic));
    let _ = create_3a_bound(&escrow, &ledger, 1_000_000_000, far_future(&pic));
    assert_eq!(
        admin_treasury_balance(&escrow, admin(), ledger.principal()),
        2 * CREATION_FEE,
    );
    let drain_amount = CREATION_FEE - lf;
    let created_at = pic.get_time().as_nanos_since_unix_epoch();

    let first = withdrawn_block(withdraw(&escrow, &ledger, drain_amount, Some(created_at)));
    // The controller does not know whether the first call went
    // through and sends it again: the ledger recognises it.
    let retry = withdrawn_block(withdraw(&escrow, &ledger, drain_amount, Some(created_at)));

    assert_eq!(retry, first);
    assert_eq!(ledger.balance_of_owner(drain_target()), drain_amount);
    assert_eq!(
        admin_treasury_balance(&escrow, admin(), ledger.principal()),
        CREATION_FEE,
    );

    // A withdrawal with a time of its own is a new one.
    let second = withdrawn_block(withdraw(&escrow, &ledger, drain_amount, None));
    assert_ne!(second, first);
    assert_eq!(ledger.balance_of_owner(drain_target()), 2 * drain_amount);
    assert_eq!(
        admin_treasury_balance(&escrow, admin(), ledger.principal()),
        0
    );
}

#[test]
fn admin_treasury_withdraw_rejects_non_controller() {
    let (_pic, escrow, ledger) = setup();
    let result: Result<AdminTreasuryWithdrawResult, String> = escrow.update(
        payer(),
        "admin_treasury_withdraw",
        (AdminTreasuryWithdrawArgs {
            asset: Asset::Icrc(ledger.principal()),
            to: Account {
                owner: drain_target(),
                subaccount: None,
            },
            amount: 1,
            created_at_time_ns: None,
        },),
    );
    let err = result.expect_err("non-controller call must be rejected by guard");
    assert!(
        err.contains("not a controller"),
        "expected guard rejection, got: {err}",
    );
}

// --- admin_collect_escrow_fees ---

const TIP_AMOUNT: u128 = 1_000_000_000;

/// Creates a tip on `ledger` and returns it still `Funded`. A tip pays
/// no creation fee, so the treasury only sees what the collection moves.
fn create_tip(pic: &PocketIc, escrow: &PicCanister, ledger: &IcrcLedger) -> DealView {
    ledger.approve(payer(), escrow.canister_id(), TIP_AMOUNT + ledger.fee);
    let args = CreateDealArgs {
        amount: TIP_AMOUNT,
        asset: Asset::Icrc(ledger.principal()),
        expires_at_ns: far_future(pic),
        payer: None,
        recipient: None,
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

/// Creates a tip and has it claimed, which leaves its `escrow_fee` in
/// the deal subaccount.
fn settled_tip(pic: &PocketIc, escrow: &PicCanister, ledger: &IcrcLedger) -> DealView {
    let tip = create_tip(pic, escrow, ledger);
    let result: AcceptDealResult = escrow
        .update(
            claimer(),
            "accept_deal",
            (AcceptDealArgs {
                deal_id: tip.id,
                claim_code: tip.claim_code.clone(),
            },),
        )
        .expect("accept_deal call");
    match result {
        AcceptDealResult::Ok(view) => {
            assert_eq!(view.status, DealStatus::Settled);
            assert_eq!(deal_balance(escrow, ledger, &view), view.fees.escrow_fee);
            *view
        }
        AcceptDealResult::Err(e) => panic!("accept_deal: {e:?}"),
    }
}

fn deal_balance(escrow: &PicCanister, ledger: &IcrcLedger, deal: &DealView) -> u128 {
    ledger.balance_of_subaccount(escrow.canister_id(), deal.escrow_subaccount.clone())
}

fn treasury_balance(escrow: &PicCanister, ledger: &IcrcLedger) -> u128 {
    ledger.balance_of_subaccount(escrow.canister_id(), treasury_subaccount())
}

fn try_collect(
    escrow: &PicCanister,
    caller: Principal,
    limit: u32,
) -> Result<AdminCollectEscrowFeesResult, String> {
    escrow.update(
        caller,
        "admin_collect_escrow_fees",
        (AdminCollectEscrowFeesArgs { limit },),
    )
}

fn collect(escrow: &PicCanister, limit: u32) -> EscrowFeeCollection {
    match try_collect(escrow, admin(), limit).expect("admin_collect_escrow_fees call") {
        AdminCollectEscrowFeesResult::Ok(collection) => *collection,
        AdminCollectEscrowFeesResult::Err(e) => panic!("admin_collect_escrow_fees: {e:?}"),
    }
}

#[test]
fn admin_collect_escrow_fees_moves_a_settled_deal_fee_to_the_treasury() {
    let (pic, escrow, ledger) = setup();
    let tip = settled_tip(&pic, &escrow, &ledger);

    let collection = collect(&escrow, 50);

    let collected = tip.fees.escrow_fee - ledger.fee;
    assert_eq!(collection.checked, 1);
    assert!(collection.failed.is_empty(), "{:?}", collection.failed);
    assert_eq!(collection.collected.len(), 1);
    let CollectedEscrowFee {
        deal_id,
        ref asset,
        amount,
        ..
    } = collection.collected[0];
    assert_eq!(deal_id, tip.id);
    assert_eq!(*asset, Asset::Icrc(ledger.principal()));
    assert_eq!(amount, collected);
    assert_eq!(treasury_balance(&escrow, &ledger), collected);
    assert_eq!(
        admin_treasury_balance(&escrow, admin(), ledger.principal()),
        collected
    );
    assert_eq!(deal_balance(&escrow, &ledger, &tip), 0);
}

#[test]
fn admin_collect_escrow_fees_twice_moves_nothing_more() {
    let (pic, escrow, ledger) = setup();
    let tip = settled_tip(&pic, &escrow, &ledger);
    let _ = collect(&escrow, 50);
    let treasury_after_first = treasury_balance(&escrow, &ledger);

    let second = collect(&escrow, 50);

    assert_eq!(second.checked, 1, "the settled deal is checked again");
    assert!(second.collected.is_empty(), "{:?}", second.collected);
    assert!(second.failed.is_empty(), "{:?}", second.failed);
    assert_eq!(treasury_balance(&escrow, &ledger), treasury_after_first);
    assert_eq!(deal_balance(&escrow, &ledger, &tip), 0);
}

#[test]
fn admin_collect_escrow_fees_skips_deals_that_are_not_concluded() {
    let (pic, escrow, ledger) = setup();
    let funded_tip = create_tip(&pic, &escrow, &ledger);
    let created = create_3a_bound(&escrow, &ledger, TIP_AMOUNT, far_future(&pic));
    let funded_before = deal_balance(&escrow, &ledger, &funded_tip);
    let created_before = deal_balance(&escrow, &ledger, &created);
    let treasury_before = treasury_balance(&escrow, &ledger);

    let collection = collect(&escrow, 50);

    assert_eq!(collection.checked, 0);
    assert!(collection.collected.is_empty());
    assert_eq!(deal_balance(&escrow, &ledger, &funded_tip), funded_before);
    assert_eq!(deal_balance(&escrow, &ledger, &created), created_before);
    assert_eq!(treasury_balance(&escrow, &ledger), treasury_before);
}

#[test]
fn admin_collect_escrow_fees_pays_each_ledger_treasury() {
    let (pic, escrow, ledger) = setup();
    let other = IcrcLedgerBuilder::new()
        .with_transfer_fee(1_000)
        .with_initial_balance(payer(), 1_000_000_000_000)
        .deploy_to(&pic);
    other.allow_in(&escrow, admin());
    let tip = settled_tip(&pic, &escrow, &ledger);
    let other_tip = settled_tip(&pic, &escrow, &other);

    let collection = collect(&escrow, 50);

    assert_eq!(collection.collected.len(), 2);
    assert_eq!(
        treasury_balance(&escrow, &ledger),
        tip.fees.escrow_fee - ledger.fee
    );
    assert_eq!(
        treasury_balance(&escrow, &other),
        other_tip.fees.escrow_fee - other.fee
    );
    assert_eq!(deal_balance(&escrow, &ledger, &tip), 0);
    assert_eq!(deal_balance(&escrow, &other, &other_tip), 0);
}

#[test]
fn admin_collect_escrow_fees_takes_deals_in_bounded_batches() {
    let (pic, escrow, ledger) = setup();
    let tips: Vec<DealView> = (0..3)
        .map(|_| settled_tip(&pic, &escrow, &ledger))
        .collect();

    let first = collect(&escrow, 2);
    let second = collect(&escrow, 2);

    let ids = |c: &EscrowFeeCollection| c.collected.iter().map(|f| f.deal_id).collect::<Vec<_>>();
    assert_eq!(first.checked, 2);
    assert_eq!(ids(&first), vec![tips[0].id, tips[1].id]);
    // The second call starts after the first batch, collects the third
    // deal and wraps around to the first, which is already empty.
    assert_eq!(second.checked, 2);
    assert_eq!(ids(&second), vec![tips[2].id]);
    for tip in &tips {
        assert_eq!(deal_balance(&escrow, &ledger, tip), 0);
    }
    assert_eq!(
        treasury_balance(&escrow, &ledger),
        3 * (tips[0].fees.escrow_fee - ledger.fee)
    );
}

#[test]
fn admin_collect_escrow_fees_rejects_non_controller() {
    let (_pic, escrow, _ledger) = setup();
    let err = try_collect(&escrow, payer(), 50)
        .expect_err("non-controller call must be rejected by guard");
    assert!(
        err.contains("not a controller"),
        "expected guard rejection, got: {err}",
    );
}

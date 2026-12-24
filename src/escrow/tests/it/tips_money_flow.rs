//! Integration tests for the tip flow (`recipient = None`), driven
//! against a real ICRC-1 / ICRC-2 ledger installed in pocket-ic.
//!
//! A tip cannot be disputed, so it carries no dispute reserve and no
//! creation fee: the payer deposits `amount`, the claimer receives
//! `amount − escrow_fee − ledger_fee`, and an unclaimed tip refunds
//! the payer the same net amount after expiry.

use core::time::Duration;
use std::sync::Arc;

use candid::{decode_one, encode_one, Principal};
use escrow::{
    api::{
        admin::results::FeesView,
        deals::{
            errors::EscrowError,
            params::{AcceptDealArgs, ReclaimDealArgs},
            results::{
                AcceptDealResult, CreateDealResult, DealView, GetDealResult,
                ProcessExpiredDealsResult, ReclaimDealResult,
            },
        },
    },
    types::deal::{DealStatus, TokenSnapshot},
};
use pocket_ic::PocketIc;

use crate::{
    ledger_dedup,
    utils::{
        icrc_ledger::{IcrcLedger, IcrcLedgerBuilder},
        pic_canister::{PicCanister, PicCanisterBuilder, PicCanisterTrait},
        setup::{admin, claimer, escrow_and_ledger, get_deal, payer, tip_args},
    },
};

const AMOUNT: u128 = 1_000_000_000;

fn other_claimer() -> Principal {
    Principal::from_slice(&[5])
}

fn try_create_tip(
    pic: &PocketIc,
    escrow: &PicCanister,
    amount: u128,
    ledger: &IcrcLedger,
) -> CreateDealResult {
    let now_ns = pic.get_time().as_nanos_since_unix_epoch();
    let args = tip_args(ledger, amount, now_ns + 60_000_000_000);
    escrow
        .update(payer(), "create_deal", (args,))
        .expect("create_deal call")
}

fn create_tip_of(
    pic: &PocketIc,
    escrow: &PicCanister,
    ledger: &IcrcLedger,
    amount: u128,
) -> DealView {
    ledger.approve(payer(), escrow.canister_id(), amount + ledger.fee);
    match try_create_tip(pic, escrow, amount, ledger) {
        CreateDealResult::Ok(view) => *view,
        CreateDealResult::Err(e) => panic!("create_deal: {e:?}"),
    }
}

fn create_tip(pic: &PocketIc, escrow: &PicCanister, ledger: &IcrcLedger) -> DealView {
    create_tip_of(pic, escrow, ledger, AMOUNT)
}

fn claim(escrow: &PicCanister, tip: &DealView) -> AcceptDealResult {
    claim_as(escrow, tip, claimer())
}

fn claim_as(escrow: &PicCanister, tip: &DealView, who: Principal) -> AcceptDealResult {
    escrow
        .update(
            who,
            "accept_deal",
            (AcceptDealArgs {
                deal_id: tip.id,
                claim_code: tip.claim_code.clone(),
            },),
        )
        .expect("accept_deal call")
}

fn subaccount_balance(escrow: &PicCanister, ledger: &IcrcLedger, tip: &DealView) -> u128 {
    ledger.balance_of_subaccount(escrow.canister_id(), tip.escrow_subaccount.clone())
}

#[test]
fn create_tip_pulls_only_the_amount() {
    let (pic, escrow, ledger) = escrow_and_ledger();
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
    let (pic, escrow, ledger) = escrow_and_ledger();
    let tip = create_tip(&pic, &escrow, &ledger);

    let result = claim(&escrow, &tip);

    assert!(
        matches!(result, AcceptDealResult::Ok(_)),
        "accept_deal: {result:?}"
    );
    let settled = get_deal(&escrow, payer(), tip.id);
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
    let (pic, escrow, ledger) = escrow_and_ledger();
    let tip = create_tip(&pic, &escrow, &ledger);
    let first = claim(&escrow, &tip);
    assert!(matches!(first, AcceptDealResult::Ok(_)), "first: {first:?}");
    let claimer_after = ledger.balance_of_owner(claimer());

    let second = claim(&escrow, &tip);

    assert!(
        matches!(second, AcceptDealResult::Ok(_)),
        "second: {second:?}"
    );
    assert_eq!(
        get_deal(&escrow, payer(), tip.id).status,
        DealStatus::Settled
    );
    assert_eq!(ledger.balance_of_owner(claimer()), claimer_after);
}

#[test]
fn a_settled_tip_is_shown_to_its_parties_only() {
    let (pic, escrow, ledger) = escrow_and_ledger();
    let tip = create_tip(&pic, &escrow, &ledger);
    let claimed = claim(&escrow, &tip);
    assert!(matches!(claimed, AcceptDealResult::Ok(_)), "{claimed:?}");

    // With the claim code too: it is spent.
    let stranger = claim_as(&escrow, &tip, Principal::from_slice(&[77]));

    assert!(
        matches!(
            stranger,
            AcceptDealResult::Err(EscrowError::RecipientMismatch)
        ),
        "{stranger:?}"
    );
}

/// Claims `tip` while the ledger fee is above the whole tip, so the
/// ledger refuses the payout, then puts the fee back.
fn claim_with_a_refused_payout(escrow: &PicCanister, ledger: &IcrcLedger, tip: &DealView) {
    ledger.change_transfer_fee(2 * AMOUNT);
    let failed = claim(escrow, tip);
    ledger.change_transfer_fee(ledger.fee);
    assert!(
        matches!(
            failed,
            AcceptDealResult::Err(EscrowError::TransferFailed(_))
        ),
        "the payout is refused: {failed:?}"
    );
}

#[test]
fn a_tip_whose_payout_failed_is_claimed_again_as_a_tip() {
    let (pic, escrow, ledger) = escrow_and_ledger();
    let tip = create_tip(&pic, &escrow, &ledger);

    claim_with_a_refused_payout(&escrow, &ledger, &tip);

    // Nothing moved, so the tip is still unclaimed.
    let unclaimed = get_deal(&escrow, payer(), tip.id);
    assert_eq!(unclaimed.status, DealStatus::Funded);
    assert_eq!(unclaimed.recipient, None);
    assert_eq!(unclaimed.pending_transfer, None);
    assert_eq!(subaccount_balance(&escrow, &ledger, &tip), AMOUNT);

    let retried = claim(&escrow, &tip);

    assert!(
        matches!(retried, AcceptDealResult::Ok(_)),
        "retry: {retried:?}"
    );
    let settled = get_deal(&escrow, payer(), tip.id);
    assert_eq!(settled.status, DealStatus::Settled);
    assert_eq!(settled.recipient, Some(claimer()));
    let paid = AMOUNT - tip.fees.escrow_fee - ledger.fee;
    assert_eq!(ledger.balance_of_owner(claimer()), paid);

    let again = claim(&escrow, &tip);

    assert!(matches!(again, AcceptDealResult::Ok(_)), "again: {again:?}");
    assert_eq!(
        get_deal(&escrow, payer(), tip.id).status,
        DealStatus::Settled
    );
    assert_eq!(ledger.balance_of_owner(claimer()), paid);
}

#[test]
fn a_tip_whose_payout_failed_can_be_claimed_by_another_holder_of_the_code() {
    let (pic, escrow, ledger) = escrow_and_ledger();
    let tip = create_tip(&pic, &escrow, &ledger);
    claim_with_a_refused_payout(&escrow, &ledger, &tip);

    let result = claim_as(&escrow, &tip, other_claimer());

    assert!(
        matches!(result, AcceptDealResult::Ok(_)),
        "accept_deal: {result:?}"
    );
    let settled = get_deal(&escrow, payer(), tip.id);
    assert_eq!(settled.status, DealStatus::Settled);
    assert_eq!(settled.recipient, Some(other_claimer()));
    assert_eq!(ledger.balance_of_owner(claimer()), 0);
}

#[test]
fn a_tip_whose_payout_failed_refunds_the_payer_after_expiry() {
    let (pic, escrow, ledger) = escrow_and_ledger();
    let tip = create_tip(&pic, &escrow, &ledger);
    claim_with_a_refused_payout(&escrow, &ledger, &tip);
    let payer_before = ledger.balance_of_owner(payer());

    // Past the expiry and before the sweep, which runs every five minutes.
    pic.advance_time(Duration::from_mins(2));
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
    let refunded = get_deal(&escrow, payer(), tip.id);
    assert_eq!(refunded.status, DealStatus::Refunded);
    assert_eq!(refunded.recipient, None);
    assert_eq!(refunded.updated_by, Some(payer()), "not the sweep");
    assert_eq!(
        ledger.balance_of_owner(payer()) - payer_before,
        AMOUNT - tip.fees.escrow_fee - ledger.fee
    );
    assert_eq!(ledger.balance_of_owner(claimer()), 0);
}

#[test]
fn two_claims_at_once_pay_the_tip_once() {
    let (pic, escrow, ledger) = ledger_dedup::setup();
    let tip = create_tip(&pic, &escrow, &ledger);
    let submit = |who| {
        let args = AcceptDealArgs {
            deal_id: tip.id,
            claim_code: tip.claim_code.clone(),
        };
        pic.submit_call(
            escrow.canister_id(),
            who,
            "accept_deal",
            encode_one(args).expect("encode"),
        )
        .expect("submit accept_deal")
    };

    let calls = [submit(claimer()), submit(other_claimer())];

    let paid = calls
        .into_iter()
        .map(|call| pic.await_call(call).expect("escrow reply"))
        .filter(|reply| {
            let result: AcceptDealResult = decode_one(reply).expect("decode");
            matches!(result, AcceptDealResult::Ok(_))
        })
        .count();
    assert_eq!(paid, 1);
    assert_eq!(
        ledger.balance_of_owner(claimer()) + ledger.balance_of_owner(other_claimer()),
        AMOUNT - tip.fees.escrow_fee - ledger.fee
    );
}

#[test]
fn unclaimed_tip_refunds_payer_after_expiry() {
    let (pic, escrow, ledger) = escrow_and_ledger();
    let tip = create_tip(&pic, &escrow, &ledger);
    let payer_before = ledger.balance_of_owner(payer());

    // Past the expiry and before the sweep, which runs every five minutes.
    pic.advance_time(Duration::from_mins(2));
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
    let refunded = get_deal(&escrow, payer(), tip.id);
    assert_eq!(refunded.status, DealStatus::Refunded);
    assert_eq!(refunded.updated_by, Some(payer()), "not the sweep");
    assert_eq!(
        ledger.balance_of_owner(payer()) - payer_before,
        AMOUNT - tip.fees.escrow_fee - ledger.fee
    );
}

#[test]
fn small_tip_only_needs_to_cover_escrow_and_ledger_fee() {
    // A tip cannot be disputed, so the dispute floor of a bound deal
    // does not apply: with EF = 20_000 and LF = 10_000 the smallest
    // tip is 30_001, and its claimer receives 1.
    let (pic, escrow, ledger) = escrow_and_ledger();
    let lf = ledger.fee;
    ledger.approve(payer(), escrow.canister_id(), 40_000 + lf);
    match try_create_tip(&pic, &escrow, 30_000, &ledger) {
        CreateDealResult::Err(EscrowError::AmountBelowMinimum { min }) => {
            assert_eq!(min, 30_001);
        }
        other => panic!("expected AmountBelowMinimum, got {other:?}"),
    }

    let tip = create_tip_of(&pic, &escrow, &ledger, 30_001);
    let result = claim(&escrow, &tip);

    assert!(
        matches!(result, AcceptDealResult::Ok(_)),
        "accept_deal: {result:?}"
    );
    assert_eq!(ledger.balance_of_owner(claimer()), 1);
}

#[test]
fn tip_without_approval_reports_the_ledger_error() {
    let (pic, escrow, ledger) = escrow_and_ledger();

    let result = try_create_tip(&pic, &escrow, AMOUNT, &ledger);

    match result {
        CreateDealResult::Err(EscrowError::TransferFailed(_)) => {}
        other => panic!("expected TransferFailed, got {other:?}"),
    }
    let stored: GetDealResult = escrow
        .query(payer(), "get_deal", (1_u64,))
        .expect("get_deal call");
    assert!(
        matches!(stored, GetDealResult::Err(EscrowError::NotFound)),
        "a failed tip must leave no deal: {stored:?}"
    );
}

#[test]
fn process_expired_deals_handles_at_most_one_batch_per_call() {
    // One more expired tip than a batch holds, three per payer: a
    // principal without history may only have three open deals.
    let creators: Vec<Principal> = (0..17_u8)
        .map(|i| Principal::from_slice(&[50, i]))
        .collect();
    let pic = Arc::new(PocketIc::new());
    let escrow = PicCanisterBuilder::new("escrow")
        .with_controllers(vec![admin()])
        .deploy_to(&pic);
    let ledger = creators
        .iter()
        .fold(IcrcLedgerBuilder::new(), |builder, creator| {
            builder.with_initial_balance(*creator, 1_000_000_000_000)
        })
        .deploy_to(&pic);
    ledger.allow_in(&escrow, admin());
    let expires_at_ns = pic.get_time().as_nanos_since_unix_epoch()
        + u64::try_from(Duration::from_mins(1).as_nanos()).expect("1m fits in u64 ns");
    for i in 0..51 {
        let creator = creators[i / 3];
        ledger.approve(creator, escrow.canister_id(), AMOUNT + ledger.fee);
        let args = tip_args(&ledger, AMOUNT, expires_at_ns);
        let result: CreateDealResult = escrow
            .update(creator, "create_deal", (args,))
            .expect("create_deal call");
        assert!(
            matches!(result, CreateDealResult::Ok(_)),
            "create_deal: {result:?}"
        );
    }
    // Past the tips' expiry but before the 5-minute sweep timer fires,
    // so only these calls process them.
    pic.advance_time(Duration::from_mins(2));

    let first = process_expired(&escrow, u32::MAX);
    assert_eq!(first.len(), 50);
    let second = process_expired(&escrow, u32::MAX);
    assert_eq!(second.len(), 1);
    assert!(!first.contains(&second[0]));
}

fn process_expired(escrow: &PicCanister, limit: u32) -> Vec<u64> {
    let result: ProcessExpiredDealsResult = escrow
        .update(payer(), "process_expired_deals", (limit,))
        .expect("process_expired_deals call");
    match result {
        ProcessExpiredDealsResult::Ok(ids) => *ids,
        ProcessExpiredDealsResult::Err(e) => panic!("process_expired_deals: {e:?}"),
    }
}

#[test]
fn create_deal_refuses_a_ledger_that_is_not_allowed() {
    let pic = Arc::new(PocketIc::new());
    let escrow = PicCanisterBuilder::new("escrow")
        .with_controllers(vec![admin()])
        .deploy_to(&pic);
    let unlisted = IcrcLedgerBuilder::new()
        .with_initial_balance(payer(), 1_000_000_000_000)
        .deploy_to(&pic);
    unlisted.approve(payer(), escrow.canister_id(), AMOUNT + unlisted.fee);
    let payer_before = unlisted.balance_of_owner(payer());

    let result = try_create_tip(&pic, &escrow, AMOUNT, &unlisted);

    assert!(
        matches!(result, CreateDealResult::Err(EscrowError::UnsupportedAsset)),
        "create_deal: {result:?}"
    );
    assert_eq!(unlisted.balance_of_owner(payer()), payer_before);
}

#[test]
fn a_tip_pays_fees_in_the_units_of_its_own_ledger() {
    // A ckETH-like token: 18 decimals and a transfer fee of
    // 2_000_000_000_000 base units. Nothing about it is configured: the
    // fees follow from the fee the ledger itself reports.
    let ledger_fee: u128 = 2_000_000_000_000;
    let amount: u128 = 1_000_000_000_000_000_000;
    let pic = Arc::new(PocketIc::new());
    let escrow = PicCanisterBuilder::new("escrow")
        .with_controllers(vec![admin()])
        .deploy_to(&pic);
    let ledger = IcrcLedgerBuilder::new()
        .with_transfer_fee(ledger_fee)
        .with_decimals(18)
        .with_initial_balance(payer(), 10 * amount)
        .deploy_to(&pic);
    ledger.allow_in(&escrow, admin());

    let tip = create_tip_of(&pic, &escrow, &ledger, amount);
    assert_eq!(tip.token.decimals, 18);
    assert_eq!(tip.fees.ledger_fee_at_create, ledger_fee);
    let fees: FeesView = escrow
        .query(payer(), "get_fees", ())
        .expect("get_fees call");
    assert_eq!(
        tip.fees.escrow_fee,
        ledger_fee * u128::from(fees.escrow_fee_multiplier)
    );

    let result = claim(&escrow, &tip);
    assert!(
        matches!(result, AcceptDealResult::Ok(_)),
        "accept_deal: {result:?}"
    );
    assert_eq!(
        ledger.balance_of_owner(claimer()),
        amount - tip.fees.escrow_fee - ledger_fee
    );
}

#[test]
fn a_deal_records_the_token_as_its_ledger_describes_it() {
    let (pic, escrow, ledger) = escrow_and_ledger();

    let tip = create_tip(&pic, &escrow, &ledger);

    assert_eq!(
        tip.token,
        TokenSnapshot {
            symbol: "TEST".to_owned(),
            name: "Test Token".to_owned(),
            decimals: 8,
        }
    );
    assert_eq!(tip.fees.ledger_fee_at_create, ledger.fee);
    assert_eq!(get_deal(&escrow, payer(), tip.id).token, tip.token);
}

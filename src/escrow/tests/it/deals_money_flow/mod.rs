//! The money of two-party deals, on a real ICRC-1 / ICRC-2 ledger in
//! pocket-ic: every test checks the balance of each party and what is left
//! in the deal subaccount.
//!
//! - Each party deposits what it owes in its first call: the creator in `create_deal`, the other in
//!   `consent_deal`. The payer owes `amount + DC/2`, the recipient `DC/2`.
//! - A deal that ends without a panel pays `amount − escrow_fee + DC/2 − ledger_fee` to one party
//!   and `DC/2 − ledger_fee` to the other, and leaves `escrow_fee` in the subaccount.
//! - A deal cancelled or rejected before it is funded returns each deposit minus one ledger fee,
//!   and charges no `escrow_fee` (RFC-002 § Q5).

mod before_funding;
mod consent;
mod expiry;
mod outcome;

use core::time::Duration;
use std::sync::Arc;

use candid::{decode_one, CandidType, Principal};
use escrow::{
    api::deals::{
        params::{
            AcceptDealArgs, CancelDealArgs, ConsentDealArgs, FundDealArgs, ReclaimDealArgs,
            RejectDealArgs,
        },
        results::{
            AcceptDealResult, CancelDealResult, ConsentDealResult, CreateDealResult, DealView,
            ProcessExpiredDealsResult, ReclaimDealResult, RejectDealResult, SignDealResult,
        },
    },
    types::deal::Signature,
};
use pocket_ic::{common::rest::RawMessageId, PocketIc, PocketIcBuilder};
use serde::de::DeserializeOwned;

use crate::utils::{
    icrc_ledger::{IcrcLedger, IcrcLedgerBuilder},
    pic_canister::{PicCanister, PicCanisterBuilder, PicCanisterTrait},
    setup::{admin, bound_deal_args, get_deal, payer, recipient, CREATION_FEE},
};

fn create_bound_deal_as(
    escrow: &PicCanister,
    creator: Principal,
    ledger: &IcrcLedger,
    amount: u128,
    expires_at_ns: u64,
) -> DealView {
    let args = bound_deal_args(ledger, amount, expires_at_ns);
    let result: CreateDealResult = escrow
        .update(creator, "create_deal", (args,))
        .expect("create_deal call");
    match result {
        CreateDealResult::Ok(view) => *view,
        CreateDealResult::Err(e) => panic!("create_deal: {e:?}"),
    }
}

fn try_create_bound_deal_as(
    escrow: &PicCanister,
    creator: Principal,
    ledger: &IcrcLedger,
    amount: u128,
    expires_at_ns: u64,
) -> CreateDealResult {
    let args = bound_deal_args(ledger, amount, expires_at_ns);
    escrow
        .update(creator, "create_deal", (args,))
        .expect("create_deal call")
}

/// Calls `consent_deal` from `caller`. The receiver path performs an
/// ICRC-2 `transfer_from` of `DC/2`; callers must have approved the
/// escrow canister beforehand.
fn consent(escrow: &PicCanister, caller: Principal, deal_id: u64) {
    let result: ConsentDealResult = escrow
        .update(caller, "consent_deal", (ConsentDealArgs { deal_id },))
        .expect("consent_deal call");
    match result {
        ConsentDealResult::Ok(_) => {}
        ConsentDealResult::Err(e) => panic!("consent_deal: {e:?}"),
    }
}

fn try_consent(escrow: &PicCanister, caller: Principal, deal_id: u64) -> ConsentDealResult {
    escrow
        .update(caller, "consent_deal", (ConsentDealArgs { deal_id },))
        .expect("consent_deal call")
}

fn accept(escrow: &PicCanister, caller: Principal, deal_id: u64) -> DealView {
    let args = AcceptDealArgs {
        deal_id,
        claim_code: None,
    };
    let result: AcceptDealResult = escrow
        .update(caller, "accept_deal", (args,))
        .expect("accept_deal call");
    match result {
        AcceptDealResult::Ok(view) => *view,
        AcceptDealResult::Err(e) => panic!("accept_deal: {e:?}"),
    }
}

fn reclaim(escrow: &PicCanister, caller: Principal, deal_id: u64) -> DealView {
    let result: ReclaimDealResult = escrow
        .update(caller, "reclaim_deal", (ReclaimDealArgs { deal_id },))
        .expect("reclaim_deal call");
    match result {
        ReclaimDealResult::Ok(view) => *view,
        ReclaimDealResult::Err(e) => panic!("reclaim_deal: {e:?}"),
    }
}

fn reject(escrow: &PicCanister, caller: Principal, deal_id: u64) -> DealView {
    let result: RejectDealResult = escrow
        .update(caller, "reject_deal", (RejectDealArgs { deal_id },))
        .expect("reject_deal call");
    match result {
        RejectDealResult::Ok(view) => *view,
        RejectDealResult::Err(e) => panic!("reject_deal: {e:?}"),
    }
}

fn cancel(escrow: &PicCanister, caller: Principal, deal_id: u64) -> DealView {
    let result: CancelDealResult = escrow
        .update(caller, "cancel_deal", (CancelDealArgs { deal_id },))
        .expect("cancel_deal call");
    match result {
        CancelDealResult::Ok(view) => *view,
        CancelDealResult::Err(e) => panic!("cancel_deal: {e:?}"),
    }
}

fn process_expired(escrow: &PicCanister, caller: Principal, limit: u32) -> Vec<u64> {
    let result: ProcessExpiredDealsResult = escrow
        .update(caller, "process_expired_deals", (limit,))
        .expect("process_expired_deals call");
    match result {
        ProcessExpiredDealsResult::Ok(ids) => *ids,
        ProcessExpiredDealsResult::Err(e) => panic!("process_expired_deals: {e:?}"),
    }
}

/// Calls either `sign_yes` or `sign_no` depending on `vote`. Both
/// take the same `FundDealArgs` payload: the verb is encoded in
/// the endpoint name.
fn sign(escrow: &PicCanister, caller: Principal, deal_id: u64, vote: &Signature) -> DealView {
    let method = match vote {
        Signature::Yes => "sign_yes",
        Signature::No => "sign_no",
        Signature::Empty => panic!("sign helper: Empty is not a callable vote"),
    };
    let result: SignDealResult = escrow
        .update(caller, method, (FundDealArgs { deal_id },))
        .unwrap_or_else(|e| panic!("{method} call: {e:?}"));
    match result {
        SignDealResult::Ok(view) => *view,
        SignDealResult::Err(e) => panic!("{method}: {e:?}"),
    }
}

/// Returns a nanosecond timestamp comfortably in the future relative
/// to pocket-ic's deterministic clock at fresh-canister time.
fn far_future(pic: &PocketIc) -> u64 {
    let now_ns = pic.get_time().as_nanos_since_unix_epoch();
    let bump = u64::try_from(Duration::from_hours(1).as_nanos()).expect("1h fits in u64 ns");
    now_ns + bump
}

/// One-minute expiry: close enough to advance past in the test loop.
fn short_expiry(pic: &PocketIc) -> u64 {
    let now_ns = pic.get_time().as_nanos_since_unix_epoch();
    let bump = u64::try_from(Duration::from_mins(1).as_nanos()).expect("1m fits in u64 ns");
    now_ns + bump
}

/// Conservative pre-approval headroom for a 3a payer-creator: the
/// payer needs to cover `amount + DC/2 + creation_fee + 2*LF`
/// (two `transfer_from`s at create: one to the deal subaccount,
/// one to the treasury). Under the default `DisputeConfig`
/// (`arbitration_fee_bps = 500` = 5%), `DC = amount * 5 / 100`
/// and `DC/2 = amount / 40`.
fn payer_create_approval(amount: u128, lf: u128) -> u128 {
    let worst_case_dc_half = amount / 40;
    amount + worst_case_dc_half + CREATION_FEE + 2 * lf + 1
}

/// Conservative pre-approval headroom for a 3b recipient-creator:
/// `DC/2 + creation_fee + 2*LF`. Same two-`transfer_from` pattern.
fn recipient_create_approval(amount: u128, lf: u128) -> u128 {
    let worst_case_dc_half = amount / 40;
    worst_case_dc_half + CREATION_FEE + 2 * lf + 1
}

/// End-to-end helper: create a 3a payer-creator deal and have the
/// recipient consent, leaving the deal in `Funded` state ready for
/// the two-signature tally. Returns the `DealView` after consent
/// (status `Funded`, both consents `Accepted`, both signatures
/// `Empty`).
fn setup_funded_3a_deal(
    pic: &PocketIc,
    escrow: &PicCanister,
    ledger: &IcrcLedger,
    amount: u128,
    expires_at_ns: u64,
) -> DealView {
    let lf = ledger.fee;
    ledger.approve(
        payer(),
        escrow.canister_id(),
        payer_create_approval(amount, lf),
    );
    let deal = create_bound_deal_as(escrow, payer(), ledger, amount, expires_at_ns);
    let dc_half = deal.fees.dispute_reserve_per_party;
    ledger.approve(recipient(), escrow.canister_id(), dc_half + lf);
    consent(escrow, recipient(), deal.id);
    // pic.tick is unused here but the parameter is kept for callers that need a fresh time read.
    let _ = pic;
    get_deal(escrow, payer(), deal.id)
}

/// Like `utils::setup::escrow_and_ledger`, with the ledger on a second application subnet. A
/// payout's two transfers are then rounds apart, so a test can stop
/// the ledger between them; on one subnet both finish in one round.
fn setup_with_ledger_on_another_subnet() -> (Arc<PocketIc>, PicCanister, IcrcLedger) {
    let pic = Arc::new(
        PocketIcBuilder::new()
            .with_application_subnet()
            .with_application_subnet()
            .build(),
    );
    let escrow = PicCanisterBuilder::new("escrow")
        .with_controllers(vec![admin()])
        .deploy_to(&pic);
    let escrow_subnet = pic.get_subnet(escrow.canister_id()).expect("escrow subnet");
    let ledger_subnet = pic
        .topology()
        .get_app_subnets()
        .into_iter()
        .find(|subnet| *subnet != escrow_subnet)
        .expect("a second application subnet");
    let ledger = IcrcLedgerBuilder::new()
        .with_initial_balance(payer(), 1_000_000_000_000)
        .with_initial_balance(recipient(), 1_000_000_000_000)
        .on_subnet(ledger_subnet)
        .deploy_to(&pic);
    ledger.allow_in(&escrow, admin());
    (pic, escrow, ledger)
}

/// Runs the submitted escrow call until `first_transfer_landed`, stops
/// the ledger so every later ledger call of it fails, starts the
/// ledger again once the call answered, and returns that answer.
fn stop_ledger_between_transfers<R: CandidType + DeserializeOwned>(
    pic: &PocketIc,
    ledger: &IcrcLedger,
    message: RawMessageId,
    first_transfer_landed: impl Fn() -> bool,
) -> R {
    let ledger_controller = Principal::from_slice(&[10, 0, 1]);
    for _ in 0..200 {
        if first_transfer_landed() {
            break;
        }
        pic.tick();
    }
    assert!(first_transfer_landed(), "the first transfer never landed");
    pic.stop_canister(ledger.principal(), Some(ledger_controller))
        .expect("stop ledger");
    let reply = pic.await_call(message).expect("escrow reply");
    pic.start_canister(ledger.principal(), Some(ledger_controller))
        .expect("start ledger");
    decode_one(&reply).expect("decode")
}

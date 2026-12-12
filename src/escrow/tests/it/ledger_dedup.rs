//! Integration tests for the ledger deduplication of the escrow's
//! transfers, driven against a real ICRC-1 / ICRC-2 ledger installed
//! in pocket-ic.
//!
//! A deal records each transfer before sending it (`pending_transfer`:
//! leg, accounts, amount and the `created_at_time` taken when that leg
//! is first attempted), and a retry resends exactly that transaction,
//! so the ledger answers `Duplicate` if it landed. The tests leave a
//! transfer unanswered by stopping the ledger under the escrow's call,
//! then stand in for "it landed but the reply was lost" by sending the
//! recorded transaction to the ledger as the escrow canister itself,
//! before the escrow's own retry.

use core::time::Duration;
use std::sync::Arc;

use candid::{encode_one, Principal};
use escrow::{
    api::deals::{
        errors::EscrowError,
        params::{
            AcceptDealArgs, CancelDealArgs, ConsentDealArgs, CreateDealArgs, ReclaimDealArgs,
            RejectDealArgs,
        },
        results::{
            AcceptDealResult, CancelDealResult, ConsentDealResult, CreateDealResult, DealView,
            GetDealResult, ReclaimDealResult, RejectDealResult,
        },
    },
    ledger::TransferKey,
    types::{
        asset::Asset,
        deal::{Consent, DealStatus},
        ledger_types::{Account as EscrowAccount, PendingTransfer, TransferLeg},
    },
};
use pocket_ic::{PocketIc, PocketIcBuilder};

use crate::utils::{
    icrc_ledger::{Account, IcrcLedger, IcrcLedgerBuilder},
    pic_canister::{PicCanister, PicCanisterBuilder, PicCanisterTrait},
};

const AMOUNT: u128 = 1_000_000_000;

const INITIAL_BALANCE: u128 = 1_000_000_000_000;

/// Default creation fee on the test ledger: two of its `10_000`
/// transfer fees.
const CREATION_FEE: u128 = 20_000;

fn payer() -> Principal {
    Principal::from_slice(&[1])
}

fn recipient() -> Principal {
    Principal::from_slice(&[2])
}

fn stranger() -> Principal {
    Principal::from_slice(&[5])
}

fn admin() -> Principal {
    Principal::from_slice(&[200])
}

/// The escrow and a ledger on another subnet that runs first in each
/// round: a transfer the escrow sends reaches the ledger one round
/// later, so a test can stop the ledger between the escrow recording a
/// transfer and the ledger receiving it.
fn setup() -> (Arc<PocketIc>, PicCanister, IcrcLedger) {
    let pic = Arc::new(
        PocketIcBuilder::new()
            .with_nns_subnet()
            .with_application_subnet()
            .build(),
    );
    let escrow = PicCanisterBuilder::new("escrow")
        .with_controllers(vec![admin()])
        .deploy_to(&pic);
    let ledger_subnet = pic.topology().get_nns().expect("nns subnet");
    let ledger = IcrcLedgerBuilder::new()
        .with_initial_balance(payer(), INITIAL_BALANCE)
        .with_initial_balance(recipient(), INITIAL_BALANCE)
        .on_subnet(ledger_subnet)
        .deploy_to(&pic);
    ledger.allow_in(&escrow, admin());
    (pic, escrow, ledger)
}

fn now_ns(pic: &PocketIc) -> u64 {
    pic.get_time().as_nanos_since_unix_epoch()
}

fn hours(n: u64) -> Duration {
    Duration::from_hours(n)
}

/// Lets `wait` pass, then enough rounds for the housekeeping timer,
/// which may fire on the way, to finish its sweep: a test call made
/// while it holds a deal's lock would be refused.
fn pass(pic: &PocketIc, wait: Duration) {
    pic.advance_time(wait);
    for _ in 0..30 {
        pic.tick();
    }
}

fn create(
    pic: &PocketIc,
    escrow: &PicCanister,
    ledger: &IcrcLedger,
    recipient: Option<Principal>,
    lifetime: Duration,
) -> DealView {
    let lifetime_ns = u64::try_from(lifetime.as_nanos()).expect("lifetime fits in u64 ns");
    let args = CreateDealArgs {
        amount: AMOUNT,
        asset: Asset::Icrc(ledger.principal()),
        expires_at_ns: now_ns(pic) + lifetime_ns,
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

fn create_tip(
    pic: &PocketIc,
    escrow: &PicCanister,
    ledger: &IcrcLedger,
    lifetime: Duration,
) -> DealView {
    ledger.approve(payer(), escrow.canister_id(), AMOUNT + ledger.fee);
    create(pic, escrow, ledger, None, lifetime)
}

/// A bound deal created by the payer, still waiting for the
/// recipient's consent.
fn create_bound(pic: &PocketIc, escrow: &PicCanister, ledger: &IcrcLedger) -> DealView {
    ledger.approve(
        payer(),
        escrow.canister_id(),
        AMOUNT + AMOUNT / 40 + CREATION_FEE + 2 * ledger.fee + 1,
    );
    create(pic, escrow, ledger, Some(recipient()), hours(1))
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

fn claim(escrow: &PicCanister, tip: &DealView) -> AcceptDealResult {
    claim_as(escrow, tip, recipient())
}

fn claim_as(escrow: &PicCanister, tip: &DealView, who: Principal) -> AcceptDealResult {
    escrow
        .update(who, "accept_deal", (claim_args(tip),))
        .expect("accept_deal call")
}

fn claim_args(tip: &DealView) -> AcceptDealArgs {
    AcceptDealArgs {
        deal_id: tip.id,
        claim_code: tip.claim_code.clone(),
    }
}

fn claim_call(tip: &DealView) -> (Principal, &'static str, Vec<u8>) {
    (
        recipient(),
        "accept_deal",
        encode_one(claim_args(tip)).expect("encode"),
    )
}

fn reclaim(escrow: &PicCanister, deal_id: u64) -> ReclaimDealResult {
    escrow
        .update(payer(), "reclaim_deal", (ReclaimDealArgs { deal_id },))
        .expect("reclaim_deal call")
}

fn consent(escrow: &PicCanister, deal_id: u64) -> ConsentDealResult {
    escrow
        .update(recipient(), "consent_deal", (ConsentDealArgs { deal_id },))
        .expect("consent_deal call")
}

fn deal_account(escrow: &PicCanister, deal: &DealView) -> Account {
    Account {
        owner: escrow.canister_id(),
        subaccount: Some(deal.escrow_subaccount.clone()),
    }
}

fn account(account: &EscrowAccount) -> Account {
    Account {
        owner: account.owner,
        subaccount: account.subaccount.clone(),
    }
}

fn pending_transfer(escrow: &PicCanister, deal_id: u64) -> PendingTransfer {
    get_deal(escrow, deal_id)
        .pending_transfer
        .expect("the unanswered transfer is recorded")
}

/// Lets `wait` pass, submits `method` and stops the ledger as soon
/// as the escrow has recorded a transfer, so that transfer reaches a
/// stopped ledger and gets no answer the escrow can rely on. Then
/// starts the ledger again and returns the record (see [`setup`]).
/// When `wait` lets the deal expire, the housekeeping timer may send
/// the same leg first; it meets the same stopped ledger.
fn leave_unanswered(
    pic: &PocketIc,
    escrow: &PicCanister,
    ledger: &IcrcLedger,
    deal_id: u64,
    wait: Duration,
    (sender, method, arg): (Principal, &str, Vec<u8>),
) -> PendingTransfer {
    pic.advance_time(wait);
    let message = pic
        .submit_call(escrow.canister_id(), sender, method, arg)
        .expect("submit escrow call");
    let mut recorded = None;
    for _ in 0..200 {
        recorded = get_deal(escrow, deal_id).pending_transfer;
        if recorded.is_some() {
            break;
        }
        pic.tick();
    }
    let recorded = recorded.expect("the escrow recorded a transfer");
    ledger.stop();
    pic.await_call(message).expect("escrow reply");
    ledger.start();
    assert_eq!(
        get_deal(escrow, deal_id).pending_transfer.as_ref(),
        Some(&recorded),
        "the unanswered transfer stays recorded"
    );
    recorded
}

fn reclaim_call(deal_id: u64) -> (Principal, &'static str, Vec<u8>) {
    let args = ReclaimDealArgs { deal_id };
    (payer(), "reclaim_deal", encode_one(args).expect("encode"))
}

/// Lands the recorded transaction as the escrow itself would have:
/// the attempt went through and only its reply was lost.
fn land_as_escrow(
    escrow: &PicCanister,
    ledger: &IcrcLedger,
    deal: &DealView,
    pending: &PendingTransfer,
) {
    let memo = TransferKey::for_deal(deal.id, pending.leg, pending.created_at_time).memo;
    match &pending.from {
        Some(from) => ledger.transfer_from_as(
            escrow.canister_id(),
            account(from),
            account(&pending.to),
            pending.amount,
            memo,
            pending.created_at_time,
        ),
        None => ledger.transfer_as(
            escrow.canister_id(),
            Some(deal.escrow_subaccount.clone()),
            account(&pending.to),
            pending.amount,
            memo,
            pending.created_at_time,
        ),
    }
    .expect("the recorded attempt lands");
}

#[test]
fn each_leg_carries_the_deal_memo_and_the_time_of_its_own_first_attempt() {
    let (pic, escrow, ledger) = setup();
    let tip = create_tip(&pic, &escrow, &ledger, hours(48));
    let deposit = ledger.last_transfer();
    assert_eq!(
        deposit.memo,
        Some(TransferKey::for_deal(tip.id, TransferLeg::CreatorDeposit, 0).memo)
    );

    pic.advance_time(hours(22));
    pic.tick();
    let claimed_at = now_ns(&pic);
    assert!(matches!(claim(&escrow, &tip), AcceptDealResult::Ok(_)));

    let payout = ledger.last_transfer();
    assert_eq!(payout.to.owner, recipient());
    assert_eq!(
        payout.memo,
        Some(TransferKey::for_deal(tip.id, TransferLeg::SettlementPayout, 0).memo)
    );
    let payout_time = payout.created_at_time.expect("created_at_time");
    assert!(payout_time >= claimed_at, "{payout_time} < {claimed_at}");
    assert_eq!(get_deal(&escrow, tip.id).pending_transfer, None);
}

#[test]
fn a_refund_that_landed_unanswered_is_paid_once_after_a_fee_change() {
    let (pic, escrow, ledger) = setup();
    let tip = create_tip(&pic, &escrow, &ledger, hours(1));
    let old_fee = ledger.fee;
    let payer_before = ledger.balance_of_owner(payer());

    let pending = leave_unanswered(
        &pic,
        &escrow,
        &ledger,
        tip.id,
        hours(2),
        reclaim_call(tip.id),
    );
    assert_eq!(pending.leg, TransferLeg::RefundPayout);
    assert_eq!(pending.amount, AMOUNT - tip.fees.escrow_fee - old_fee);
    assert_eq!(get_deal(&escrow, tip.id).status, DealStatus::Funded);
    land_as_escrow(&escrow, &ledger, &tip, &pending);

    // The fee changes before the retry: the escrow would now price the
    // refund differently, but it resends the recorded one.
    ledger.change_transfer_fee(2 * old_fee);
    let result = reclaim(&escrow, tip.id);

    assert!(matches!(result, ReclaimDealResult::Ok(_)), "{result:?}");
    let refunded = get_deal(&escrow, tip.id);
    assert_eq!(refunded.status, DealStatus::Refunded);
    assert_eq!(refunded.pending_transfer, None);
    assert_eq!(
        ledger.balance_of_owner(payer()) - payer_before,
        pending.amount
    );
    assert_eq!(
        ledger.balance_of(deal_account(&escrow, &tip)),
        tip.fees.escrow_fee
    );
}

#[test]
fn a_leg_first_sent_late_in_the_deal_is_deduplicated_on_its_own_time() {
    let (pic, escrow, ledger) = setup();
    let tip = create_tip(&pic, &escrow, &ledger, hours(1));
    let payer_before = ledger.balance_of_owner(payer());

    // The refund is first attempted 22 hours after the deposit and
    // retried 2 hours later: 24 hours after the deal's first transfer,
    // still inside the window of the refund's own time.
    let pending = leave_unanswered(
        &pic,
        &escrow,
        &ledger,
        tip.id,
        hours(22),
        reclaim_call(tip.id),
    );
    land_as_escrow(&escrow, &ledger, &tip, &pending);
    pass(&pic, hours(2));

    let result = reclaim(&escrow, tip.id);

    assert!(matches!(result, ReclaimDealResult::Ok(_)), "{result:?}");
    assert_eq!(get_deal(&escrow, tip.id).status, DealStatus::Refunded);
    assert_eq!(
        ledger.balance_of_owner(payer()) - payer_before,
        pending.amount
    );
}

#[test]
fn a_consent_deposit_that_landed_unanswered_is_pulled_once() {
    let (pic, escrow, ledger) = setup();
    let deal = create_bound(&pic, &escrow, &ledger);
    let reserve = deal.fees.dispute_reserve_per_party;
    // Allowance for one pull only.
    ledger.approve(recipient(), escrow.canister_id(), reserve + ledger.fee);
    let recipient_before = ledger.balance_of_owner(recipient());

    let pending = leave_unanswered(
        &pic,
        &escrow,
        &ledger,
        deal.id,
        Duration::ZERO,
        (
            recipient(),
            "consent_deal",
            encode_one(ConsentDealArgs { deal_id: deal.id }).expect("encode"),
        ),
    );
    assert_eq!(pending.leg, TransferLeg::CounterpartyDeposit);
    land_as_escrow(&escrow, &ledger, &deal, &pending);

    let result = consent(&escrow, deal.id);

    assert!(matches!(result, ConsentDealResult::Ok(_)), "{result:?}");
    assert_eq!(get_deal(&escrow, deal.id).status, DealStatus::Funded);
    assert_eq!(
        recipient_before - ledger.balance_of_owner(recipient()),
        reserve + ledger.fee
    );
}

#[test]
fn the_expiry_sweep_and_reclaim_share_the_recorded_tip_refund() {
    let (pic, escrow, ledger) = setup();
    let tip = create_tip(&pic, &escrow, &ledger, hours(1));

    let pending = leave_unanswered(
        &pic,
        &escrow,
        &ledger,
        tip.id,
        hours(2),
        (
            admin(),
            "process_expired_deals",
            encode_one(50_u32).expect("encode"),
        ),
    );
    assert_eq!(pending.leg, TransferLeg::RefundPayout);
    land_as_escrow(&escrow, &ledger, &tip, &pending);
    let payer_after_refund = ledger.balance_of_owner(payer());

    let result = reclaim(&escrow, tip.id);

    assert!(matches!(result, ReclaimDealResult::Ok(_)), "{result:?}");
    assert_eq!(get_deal(&escrow, tip.id).status, DealStatus::Refunded);
    assert_eq!(ledger.balance_of_owner(payer()), payer_after_refund);
}

#[test]
fn an_unanswered_leg_that_never_landed_does_not_block_another_one() {
    let (pic, escrow, ledger) = setup();
    let deal = create_bound(&pic, &escrow, &ledger);
    let reserve = deal.fees.dispute_reserve_per_party;
    ledger.approve(recipient(), escrow.canister_id(), reserve + ledger.fee);
    let recipient_before = ledger.balance_of_owner(recipient());
    let payer_before = ledger.balance_of_owner(payer());

    // The recipient's deposit gets no answer and never lands.
    let pending = leave_unanswered(
        &pic,
        &escrow,
        &ledger,
        deal.id,
        Duration::ZERO,
        (
            recipient(),
            "consent_deal",
            encode_one(ConsentDealArgs { deal_id: deal.id }).expect("encode"),
        ),
    );
    assert_eq!(pending.leg, TransferLeg::CounterpartyDeposit);

    // The payer cancels: the balance shows the deposit never came in,
    // so the payer's return goes ahead.
    let result: CancelDealResult = escrow
        .update(
            payer(),
            "cancel_deal",
            (CancelDealArgs { deal_id: deal.id },),
        )
        .expect("cancel_deal call");

    assert!(matches!(result, CancelDealResult::Ok(_)), "{result:?}");
    let cancelled = get_deal(&escrow, deal.id);
    assert_eq!(cancelled.status, DealStatus::Cancelled);
    assert_eq!(cancelled.pending_transfer, None);
    assert_eq!(
        ledger.balance_of_owner(payer()) - payer_before,
        AMOUNT + reserve - ledger.fee
    );
    assert_eq!(ledger.balance_of_owner(recipient()), recipient_before);
}

#[test]
fn a_retry_past_the_window_sends_anew_when_the_balance_shows_nothing_left() {
    let (pic, escrow, ledger) = setup();
    let tip = create_tip(&pic, &escrow, &ledger, hours(1));
    let pending = leave_unanswered(
        &pic,
        &escrow,
        &ledger,
        tip.id,
        hours(2),
        reclaim_call(tip.id),
    );
    let payer_before = ledger.balance_of_owner(payer());

    // Past the ledger's window the recorded time is refused as
    // `TooOld`; the balance shows the refund never left.
    pass(&pic, hours(25));
    let result = reclaim(&escrow, tip.id);

    assert!(matches!(result, ReclaimDealResult::Ok(_)), "{result:?}");
    assert_eq!(get_deal(&escrow, tip.id).status, DealStatus::Refunded);
    assert_eq!(
        ledger.balance_of_owner(payer()) - payer_before,
        pending.amount
    );
    let refund = ledger.last_transfer();
    assert!(refund.created_at_time > Some(pending.created_at_time));
}

#[test]
fn a_retry_past_the_window_pays_nothing_when_the_balance_shows_it_landed() {
    let (pic, escrow, ledger) = setup();
    let tip = create_tip(&pic, &escrow, &ledger, hours(1));
    let pending = leave_unanswered(
        &pic,
        &escrow,
        &ledger,
        tip.id,
        hours(2),
        reclaim_call(tip.id),
    );
    land_as_escrow(&escrow, &ledger, &tip, &pending);
    let payer_after_refund = ledger.balance_of_owner(payer());

    pass(&pic, hours(25));
    let result = reclaim(&escrow, tip.id);

    // The ledger no longer answers `Duplicate` and the balance shows
    // the refund left: nothing is sent, the record stays for a check.
    assert!(matches!(result, ReclaimDealResult::Err(_)), "{result:?}");
    assert_eq!(ledger.balance_of_owner(payer()), payer_after_refund);
    assert_eq!(pending_transfer(&escrow, tip.id), pending);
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
    let in_flight = get_deal(&escrow, tip.id);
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
        get_deal(&escrow, tip.id).pending_transfer,
        Some(pending.clone())
    );

    let retried = claim(&escrow, &tip);

    assert!(matches!(retried, AcceptDealResult::Ok(_)), "{retried:?}");
    let settled = get_deal(&escrow, tip.id);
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
    let settled = get_deal(&escrow, tip.id);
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

    let settled = get_deal(&escrow, tip.id);
    assert_eq!(settled.status, DealStatus::Settled);
    assert_eq!(settled.recipient, Some(recipient()));
    assert_eq!(
        ledger.balance_of_owner(recipient()) - claimer_before,
        pending.amount
    );
    assert_eq!(ledger.balance_of_owner(payer()), payer_before);
}

fn cancel(escrow: &PicCanister, caller: Principal, deal_id: u64) -> CancelDealResult {
    escrow
        .update(caller, "cancel_deal", (CancelDealArgs { deal_id },))
        .expect("cancel_deal call")
}

fn reject(escrow: &PicCanister, caller: Principal, deal_id: u64) -> RejectDealResult {
    escrow
        .update(caller, "reject_deal", (RejectDealArgs { deal_id },))
        .expect("reject_deal call")
}

/// The recipient consents to `deal`, its reserve lands in the deal
/// subaccount and the reply is lost: the deal stays `Created`, with the
/// recipient's consent `Pending` and the deposit recorded.
fn lose_consent_reply(pic: &PocketIc, escrow: &PicCanister, ledger: &IcrcLedger, deal: &DealView) {
    let reserve = deal.fees.dispute_reserve_per_party;
    ledger.approve(recipient(), escrow.canister_id(), reserve + ledger.fee);
    let pending = leave_unanswered(
        pic,
        escrow,
        ledger,
        deal.id,
        Duration::ZERO,
        (
            recipient(),
            "consent_deal",
            encode_one(ConsentDealArgs { deal_id: deal.id }).expect("encode"),
        ),
    );
    assert_eq!(pending.leg, TransferLeg::CounterpartyDeposit);
    land_as_escrow(escrow, ledger, deal, &pending);
    let unrecorded = get_deal(escrow, deal.id);
    assert_eq!(unrecorded.status, DealStatus::Created);
    assert_eq!(unrecorded.recipient_consent, Consent::Pending);
}

#[test]
fn a_cancel_returns_a_consent_deposit_whose_reply_was_lost() {
    let (pic, escrow, ledger) = setup();
    let deal = create_bound(&pic, &escrow, &ledger);
    let reserve = deal.fees.dispute_reserve_per_party;
    lose_consent_reply(&pic, &escrow, &ledger, &deal);
    let payer_before = ledger.balance_of_owner(payer());
    let recipient_before = ledger.balance_of_owner(recipient());

    let result = cancel(&escrow, payer(), deal.id);

    assert!(matches!(result, CancelDealResult::Ok(_)), "{result:?}");
    let cancelled = get_deal(&escrow, deal.id);
    assert_eq!(cancelled.status, DealStatus::Cancelled);
    assert_eq!(cancelled.pending_transfer, None);
    assert_eq!(cancelled.pending_payout, None);
    assert_eq!(
        ledger.balance_of_owner(payer()) - payer_before,
        AMOUNT + reserve - ledger.fee
    );
    assert_eq!(
        ledger.balance_of_owner(recipient()) - recipient_before,
        reserve - ledger.fee
    );
    assert_eq!(ledger.balance_of(deal_account(&escrow, &deal)), 0);
}

#[test]
fn a_reject_after_expiry_returns_a_consent_deposit_whose_reply_was_lost() {
    let (pic, escrow, ledger) = setup();
    let deal = create_bound(&pic, &escrow, &ledger);
    let reserve = deal.fees.dispute_reserve_per_party;
    lose_consent_reply(&pic, &escrow, &ledger, &deal);
    let payer_before = ledger.balance_of_owner(payer());
    let recipient_before = ledger.balance_of_owner(recipient());

    // Past the deal's expiry the consent cannot be finished any more.
    pass(&pic, hours(2));
    let retried = consent(&escrow, deal.id);
    assert!(
        matches!(retried, ConsentDealResult::Err(EscrowError::Expired)),
        "{retried:?}"
    );

    let result = reject(&escrow, recipient(), deal.id);

    assert!(matches!(result, RejectDealResult::Ok(_)), "{result:?}");
    let rejected = get_deal(&escrow, deal.id);
    assert_eq!(rejected.status, DealStatus::Rejected);
    assert_eq!(rejected.recipient_consent, Consent::Rejected);
    assert_eq!(
        ledger.balance_of_owner(payer()) - payer_before,
        AMOUNT + reserve - ledger.fee
    );
    assert_eq!(
        ledger.balance_of_owner(recipient()) - recipient_before,
        reserve - ledger.fee
    );
    assert_eq!(ledger.balance_of(deal_account(&escrow, &deal)), 0);
}

#[test]
fn a_cancel_retried_after_a_partial_refund_returns_the_payer_deposit_once() {
    let (pic, escrow, ledger) = setup();
    let deal = create_bound(&pic, &escrow, &ledger);
    let reserve = deal.fees.dispute_reserve_per_party;
    let old_fee = ledger.fee;
    lose_consent_reply(&pic, &escrow, &ledger, &deal);
    let payer_before = ledger.balance_of_owner(payer());
    let recipient_before = ledger.balance_of_owner(recipient());

    // The fee now exceeds the reserve: the payer's return lands, the
    // recipient's cannot be sent.
    let high_fee = reserve + 1;
    ledger.change_transfer_fee(high_fee);
    let result = cancel(&escrow, payer(), deal.id);

    assert!(matches!(result, CancelDealResult::Err(_)), "{result:?}");
    let half_done = get_deal(&escrow, deal.id);
    assert_eq!(half_done.status, DealStatus::Created);
    assert_eq!(
        half_done
            .pending_payout
            .as_ref()
            .map(|p| p.target_status.clone()),
        Some(DealStatus::Cancelled)
    );
    let payer_refund = AMOUNT + reserve - high_fee;
    assert_eq!(
        ledger.balance_of_owner(payer()) - payer_before,
        payer_refund
    );
    assert_eq!(ledger.balance_of_owner(recipient()), recipient_before);

    // A reject cannot finish a cancel stopped halfway.
    let other = reject(&escrow, recipient(), deal.id);
    assert!(
        matches!(
            other,
            RejectDealResult::Err(EscrowError::InvalidState { .. })
        ),
        "{other:?}"
    );

    // Once the fee allows it, the retry sends the recipient's return
    // only.
    ledger.change_transfer_fee(old_fee);
    let result = cancel(&escrow, recipient(), deal.id);

    assert!(matches!(result, CancelDealResult::Ok(_)), "{result:?}");
    let cancelled = get_deal(&escrow, deal.id);
    assert_eq!(cancelled.status, DealStatus::Cancelled);
    assert_eq!(cancelled.pending_payout, None);
    assert_eq!(cancelled.pending_transfer, None);
    assert_eq!(
        ledger.balance_of_owner(payer()) - payer_before,
        payer_refund
    );
    assert_eq!(
        ledger.balance_of_owner(recipient()) - recipient_before,
        reserve - old_fee
    );
    assert_eq!(ledger.balance_of(deal_account(&escrow, &deal)), 0);

    // Cancelling the cancelled deal again moves nothing.
    let again = cancel(&escrow, payer(), deal.id);

    assert!(matches!(again, CancelDealResult::Ok(_)), "{again:?}");
    let still = get_deal(&escrow, deal.id);
    assert_eq!(still.status, DealStatus::Cancelled);
    assert_eq!(still.updated_at_ns, cancelled.updated_at_ns);
    assert_eq!(
        ledger.balance_of_owner(payer()) - payer_before,
        payer_refund
    );
    assert_eq!(
        ledger.balance_of_owner(recipient()) - recipient_before,
        reserve - old_fee
    );
}

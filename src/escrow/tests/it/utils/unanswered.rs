//! Stands in for a transfer of the escrow that landed on the ledger but
//! whose reply was lost.
//!
//! The ledger must run on a subnet that executes before the escrow's
//! in each round (the NNS subnet): a transfer the escrow sends then
//! reaches the ledger one round later, so the ledger can be stopped
//! between the escrow recording the transfer and the ledger receiving
//! it. The test then lands the recorded transaction itself, as the
//! escrow canister, before the escrow's own retry.

use core::time::Duration;

use candid::Principal;
use escrow::{
    api::deals::results::DealView,
    ledger::TransferKey,
    types::ledger_types::{Account as EscrowAccount, PendingTransfer},
};
use pocket_ic::PocketIc;

use crate::utils::{
    icrc_ledger::{Account, IcrcLedger},
    pic_canister::{PicCanister, PicCanisterTrait},
};

fn account(account: &EscrowAccount) -> Account {
    Account {
        owner: account.owner,
        subaccount: account.subaccount.clone(),
    }
}

/// Lets `wait` pass, submits `method` and stops the ledger as soon as
/// `recorded_transfer` shows the escrow has recorded a transfer, so
/// that transfer reaches a stopped ledger and gets no answer the escrow
/// can rely on. Then starts the ledger again and returns the record.
/// When `wait` makes the housekeeping timer due, the timer may send the
/// leg first; it meets the same stopped ledger.
pub fn leave_unanswered(
    pic: &PocketIc,
    escrow: &PicCanister,
    ledger: &IcrcLedger,
    recorded_transfer: impl Fn() -> Option<PendingTransfer>,
    wait: Duration,
    (sender, method, arg): (Principal, &str, Vec<u8>),
) -> PendingTransfer {
    pic.advance_time(wait);
    let message = pic
        .submit_call(escrow.canister_id(), sender, method, arg)
        .expect("submit escrow call");
    let mut recorded = None;
    for _ in 0..200 {
        recorded = recorded_transfer();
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
        recorded_transfer().as_ref(),
        Some(&recorded),
        "the unanswered transfer stays recorded"
    );
    recorded
}

/// Lands the recorded transaction as the escrow itself would have:
/// the attempt went through and only its reply was lost.
pub fn land_as_escrow(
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

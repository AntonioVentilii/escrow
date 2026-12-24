//! A two-party deal nobody signed expires.

use core::time::Duration;

use escrow::types::deal::DealStatus;

use super::{process_expired, reclaim, setup_funded_3a_deal, short_expiry};
use crate::utils::{
    pic_canister::PicCanisterTrait,
    setup::{escrow_and_ledger, payer, recipient},
};

#[test]
fn reclaim_deal_auto_settles_bound_deal_when_both_silent_at_expiry() {
    let (pic, escrow, ledger) = escrow_and_ledger();
    let amount: u128 = 1_000_000_000;
    let lf = ledger.fee;
    let expires_at_ns = short_expiry(&pic);

    let deal = setup_funded_3a_deal(&pic, &escrow, &ledger, amount, expires_at_ns);
    let escrow_fee = deal.fees.escrow_fee;
    let dc_half = deal.fees.dispute_reserve_per_party;
    let subaccount = deal.escrow_subaccount.clone();

    pic.advance_time(Duration::from_mins(2));
    pic.tick();

    let payer_pre = ledger.balance_of_owner(payer());
    let recipient_pre = ledger.balance_of_owner(recipient());

    // Manual reclaim by the payer on a bound deal AFTER expiry now
    // routes through the expiry auto-tally dispatcher. With both
    // signatures `Empty`, the default expiry policy counts both as `Yes`,
    // tally is BothYes → settle to recipient. The payer does NOT
    // get a refund — this is the diagram's "silence = release"
    // behaviour, opposite to the legacy `reclaim → Refunded`.
    let settled = reclaim(&escrow, payer(), deal.id);
    assert_eq!(settled.status, DealStatus::Settled);

    // Recipient gets `amount − EF + DC/2 − LF`.
    assert_eq!(
        ledger.balance_of_owner(recipient()) - recipient_pre,
        amount - escrow_fee + dc_half - lf,
        "recipient nets amount − EF + DC/2 − LF on auto-YES settle at expiry",
    );
    // Payer gets back only their `DC/2 − LF` reserve.
    assert_eq!(
        ledger.balance_of_owner(payer()) - payer_pre,
        dc_half - lf,
        "payer recovers only DC/2 − LF on auto-YES settle at expiry",
    );
    // Subaccount retains exactly EF.
    assert_eq!(
        ledger.balance_of_subaccount(escrow.canister_id(), subaccount),
        escrow_fee,
        "subaccount retains exactly EF after auto-YES settle",
    );
}

#[test]
fn process_expired_deals_auto_settles_bound_deal_when_both_silent_at_expiry() {
    let (pic, escrow, ledger) = escrow_and_ledger();
    let amount: u128 = 1_000_000_000;
    let lf = ledger.fee;
    let expires_at_ns = short_expiry(&pic);

    let deal = setup_funded_3a_deal(&pic, &escrow, &ledger, amount, expires_at_ns);
    let escrow_fee = deal.fees.escrow_fee;
    let dc_half = deal.fees.dispute_reserve_per_party;
    let subaccount = deal.escrow_subaccount.clone();

    pic.advance_time(Duration::from_mins(2));
    pic.tick();

    let payer_pre = ledger.balance_of_owner(payer());
    let recipient_pre = ledger.balance_of_owner(recipient());

    let processed = process_expired(&escrow, payer(), 10);
    assert_eq!(processed, vec![deal.id]);

    // Same money flow as the manual reclaim path — both go through
    // `services::deals::resolve_expired`.
    assert_eq!(
        ledger.balance_of_owner(recipient()) - recipient_pre,
        amount - escrow_fee + dc_half - lf,
        "housekeeping sweep settles to recipient under auto-YES",
    );
    assert_eq!(
        ledger.balance_of_owner(payer()) - payer_pre,
        dc_half - lf,
        "payer recovers only DC/2 − LF on auto-YES settle",
    );
    assert_eq!(
        ledger.balance_of_subaccount(escrow.canister_id(), subaccount),
        escrow_fee,
        "subaccount retains exactly EF after auto-YES settle",
    );
}

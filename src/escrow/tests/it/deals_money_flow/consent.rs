//! The deposit of the counterparty.

use core::time::Duration;

use escrow::{
    api::deals::{
        errors::EscrowError,
        params::CancelDealArgs,
        results::{CancelDealResult, ConsentDealResult},
    },
    types::deal::{DealStatus, Signature},
};

use super::{
    consent, create_bound_deal_as, far_future, payer_create_approval, recipient_create_approval,
    short_expiry, sign, try_consent,
};
use crate::utils::{
    pic_canister::PicCanisterTrait,
    setup::{escrow_and_ledger, get_deal, payer, recipient},
};

#[test]
fn consent_deal_is_idempotent_for_already_consented_receiver() {
    let (pic, escrow, ledger) = escrow_and_ledger();
    let amount: u128 = 1_000_000_000;
    let lf = ledger.fee;

    // 3a setup: payer creates and deposits everything at create.
    ledger.approve(
        payer(),
        escrow.canister_id(),
        payer_create_approval(amount, lf),
    );
    let deal = create_bound_deal_as(&escrow, payer(), &ledger, amount, far_future(&pic));
    let dc_half = deal.fees.dispute_reserve_per_party;
    let subaccount_after_create =
        ledger.balance_of_subaccount(escrow.canister_id(), deal.escrow_subaccount.clone());
    assert_eq!(subaccount_after_create, amount + dc_half);

    // Approve generously: twice the DC/2 so a second pull WOULD
    // succeed at the ledger level if the canister tried.
    ledger.approve(recipient(), escrow.canister_id(), (dc_half + lf) * 2);

    let recipient_pre_consent = ledger.balance_of_owner(recipient());
    consent(&escrow, recipient(), deal.id);
    let recipient_after_first = ledger.balance_of_owner(recipient());
    let subaccount_after_first =
        ledger.balance_of_subaccount(escrow.canister_id(), deal.escrow_subaccount.clone());

    // First consent moved DC/2 + LF out of the receiver and DC/2
    // into the subaccount on top of the payer's existing
    // `amount + DC/2` deposit. Status auto-flipped to Funded.
    assert_eq!(recipient_pre_consent - recipient_after_first, dc_half + lf);
    assert_eq!(subaccount_after_first, amount + 2 * dc_half);

    // Second consent: should be a no-op (no ledger calls). The
    // idempotency guard inside `consent_deal` short-circuits when
    // `recipient_consent` is already `Accepted`, regardless of
    // whether the wallet still has a generous open allowance.
    consent(&escrow, recipient(), deal.id);
    let recipient_after_second = ledger.balance_of_owner(recipient());
    let subaccount_after_second =
        ledger.balance_of_subaccount(escrow.canister_id(), deal.escrow_subaccount);

    assert_eq!(
        recipient_after_second, recipient_after_first,
        "second consent must not pull another DC/2 from the receiver",
    );
    assert_eq!(
        subaccount_after_second, subaccount_after_first,
        "subaccount must not double-credit on a redundant consent",
    );
}

#[test]
fn a_payer_consenting_to_an_invoice_brings_the_amount() {
    let (pic, escrow, ledger) = escrow_and_ledger();
    let amount: u128 = 1_000_000_000;
    let lf = ledger.fee;
    let approval = recipient_create_approval(amount, lf);
    ledger.approve(recipient(), escrow.canister_id(), approval);
    let deal = create_bound_deal_as(&escrow, recipient(), &ledger, amount, far_future(&pic));
    let reserve = deal.fees.dispute_reserve_per_party;
    let held =
        || ledger.balance_of_subaccount(escrow.canister_id(), deal.escrow_subaccount.clone());

    // Enough for two pulls, so a second one would go through.
    ledger.approve(payer(), escrow.canister_id(), 2 * (amount + reserve + lf));
    let payer_before = ledger.balance_of_owner(payer());
    for _ in 0..2 {
        consent(&escrow, payer(), deal.id);
        assert_eq!(
            payer_before - ledger.balance_of_owner(payer()),
            amount + reserve + lf
        );
        assert_eq!(held(), amount + 2 * reserve);
    }

    let recipient_before = ledger.balance_of_owner(recipient());
    sign(&escrow, recipient(), deal.id, &Signature::Yes);
    let settled = sign(&escrow, payer(), deal.id, &Signature::Yes);
    assert_eq!(settled.status, DealStatus::Settled);
    assert_eq!(
        ledger.balance_of_owner(recipient()) - recipient_before,
        amount - deal.fees.escrow_fee + reserve - lf
    );
    assert_eq!(held(), deal.fees.escrow_fee);
}

#[test]
fn consent_deal_without_approval_returns_dispute_reserve_required() {
    let (pic, escrow, ledger) = escrow_and_ledger();
    let amount: u128 = 1_000_000_000;
    let lf = ledger.fee;

    // Payer pre-approves and creates a 3a deal: needed because
    // `consent_deal` requires the deal to exist.
    ledger.approve(
        payer(),
        escrow.canister_id(),
        payer_create_approval(amount, lf),
    );
    let deal = create_bound_deal_as(&escrow, payer(), &ledger, amount, far_future(&pic));

    // Receiver has balance (per the setup) but never approved the
    // escrow canister: `icrc2_transfer_from` rejects on missing
    // allowance, which we map to `DisputeReserveRequired`.
    let result = try_consent(&escrow, recipient(), deal.id);
    match result {
        ConsentDealResult::Err(EscrowError::DisputeReserveRequired) => {}
        other => panic!("expected DisputeReserveRequired, got {other:?}"),
    }
}

#[test]
fn consent_deal_after_expiry_is_rejected_and_pulls_nothing() {
    // A late consent used to fund an already expired deal: neither
    // party could sign or open a dispute any more, and the expiry
    // sweep settled it to the recipient on the default-YES rule.
    let (pic, escrow, ledger) = escrow_and_ledger();
    let amount: u128 = 1_000_000_000;
    let lf = ledger.fee;
    ledger.approve(
        payer(),
        escrow.canister_id(),
        payer_create_approval(amount, lf),
    );
    let deal = create_bound_deal_as(&escrow, payer(), &ledger, amount, short_expiry(&pic));
    ledger.approve(
        recipient(),
        escrow.canister_id(),
        deal.fees.dispute_reserve_per_party + lf,
    );
    pic.advance_time(Duration::from_mins(2));
    pic.tick();
    let recipient_before = ledger.balance_of_owner(recipient());

    let result = try_consent(&escrow, recipient(), deal.id);

    match result {
        ConsentDealResult::Err(EscrowError::Expired) => {}
        other => panic!("expected Expired, got {other:?}"),
    }
    assert_eq!(ledger.balance_of_owner(recipient()), recipient_before);
    assert_eq!(
        get_deal(&escrow, payer(), deal.id).status,
        DealStatus::Created
    );

    // The payer can still take the deposit back.
    let cancelled: CancelDealResult = escrow
        .update(
            payer(),
            "cancel_deal",
            (CancelDealArgs { deal_id: deal.id },),
        )
        .expect("cancel_deal call");
    assert!(
        matches!(cancelled, CancelDealResult::Ok(_)),
        "cancel_deal: {cancelled:?}"
    );
    assert_eq!(
        get_deal(&escrow, payer(), deal.id).status,
        DealStatus::Cancelled
    );
}

//! A funded deal ends by the signatures of its parties.

use core::time::Duration;

use candid::encode_one;
use escrow::{
    api::deals::{
        errors::EscrowError,
        params::{FundDealArgs, ReclaimDealArgs},
        results::{ReclaimDealResult, SignDealResult},
    },
    types::deal::{DealStatus, Signature},
};

use super::{
    accept, consent, create_bound_deal_as, far_future, payer_create_approval, process_expired,
    setup_funded_3a_deal, setup_with_ledger_on_another_subnet, short_expiry, sign,
    stop_ledger_between_transfers,
};
use crate::utils::{
    pic_canister::PicCanisterTrait,
    setup::{admin, claimer, escrow_and_ledger, get_deal, payer, recipient},
};

#[test]
fn accept_deal_3a_settles_with_two_sided_reserve_math() {
    let (pic, escrow, ledger) = escrow_and_ledger();
    let amount: u128 = 1_000_000_000;
    let lf = ledger.fee;
    let expires_at_ns = far_future(&pic);

    // Pre-approve everything the payer-creator owes at create
    // time: `amount + DC/2 + creation_fee + 2*LF` (two
    // `transfer_from`s (one to the deal subaccount, one to the
    // treasury) each burning 1 LF).
    ledger.approve(
        payer(),
        escrow.canister_id(),
        payer_create_approval(amount, lf),
    );

    let payer_balance_pre_create = ledger.balance_of_owner(payer());
    let deal = create_bound_deal_as(&escrow, payer(), &ledger, amount, expires_at_ns);
    let escrow_fee = deal.fees.escrow_fee;
    let creation_fee = deal.fees.creation_fee;
    let dc_half = deal.fees.dispute_reserve_per_party;
    let subaccount = deal.escrow_subaccount.clone();

    // Payer wallet debited `amount + DC/2 + creation_fee + 2*LF`
    // at create: two transfer_froms (one to deal subaccount, one
    // to treasury), each burning 1 LF.
    assert_eq!(
        payer_balance_pre_create - ledger.balance_of_owner(payer()),
        amount + dc_half + creation_fee + 2 * lf,
        "payer wallet debited amount + DC/2 + creation_fee + 2*LF on create",
    );
    assert_eq!(
        ledger.balance_of_subaccount(escrow.canister_id(), subaccount.clone()),
        amount + dc_half,
        "subaccount holds amount + DC/2 after payer's create-time deposit",
    );
    assert_eq!(deal.status, DealStatus::Created);

    // Recipient consent now ALSO pulls their DC/2 + auto-flips status.
    ledger.approve(recipient(), escrow.canister_id(), dc_half + lf);
    let recipient_balance_pre_consent = ledger.balance_of_owner(recipient());
    consent(&escrow, recipient(), deal.id);
    assert_eq!(
        recipient_balance_pre_consent - ledger.balance_of_owner(recipient()),
        dc_half + lf,
        "recipient wallet debited DC/2 + LF on consent",
    );
    assert_eq!(
        ledger.balance_of_subaccount(escrow.canister_id(), subaccount.clone()),
        amount + 2 * dc_half,
        "subaccount holds amount + DC after both parties deposited",
    );

    let recipient_pre = ledger.balance_of_owner(recipient());
    let payer_pre = ledger.balance_of_owner(payer());

    // Two-signature tally: recipient's accept_deal records Yes;
    // payer's sign_yes makes both Yes → Settled.
    let after_recipient_sign = accept(&escrow, recipient(), deal.id);
    assert_eq!(
        after_recipient_sign.status,
        DealStatus::Funded,
        "deal stays Funded until both parties sign Yes",
    );
    assert_eq!(after_recipient_sign.recipient_signature, Signature::Yes);
    assert_eq!(after_recipient_sign.payer_signature, Signature::Empty);

    let settled = sign(&escrow, payer(), deal.id, &Signature::Yes);
    assert_eq!(settled.status, DealStatus::Settled);

    // Recipient gets `amount − EF + DC/2 − LF`.
    assert_eq!(
        ledger.balance_of_owner(recipient()) - recipient_pre,
        amount - escrow_fee + dc_half - lf,
        "recipient nets amount − EF + DC/2 − LF on settle",
    );
    // Payer gets their `DC/2 − LF` reserve refund.
    assert_eq!(
        ledger.balance_of_owner(payer()) - payer_pre,
        dc_half - lf,
        "payer recovers DC/2 − LF on settle",
    );
    assert_eq!(
        ledger.balance_of_subaccount(escrow.canister_id(), subaccount),
        escrow_fee,
        "subaccount retains exactly EF after settle",
    );
}

#[test]
fn settlement_stopped_after_the_first_transfer_finishes_on_retry() {
    let (pic, escrow, ledger) = setup_with_ledger_on_another_subnet();
    let amount: u128 = 1_000_000_000;
    let lf = ledger.fee;
    let deal = setup_funded_3a_deal(&pic, &escrow, &ledger, amount, far_future(&pic));
    let dc_half = deal.fees.dispute_reserve_per_party;
    let escrow_fee = deal.fees.escrow_fee;
    let subaccount = deal.escrow_subaccount.clone();
    accept(&escrow, recipient(), deal.id);

    let recipient_pre = ledger.balance_of_owner(recipient());
    let payer_pre = ledger.balance_of_owner(payer());
    let recipient_paid = recipient_pre + amount - escrow_fee + dc_half - lf;

    // The payer's Yes starts the settlement. The ledger stops right
    // after the recipient's transfer, so the payer's reserve refund
    // fails.
    let message = pic
        .submit_call(
            escrow.canister_id(),
            payer(),
            "sign_yes",
            encode_one(FundDealArgs { deal_id: deal.id }).expect("encode"),
        )
        .expect("submit sign_yes");
    let stopped: SignDealResult = stop_ledger_between_transfers(&pic, &ledger, message, || {
        ledger.balance_of_owner(recipient()) == recipient_paid
    });
    assert!(matches!(stopped, SignDealResult::Err(_)), "{stopped:?}");

    let half_paid = get_deal(&escrow, payer(), deal.id);
    assert_eq!(half_paid.status, DealStatus::Funded);
    assert_eq!(
        half_paid.pending_payout.as_ref().map(|p| &p.target_status),
        Some(&DealStatus::Settled)
    );

    // The payer cannot turn the half-paid settlement into a dispute.
    let flipped: SignDealResult = escrow
        .update(payer(), "sign_no", (FundDealArgs { deal_id: deal.id },))
        .expect("sign_no call");
    assert!(
        matches!(
            flipped,
            SignDealResult::Err(EscrowError::InvalidState { .. })
        ),
        "{flipped:?}"
    );

    // Only a party may push it to the end: the answer is the full deal.
    let stranger: ReclaimDealResult = escrow
        .update(
            claimer(),
            "reclaim_deal",
            (ReclaimDealArgs { deal_id: deal.id },),
        )
        .expect("reclaim_deal call");
    assert!(
        matches!(stranger, ReclaimDealResult::Err(EscrowError::NotAuthorised)),
        "{stranger:?}"
    );

    // Any retry finishes the same payout without paying the recipient
    // again; a second retry moves nothing.
    for _ in 0..2 {
        let settled = accept(&escrow, recipient(), deal.id);
        assert_eq!(settled.status, DealStatus::Settled);
        assert_eq!(settled.pending_payout, None);
        assert_eq!(ledger.balance_of_owner(recipient()), recipient_paid);
        assert_eq!(ledger.balance_of_owner(payer()) - payer_pre, dc_half - lf);
        assert_eq!(
            ledger.balance_of_subaccount(escrow.canister_id(), subaccount.clone()),
            escrow_fee
        );
    }
}

#[test]
fn abort_stopped_after_the_first_transfer_finishes_from_the_expiry_sweep() {
    let (pic, escrow, ledger) = setup_with_ledger_on_another_subnet();
    let amount: u128 = 1_000_000_000;
    let lf = ledger.fee;
    let deal = setup_funded_3a_deal(&pic, &escrow, &ledger, amount, short_expiry(&pic));
    let dc_half = deal.fees.dispute_reserve_per_party;
    let escrow_fee = deal.fees.escrow_fee;
    let subaccount = deal.escrow_subaccount.clone();
    sign(&escrow, payer(), deal.id, &Signature::No);

    let payer_pre = ledger.balance_of_owner(payer());
    let recipient_pre = ledger.balance_of_owner(recipient());
    let payer_refunded = payer_pre + amount - escrow_fee + dc_half - lf;

    // The recipient's No aborts the deal. The ledger stops right after
    // the payer's refund, so the recipient's reserve refund fails.
    let message = pic
        .submit_call(
            escrow.canister_id(),
            recipient(),
            "sign_no",
            encode_one(FundDealArgs { deal_id: deal.id }).expect("encode"),
        )
        .expect("submit sign_no");
    let stopped: SignDealResult = stop_ledger_between_transfers(&pic, &ledger, message, || {
        ledger.balance_of_owner(payer()) == payer_refunded
    });
    assert!(matches!(stopped, SignDealResult::Err(_)), "{stopped:?}");

    let half_paid = get_deal(&escrow, payer(), deal.id);
    assert_eq!(half_paid.status, DealStatus::Funded);
    assert_eq!(
        half_paid.pending_payout.as_ref().map(|p| &p.target_status),
        Some(&DealStatus::Aborted)
    );

    // The payer cannot turn the half-paid refund into a settlement.
    let flipped: SignDealResult = escrow
        .update(payer(), "sign_yes", (FundDealArgs { deal_id: deal.id },))
        .expect("sign_yes call");
    assert!(
        matches!(
            flipped,
            SignDealResult::Err(EscrowError::InvalidState { .. })
        ),
        "{flipped:?}"
    );

    // After expiry the sweep finishes the recorded refund, once.
    pic.advance_time(Duration::from_mins(2));
    pic.tick();
    for _ in 0..2 {
        process_expired(&escrow, admin(), 50);
        let aborted = get_deal(&escrow, payer(), deal.id);
        assert_eq!(aborted.status, DealStatus::Aborted);
        assert_eq!(aborted.pending_payout, None);
        assert_eq!(ledger.balance_of_owner(payer()), payer_refunded);
        assert_eq!(
            ledger.balance_of_owner(recipient()) - recipient_pre,
            dc_half - lf
        );
        assert_eq!(
            ledger.balance_of_subaccount(escrow.canister_id(), subaccount.clone()),
            escrow_fee
        );
    }
}

#[test]
fn a_refund_is_dated_when_its_last_transfer_lands() {
    let (pic, escrow, ledger) = setup_with_ledger_on_another_subnet();
    let amount: u128 = 1_000_000_000;
    let deal = setup_funded_3a_deal(&pic, &escrow, &ledger, amount, far_future(&pic));
    sign(&escrow, payer(), deal.id, &Signature::No);

    let payer_pre = ledger.balance_of_owner(payer());
    let message = pic
        .submit_call(
            escrow.canister_id(),
            recipient(),
            "sign_no",
            encode_one(FundDealArgs { deal_id: deal.id }).expect("encode"),
        )
        .expect("submit sign_no");
    for _ in 0..200 {
        if ledger.balance_of_owner(payer()) > payer_pre {
            break;
        }
        pic.tick();
    }
    assert!(
        ledger.balance_of_owner(payer()) > payer_pre,
        "the payer's refund never landed"
    );
    assert_eq!(
        get_deal(&escrow, payer(), deal.id).status,
        DealStatus::Funded,
        "the recipient's reserve is still on its way"
    );

    pic.advance_time(Duration::from_mins(2));
    let after_the_first_transfer = pic.get_time().as_nanos_since_unix_epoch();
    pic.await_call(message).expect("escrow reply");

    let aborted = get_deal(&escrow, payer(), deal.id);
    assert_eq!(aborted.status, DealStatus::Aborted);
    assert!(aborted.refunded_at_ns >= Some(after_the_first_transfer));
}

#[test]
fn sign_both_no_aborts_with_refund_money_flow() {
    let (pic, escrow, ledger) = escrow_and_ledger();
    let amount: u128 = 1_000_000_000;
    let lf = ledger.fee;

    let deal = setup_funded_3a_deal(&pic, &escrow, &ledger, amount, far_future(&pic));
    let escrow_fee = deal.fees.escrow_fee;
    let dc_half = deal.fees.dispute_reserve_per_party;
    let subaccount = deal.escrow_subaccount.clone();

    let payer_pre = ledger.balance_of_owner(payer());
    let recipient_pre = ledger.balance_of_owner(recipient());

    // Both parties explicitly sign `No` → BothNo tally → Aborted.
    // Fee math is identical to `Refunded` (project constraint: no
    // fee logic changes for the new terminal). Payer recovers
    // `amount − EF + DC/2 − LF`, recipient recovers `DC/2 − LF`,
    // subaccount retains EF.
    let after_payer = sign(&escrow, payer(), deal.id, &Signature::No);
    assert_eq!(after_payer.status, DealStatus::Funded);
    assert_eq!(after_payer.payer_signature, Signature::No);

    let aborted = sign(&escrow, recipient(), deal.id, &Signature::No);
    assert_eq!(
        aborted.status,
        DealStatus::Aborted,
        "BothNo tally aborts the deal (new terminal status)",
    );

    assert_eq!(
        ledger.balance_of_owner(payer()) - payer_pre,
        amount - escrow_fee + dc_half - lf,
        "payer recovers amount − EF + DC/2 − LF on Aborted (mirrors Refunded)",
    );
    assert_eq!(
        ledger.balance_of_owner(recipient()) - recipient_pre,
        dc_half - lf,
        "recipient recovers DC/2 − LF on Aborted",
    );
    assert_eq!(
        ledger.balance_of_subaccount(escrow.canister_id(), subaccount),
        escrow_fee,
        "subaccount retains exactly EF after Aborted",
    );
}

#[test]
fn signatures_that_differ_wait_for_arbitrators() {
    let (pic, escrow, ledger) = escrow_and_ledger();
    let amount: u128 = 1_000_000_000;

    let deal = setup_funded_3a_deal(&pic, &escrow, &ledger, amount, far_future(&pic));

    // Recipient signs Yes; deal stays Funded (Pending tally).
    let after_recipient = sign(&escrow, recipient(), deal.id, &Signature::Yes);
    assert_eq!(after_recipient.status, DealStatus::Funded);

    // Payer signs No → Mixed tally → auto-open dispute. The deal
    // would land in `Disputed` if the eligible-arbitrator pool is
    // non-empty; with no arbitrators registered in this test
    // setup, the auto-open returns `InsufficientArbitrators` and
    // the deal stays `Funded` with both signatures recorded:
    // the caller can retry by signing again or registering
    // arbitrators and calling `open_dispute` explicitly.
    let result: SignDealResult = escrow
        .update(payer(), "sign_no", (FundDealArgs { deal_id: deal.id },))
        .expect("sign_no call");
    match result {
        SignDealResult::Err(EscrowError::InsufficientArbitrators { need, have }) => {
            assert!(have < need, "want < need, got need={need} have={have}");
            // Signature was still recorded under Phase 1 of sign().
            let view = get_deal(&escrow, payer(), deal.id);
            assert_eq!(view.payer_signature, Signature::No);
            assert_eq!(view.recipient_signature, Signature::Yes);
            assert_eq!(view.status, DealStatus::Funded);
        }
        other => panic!(
            "expected InsufficientArbitrators (no arbitrators registered in this test); got {other:?}"
        ),
    }
}

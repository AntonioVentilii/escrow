//! Creating a deal, and cancelling or rejecting it before it is funded.

use candid::{decode_one, encode_one, Nat};
use escrow::{
    api::deals::{
        errors::EscrowError,
        params::CreateDealArgs,
        results::{CreateDealResult, GetDealResult},
    },
    ledger::TransferKey,
    types::{
        asset::Asset,
        deal::{Consent, DealStatus},
        ledger_types::TransferLeg,
    },
};

use super::{
    cancel, create_bound_deal_as, far_future, payer_create_approval, recipient_create_approval,
    reject, setup_with_ledger_on_another_subnet, stop_ledger_between_transfers,
    try_create_bound_deal_as,
};
use crate::{
    ledger_dedup,
    utils::{
        icrc_ledger::Account,
        pic_canister::{PicCanister, PicCanisterTrait},
        setup::{bound_deal_args, escrow_and_ledger, get_deal, payer, recipient, CREATION_FEE},
    },
};

#[test]
fn create_deal_3b_receiver_creator_deposits_reserve_atomically() {
    let (pic, escrow, ledger) = escrow_and_ledger();
    let amount: u128 = 1_000_000_000;
    let lf = ledger.fee;

    // Receiver pre-approves DC/2 + creation_fee + 2*LF for the two
    // `transfer_from`s (one to deal subaccount, one to treasury).
    ledger.approve(
        recipient(),
        escrow.canister_id(),
        recipient_create_approval(amount, lf),
    );

    let recipient_pre = ledger.balance_of_owner(recipient());
    let deal = create_bound_deal_as(&escrow, recipient(), &ledger, amount, far_future(&pic));
    let dc_half = deal.fees.dispute_reserve_per_party;
    let creation_fee = deal.fees.creation_fee;
    let subaccount = deal.escrow_subaccount.clone();

    assert_eq!(
        recipient_pre - ledger.balance_of_owner(recipient()),
        dc_half + creation_fee + 2 * lf,
        "receiver-creator wallet debited DC/2 + creation_fee + 2*LF on create",
    );
    assert_eq!(
        ledger.balance_of_subaccount(escrow.canister_id(), subaccount),
        dc_half,
        "subaccount holds receiver's DC/2 immediately after create",
    );
    // Receiver's consent was auto-set to Accepted by resolve_parties.
    // Deal is `Created`, waiting for the payer to consent.
    assert_eq!(deal.status, DealStatus::Created);
}

#[test]
fn create_deal_3b_naming_only_the_payer_pays_the_creation_fee() {
    // A recipient-creator usually names only the payer and lets
    // `resolve_parties` bind itself as recipient. The deal is bound,
    // so it pays the creation fee like any other bound deal.
    let (pic, escrow, ledger) = escrow_and_ledger();
    let amount: u128 = 1_000_000_000;
    let lf = ledger.fee;
    ledger.approve(
        recipient(),
        escrow.canister_id(),
        recipient_create_approval(amount, lf),
    );
    let recipient_pre = ledger.balance_of_owner(recipient());
    let args = CreateDealArgs {
        amount,
        asset: Asset::Icrc(ledger.principal()),
        expires_at_ns: far_future(&pic),
        payer: Some(payer()),
        recipient: None,
        title: None,
        note: None,
        panel_size: None,
        expiry_policy: None,
    };

    let result: CreateDealResult = escrow
        .update(recipient(), "create_deal", (args,))
        .expect("create_deal call");

    let CreateDealResult::Ok(deal) = result else {
        panic!("create_deal: {result:?}");
    };
    assert_eq!(deal.recipient, Some(recipient()));
    assert_eq!(deal.fees.creation_fee, CREATION_FEE);
    assert_eq!(
        recipient_pre - ledger.balance_of_owner(recipient()),
        deal.fees.dispute_reserve_per_party + CREATION_FEE + 2 * lf,
    );
}

#[test]
fn create_deal_3b_returns_dispute_reserve_required_without_approval() {
    let (pic, escrow, ledger) = escrow_and_ledger();
    // Recipient does NOT approve. create_deal should fail and, since
    // no money moved, leave no deal behind.
    let result = try_create_bound_deal_as(
        &escrow,
        recipient(),
        &ledger,
        1_000_000_000,
        far_future(&pic),
    );
    match result {
        CreateDealResult::Err(EscrowError::DisputeReserveRequired) => {}
        other => panic!("expected DisputeReserveRequired, got {other:?}"),
    }
    assert_no_deal_stored(&escrow);
}

#[test]
fn create_deal_3a_returns_dispute_reserve_required_without_approval() {
    let (pic, escrow, ledger) = escrow_and_ledger();
    // Symmetric coverage: payer-creator must also pre-approve at
    // create time. Without an approval the create call fails and
    // leaves no deal behind.
    let result =
        try_create_bound_deal_as(&escrow, payer(), &ledger, 1_000_000_000, far_future(&pic));
    match result {
        CreateDealResult::Err(EscrowError::DisputeReserveRequired) => {}
        other => panic!("expected DisputeReserveRequired, got {other:?}"),
    }
    assert_no_deal_stored(&escrow);
}

#[test]
fn create_deal_refunds_the_reserve_and_keeps_the_deal_when_the_creation_fee_fails() {
    let (pic, escrow, ledger) = escrow_and_ledger();
    let lf = ledger.fee;
    let amount: u128 = 1_000_000_000;
    // Under the default 5% arbitration fee the reserve is `amount / 40`.
    // Approving only the reserve pull leaves nothing for the creation fee.
    let reserve = amount / 40;
    ledger.approve(recipient(), escrow.canister_id(), reserve + lf);
    let recipient_before = ledger.balance_of_owner(recipient());

    let result = try_create_bound_deal_as(&escrow, recipient(), &ledger, amount, far_future(&pic));

    match result {
        CreateDealResult::Err(EscrowError::CreationFeeRequired) => {}
        other => panic!("expected CreationFeeRequired, got {other:?}"),
    }
    let deal = get_deal(&escrow, recipient(), 1);
    assert_eq!(deal.status, DealStatus::Cancelled);
    assert_eq!(
        recipient_before - ledger.balance_of_owner(recipient()),
        2 * lf,
        "the reserve comes back minus the pull and refund ledger fees"
    );
    assert_eq!(
        ledger.balance_of_subaccount(escrow.canister_id(), deal.escrow_subaccount.clone()),
        0
    );

    // The deposit already came back: cancelling again moves nothing.
    let recipient_after = ledger.balance_of_owner(recipient());
    let again = cancel(&escrow, recipient(), deal.id);
    assert_eq!(again.status, DealStatus::Cancelled);
    assert_eq!(ledger.balance_of_owner(recipient()), recipient_after);
}

#[test]
fn cancel_returns_the_reserve_when_the_creation_fee_and_its_refund_both_fail() {
    let (pic, escrow, ledger) = setup_with_ledger_on_another_subnet();
    let lf = ledger.fee;
    let amount: u128 = 1_000_000_000;
    let reserve = amount / 40;
    ledger.approve(recipient(), escrow.canister_id(), reserve + lf);
    let recipient_before = ledger.balance_of_owner(recipient());

    // The ledger stops right after the reserve reaches the deal, so the
    // creation fee pull, the fee query and the refund all fail.
    let message = pic
        .submit_call(
            escrow.canister_id(),
            recipient(),
            "create_deal",
            encode_one(bound_deal_args(&ledger, amount, far_future(&pic))).expect("encode"),
        )
        .expect("submit create_deal");
    let created: CreateDealResult = stop_ledger_between_transfers(&pic, &ledger, message, || {
        ledger.balance_of_owner(recipient()) == recipient_before - reserve - lf
    });
    assert!(
        matches!(
            created,
            CreateDealResult::Err(EscrowError::CreationFeeRequired)
        ),
        "{created:?}"
    );

    let deal = get_deal(&escrow, recipient(), 1);
    assert_eq!(deal.status, DealStatus::Cancelled);
    let subaccount = deal.escrow_subaccount.clone();
    assert_eq!(
        ledger.balance_of_subaccount(escrow.canister_id(), subaccount.clone()),
        reserve,
        "the reserve is still in the deal subaccount"
    );

    // Cancelling the cancelled deal sends the reserve back, once.
    for _ in 0..2 {
        let cancelled = cancel(&escrow, recipient(), deal.id);
        assert_eq!(cancelled.status, DealStatus::Cancelled);
        assert!(cancelled.refunded_at_ns.is_some());
        assert_eq!(
            recipient_before - ledger.balance_of_owner(recipient()),
            2 * lf,
            "the reserve comes back minus the pull and refund ledger fees"
        );
        assert_eq!(
            ledger.balance_of_subaccount(escrow.canister_id(), subaccount.clone()),
            0
        );
    }
}

#[test]
fn cancel_returns_a_create_deposit_whose_reply_was_lost() {
    let (pic, escrow, ledger) = ledger_dedup::setup();
    let lf = ledger.fee;
    let amount: u128 = 1_000_000_000;
    let deposit = amount + amount / 40;
    ledger.approve(
        payer(),
        escrow.canister_id(),
        payer_create_approval(amount, lf),
    );

    // The deal appears when its deposit is sent; the ledger stops before
    // the deposit reaches it.
    let message = pic
        .submit_call(
            escrow.canister_id(),
            payer(),
            "create_deal",
            encode_one(bound_deal_args(&ledger, amount, far_future(&pic))).expect("encode"),
        )
        .expect("submit create_deal");
    let exists = || {
        let deal: GetDealResult = escrow
            .query(payer(), "get_deal", (1_u64,))
            .expect("get_deal call");
        matches!(deal, GetDealResult::Ok(_))
    };
    for _ in 0..200 {
        if exists() {
            break;
        }
        pic.tick();
    }
    ledger.stop();
    let reply = pic.await_call(message).expect("escrow reply");
    let created: CreateDealResult = decode_one(&reply).expect("decode");
    ledger.start();
    assert!(
        matches!(
            created,
            CreateDealResult::Err(EscrowError::DisputeReserveRequired)
        ),
        "{created:?}"
    );
    let deal = get_deal(&escrow, payer(), 1);
    assert_eq!(deal.status, DealStatus::Cancelled);

    // The transfer had gone through, and only its reply was lost.
    let before = ledger.balance_of_owner(payer());
    let now_ns = pic.get_time().as_nanos_since_unix_epoch();
    ledger
        .transfer_from_as(
            escrow.canister_id(),
            Account::for_owner(payer()),
            Account {
                owner: escrow.canister_id(),
                subaccount: Some(deal.escrow_subaccount),
            },
            deposit,
            TransferKey::for_deal(1, TransferLeg::CreatorDeposit, now_ns).memo,
            now_ns,
        )
        .expect("the deposit lands");

    for _ in 0..2 {
        cancel(&escrow, payer(), 1);
        assert_eq!(
            before - ledger.balance_of_owner(payer()),
            2 * lf,
            "the deposit comes back once, minus the two ledger fees"
        );
    }
}

#[test]
fn cancel_never_sends_an_unrecorded_counterparty_deposit_to_the_creator() {
    let (pic, escrow, ledger) = escrow_and_ledger();
    let lf = ledger.fee;
    let amount: u128 = 1_000_000_000;
    ledger.approve(
        payer(),
        escrow.canister_id(),
        payer_create_approval(amount, lf),
    );
    let deal = create_bound_deal_as(&escrow, payer(), &ledger, amount, far_future(&pic));
    let reserve = deal.fees.dispute_reserve_per_party;
    let subaccount = deal.escrow_subaccount.clone();

    // The recipient's consent pull landed but its reply was lost: the
    // reserve is in the deal subaccount while the consent is still
    // `Pending`.
    ledger.transfer(
        recipient(),
        Account {
            owner: escrow.canister_id(),
            subaccount: Some(subaccount.clone()),
        },
        reserve,
    );
    assert_eq!(
        get_deal(&escrow, payer(), deal.id).status,
        DealStatus::Created
    );

    // The cancel refunds only the payer's own deposit.
    let payer_before = ledger.balance_of_owner(payer());
    let cancelled = cancel(&escrow, payer(), deal.id);
    assert_eq!(cancelled.status, DealStatus::Cancelled);
    let payer_refunded = payer_before + amount + reserve - lf;
    assert_eq!(ledger.balance_of_owner(payer()), payer_refunded);

    // Retries by either party leave the recipient's reserve where it
    // is: nothing on the deal says it is the payer's.
    let recipient_before = ledger.balance_of_owner(recipient());
    for caller in [payer(), recipient(), payer()] {
        let again = cancel(&escrow, caller, deal.id);
        assert_eq!(again.status, DealStatus::Cancelled);
        assert_eq!(ledger.balance_of_owner(payer()), payer_refunded);
        assert_eq!(ledger.balance_of_owner(recipient()), recipient_before);
        assert_eq!(
            ledger.balance_of_subaccount(escrow.canister_id(), subaccount.clone()),
            reserve
        );
    }
}

#[test]
fn failed_creates_do_not_grow_the_state() {
    let (pic, escrow, ledger) = escrow_and_ledger();
    for _ in 0..3 {
        let result =
            try_create_bound_deal_as(&escrow, payer(), &ledger, 1_000_000_000, far_future(&pic));
        assert!(
            matches!(
                result,
                CreateDealResult::Err(EscrowError::DisputeReserveRequired)
            ),
            "create_deal: {result:?}"
        );
    }
    assert_no_deal_stored(&escrow);

    ledger.approve(
        payer(),
        escrow.canister_id(),
        payer_create_approval(1_000_000_000, ledger.fee),
    );
    let deal = create_bound_deal_as(&escrow, payer(), &ledger, 1_000_000_000, far_future(&pic));
    assert_eq!(deal.status, DealStatus::Created);
}

/// After a create that moved no money, the canister holds no deal:
/// it is neither readable nor counted as an ICRC-7 token.
fn assert_no_deal_stored(escrow: &PicCanister) {
    let result: GetDealResult = escrow
        .query(payer(), "get_deal", (1_u64,))
        .expect("get_deal call");
    assert!(
        matches!(result, GetDealResult::Err(EscrowError::NotFound)),
        "get_deal: {result:?}"
    );
    let supply: Nat = escrow
        .query(payer(), "icrc7_total_supply", ())
        .expect("icrc7_total_supply call");
    assert_eq!(supply, Nat::from(0_u32));
}

#[test]
fn reject_before_the_recipient_consents_refunds_the_payer_minus_the_ledger_fee() {
    let (pic, escrow, ledger) = escrow_and_ledger();
    let amount: u128 = 1_000_000_000;
    let lf = ledger.fee;

    ledger.approve(
        payer(),
        escrow.canister_id(),
        payer_create_approval(amount, lf),
    );
    let deal = create_bound_deal_as(&escrow, payer(), &ledger, amount, far_future(&pic));
    let dc_half = deal.fees.dispute_reserve_per_party;
    let subaccount = deal.escrow_subaccount.clone();
    assert_eq!(deal.status, DealStatus::Created);

    let payer_pre = ledger.balance_of_owner(payer());

    // Recipient rejects WITHOUT consenting. Subaccount holds the
    // payer's `amount + DC/2`; the rejection refunds it back to the
    // payer minus one outgoing ledger fee. The operator does NOT
    // take `escrow_fee` (pre-funding terminal). `creation_fee` is
    // already in the treasury subaccount and stays there.
    let rejected = reject(&escrow, recipient(), deal.id);
    assert_eq!(rejected.status, DealStatus::Rejected);
    assert_eq!(
        rejected.recipient_consent,
        Consent::Rejected,
        "the reply shows the rejection it stored"
    );

    assert_eq!(
        ledger.balance_of_owner(payer()) - payer_pre,
        amount + dc_half - lf,
        "payer recovers amount + DC/2 − LF when recipient rejects pre-consent",
    );
    assert_eq!(
        ledger.balance_of_subaccount(escrow.canister_id(), subaccount),
        0,
        "subaccount empty after reject (no EF on pre-funding terminal)",
    );
}

#[test]
fn reject_by_payer_3b_refunds_recipient_deposit() {
    // Symmetric coverage for 3b: recipient creates and deposits
    // their `DC/2 + creation_fee` at create. Payer then rejects
    // BEFORE consenting. The recipient's `DC/2` deposit refunds
    // minus one outgoing LF. creation_fee stays in treasury.
    let (pic, escrow, ledger) = escrow_and_ledger();
    let amount: u128 = 1_000_000_000;
    let lf = ledger.fee;

    ledger.approve(
        recipient(),
        escrow.canister_id(),
        recipient_create_approval(amount, lf),
    );
    let deal = create_bound_deal_as(&escrow, recipient(), &ledger, amount, far_future(&pic));
    let dc_half = deal.fees.dispute_reserve_per_party;
    let subaccount = deal.escrow_subaccount.clone();

    let recipient_pre = ledger.balance_of_owner(recipient());

    let rejected = reject(&escrow, payer(), deal.id);
    assert_eq!(rejected.status, DealStatus::Rejected);
    assert_eq!(rejected.payer_consent, Consent::Rejected);

    assert_eq!(
        ledger.balance_of_owner(recipient()) - recipient_pre,
        dc_half - lf,
        "recipient-creator recovers DC/2 − LF when payer rejects (no EF confiscation)",
    );
    assert_eq!(
        ledger.balance_of_subaccount(escrow.canister_id(), subaccount),
        0,
        "subaccount empty after cross-party reject (creation_fee already in treasury)",
    );
}

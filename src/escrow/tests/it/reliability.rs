//! Integration tests for the reliability checks `create_deal` applies:
//! a principal without a score yet may have only a few open deals, and
//! history counts whichever side of a deal the principal was on.

use std::sync::Arc;

use candid::{decode_one, encode_one, Principal};
use escrow::{
    api::{
        deals::{
            errors::EscrowError,
            params::{AcceptDealArgs, CancelDealArgs, CreateDealArgs},
            results::{AcceptDealResult, CancelDealResult, CreateDealResult, DealView},
        },
        reliability::results::ReliabilityView,
    },
    types::{asset::Asset, deal::DealStatus},
};
use pocket_ic::PocketIc;

use crate::utils::{
    icrc_ledger::{IcrcLedger, IcrcLedgerBuilder},
    pic_canister::{PicCanister, PicCanisterBuilder, PicCanisterTrait},
};

const AMOUNT: u128 = 1_000_000_000;
/// `MAX_OPEN_DEALS_WITHOUT_HISTORY` in `services/reliability.rs`.
const NEW_PRINCIPAL_MAX_OPEN_DEALS: u32 = 3;
/// `MIN_CONCLUDED_DEALS` in `services/reliability.rs`.
const MIN_CONCLUDED_DEALS: u32 = 5;

fn creator() -> Principal {
    Principal::from_slice(&[1])
}

fn counterparty() -> Principal {
    Principal::from_slice(&[2])
}

fn claimer() -> Principal {
    Principal::from_slice(&[3])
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
        .with_initial_balance(creator(), 1_000_000_000_000)
        .with_initial_balance(claimer(), 1_000_000_000_000)
        .deploy_to(&pic);
    ledger.allow_in(&escrow, admin());
    ledger.approve(creator(), escrow.canister_id(), 100 * AMOUNT);
    ledger.approve(claimer(), escrow.canister_id(), 100 * AMOUNT);
    (pic, escrow, ledger)
}

fn deal_args(
    pic: &PocketIc,
    ledger: &IcrcLedger,
    caller: Principal,
    recipient: Option<Principal>,
) -> CreateDealArgs {
    CreateDealArgs {
        amount: AMOUNT,
        asset: Asset::Icrc(ledger.principal()),
        expires_at_ns: pic.get_time().as_nanos_since_unix_epoch() + 3_600_000_000_000,
        payer: Some(caller),
        recipient,
        title: None,
        note: None,
        panel_size: None,
        expiry_policy: None,
    }
}

/// Creates a deal from `caller` to the counterparty. It stays open
/// (`Created`) until the counterparty consents or a party cancels it.
fn try_create_bound_deal(
    pic: &PocketIc,
    escrow: &PicCanister,
    ledger: &IcrcLedger,
    caller: Principal,
) -> CreateDealResult {
    escrow
        .update(
            caller,
            "create_deal",
            (deal_args(pic, ledger, caller, Some(counterparty())),),
        )
        .expect("create_deal call")
}

fn create_bound_deal(
    pic: &PocketIc,
    escrow: &PicCanister,
    ledger: &IcrcLedger,
    caller: Principal,
) -> DealView {
    match try_create_bound_deal(pic, escrow, ledger, caller) {
        CreateDealResult::Ok(view) => *view,
        CreateDealResult::Err(e) => panic!("create_deal: {e:?}"),
    }
}

/// Settles one tip from the creator, claimed by the claimer: one
/// concluded deal for both, the claimer as recipient of a deal it did
/// not create.
fn settle_tip(pic: &PocketIc, escrow: &PicCanister, ledger: &IcrcLedger) {
    let result: CreateDealResult = escrow
        .update(
            creator(),
            "create_deal",
            (deal_args(pic, ledger, creator(), None),),
        )
        .expect("create_deal call");
    let CreateDealResult::Ok(tip) = result else {
        panic!("create tip: {result:?}");
    };
    let accepted: AcceptDealResult = escrow
        .update(
            claimer(),
            "accept_deal",
            (AcceptDealArgs {
                deal_id: tip.id,
                claim_code: tip.claim_code.clone(),
            },),
        )
        .expect("accept_deal call");
    let AcceptDealResult::Ok(view) = accepted else {
        panic!("accept tip: {accepted:?}");
    };
    assert_eq!(view.status, DealStatus::Settled);
}

fn reliability(escrow: &PicCanister, principal: Principal) -> ReliabilityView {
    escrow
        .query(admin(), "get_reliability", (principal,))
        .expect("get_reliability call")
}

#[test]
fn new_principal_refused_past_the_open_deal_cap() {
    let (pic, escrow, ledger) = setup();
    for _ in 0..NEW_PRINCIPAL_MAX_OPEN_DEALS {
        create_bound_deal(&pic, &escrow, &ledger, creator());
    }
    let balance_before = ledger.balance_of_owner(creator());

    let result = try_create_bound_deal(&pic, &escrow, &ledger, creator());

    assert!(
        matches!(
            result,
            CreateDealResult::Err(EscrowError::TooManyActiveDeals { max })
                if max == NEW_PRINCIPAL_MAX_OPEN_DEALS
        ),
        "expected TooManyActiveDeals, got {result:?}"
    );
    assert_eq!(
        ledger.balance_of_owner(creator()),
        balance_before,
        "a refused create must pull nothing"
    );
}

#[test]
fn new_principal_may_create_again_once_a_deal_closes() {
    let (pic, escrow, ledger) = setup();
    let first = create_bound_deal(&pic, &escrow, &ledger, creator());
    for _ in 1..NEW_PRINCIPAL_MAX_OPEN_DEALS {
        create_bound_deal(&pic, &escrow, &ledger, creator());
    }
    let cancelled: CancelDealResult = escrow
        .update(
            creator(),
            "cancel_deal",
            (CancelDealArgs { deal_id: first.id },),
        )
        .expect("cancel_deal call");
    assert!(
        matches!(cancelled, CancelDealResult::Ok(_)),
        "{cancelled:?}"
    );

    let result = try_create_bound_deal(&pic, &escrow, &ledger, creator());

    assert!(matches!(result, CreateDealResult::Ok(_)), "{result:?}");
}

#[test]
fn history_as_either_party_lifts_the_open_deal_cap() {
    let (pic, escrow, ledger) = setup();
    for _ in 0..MIN_CONCLUDED_DEALS {
        settle_tip(&pic, &escrow, &ledger);
    }

    // The claimer never created a deal: its history is all as recipient.
    for principal in [creator(), claimer()] {
        let view = reliability(&escrow, principal);
        assert_eq!(view.concluded, MIN_CONCLUDED_DEALS, "{principal}");
        assert_eq!(view.score, Some(100), "{principal}");
        for _ in 0..=NEW_PRINCIPAL_MAX_OPEN_DEALS {
            create_bound_deal(&pic, &escrow, &ledger, principal);
        }
    }
}

#[test]
fn concurrent_creates_cannot_pass_the_open_deal_cap_together() {
    let (pic, escrow, ledger) = setup();
    for _ in 1..NEW_PRINCIPAL_MAX_OPEN_DEALS {
        create_bound_deal(&pic, &escrow, &ledger, creator());
    }

    // One slot is left. Both calls pass the first check while the other
    // waits on the ledger; only one may take the slot.
    let submit = || {
        pic.submit_call(
            escrow.canister_id(),
            creator(),
            "create_deal",
            encode_one(deal_args(&pic, &ledger, creator(), Some(counterparty()))).expect("encode"),
        )
        .expect("submit create_deal")
    };
    let first = submit();
    let second = submit();
    let results: Vec<CreateDealResult> = [first, second]
        .into_iter()
        .map(|message| {
            decode_one(&pic.await_call(message).expect("create_deal reply")).expect("decode")
        })
        .collect();

    let created = results
        .iter()
        .filter(|r| matches!(r, CreateDealResult::Ok(_)))
        .count();
    assert_eq!(created, 1, "{results:?}");
    assert!(
        results.iter().any(|r| matches!(
            r,
            CreateDealResult::Err(EscrowError::TooManyActiveDeals { max })
                if *max == NEW_PRINCIPAL_MAX_OPEN_DEALS
        )),
        "{results:?}"
    );
}

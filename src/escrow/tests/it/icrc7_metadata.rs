//! Integration tests for what the open ICRC-7 queries reveal about a
//! deal: a caller that is not a party, the anonymous principal
//! included, sees only the public metadata keys, while the parties
//! still read the full deal through `get_deal`.

use std::sync::Arc;

use candid::{Nat, Principal};
use escrow::{
    api::deals::{
        errors::EscrowError,
        params::{AcceptDealArgs, CreateDealArgs},
        results::{
            AcceptDealResult, CreateDealResult, DealView, GetClaimableDealResult, GetDealResult,
        },
    },
    types::{asset::Asset, deal::DealStatus, icrc7::Value},
};
use pocket_ic::PocketIc;

use crate::utils::{
    icrc_ledger::{IcrcLedger, IcrcLedgerBuilder},
    pic_canister::{PicCanister, PicCanisterBuilder, PicCanisterTrait},
};

const AMOUNT: u128 = 1_000_000_000;
const TITLE: &str = "Rent for March";
const NOTE: &str = "Flat 4B, paid in advance";

const PUBLIC_KEYS: [&str; 6] = [
    "icrc7:name",
    "escrow:status",
    "escrow:asset_kind",
    "escrow:asset",
    "escrow:token_symbol",
    "escrow:token_ledger",
];

fn payer() -> Principal {
    Principal::from_slice(&[1])
}

fn claimer() -> Principal {
    Principal::from_slice(&[3])
}

fn stranger() -> Principal {
    Principal::from_slice(&[9])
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
        .with_initial_balance(payer(), 1_000_000_000_000)
        .deploy_to(&pic);
    ledger.allow_in(&escrow, admin());
    (pic, escrow, ledger)
}

fn create_tip_with_text(pic: &PocketIc, escrow: &PicCanister, ledger: &IcrcLedger) -> DealView {
    ledger.approve(payer(), escrow.canister_id(), AMOUNT + ledger.fee);
    let now_ns = pic.get_time().as_nanos_since_unix_epoch();
    let args = CreateDealArgs {
        amount: AMOUNT,
        asset: Asset::Icrc(ledger.principal()),
        expires_at_ns: now_ns + 3_600_000_000_000,
        payer: None,
        recipient: None,
        title: Some(TITLE.to_owned()),
        note: Some(NOTE.to_owned()),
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

fn token_metadata(escrow: &PicCanister, caller: Principal, deal_id: u64) -> Vec<(String, Value)> {
    let result: Vec<Option<Vec<(String, Value)>>> = escrow
        .query(caller, "icrc7_token_metadata", (vec![Nat::from(deal_id)],))
        .expect("icrc7_token_metadata call");
    result
        .into_iter()
        .next()
        .flatten()
        .expect("metadata for an existing deal")
}

fn text_value<'a>(meta: &'a [(String, Value)], key: &str) -> Option<&'a str> {
    meta.iter()
        .find(|(k, _)| k == key)
        .and_then(|(_, v)| match v {
            Value::Text(text) => Some(text.as_str()),
            _ => None,
        })
}

/// Asserts the map holds exactly the public keys and that no value
/// carries a party, the amount, the title or the note.
fn assert_only_public(meta: &[(String, Value)], parties: &[Principal]) {
    let keys: Vec<&str> = meta.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(keys, PUBLIC_KEYS.to_vec());

    let mut private_texts: Vec<String> = parties.iter().map(Principal::to_text).collect();
    private_texts.push(TITLE.to_owned());
    private_texts.push(NOTE.to_owned());
    for (key, value) in meta {
        match value {
            Value::Text(text) => assert!(
                !private_texts.iter().any(|p| text.contains(p.as_str())),
                "{key} leaks {text}",
            ),
            Value::Nat(n) => assert_ne!(n, &Nat::from(AMOUNT), "{key} leaks the amount"),
            other => panic!("{key} has an unexpected value {other:?}"),
        }
    }
}

#[test]
fn icrc7_metadata_anonymous_sees_only_public_keys() {
    let (pic, escrow, ledger) = setup();
    let deal = create_tip_with_text(&pic, &escrow, &ledger);

    let meta = token_metadata(&escrow, Principal::anonymous(), deal.id);

    assert_only_public(&meta, &[payer()]);
    assert_eq!(
        text_value(&meta, "icrc7:name"),
        Some(format!("Escrow Deal #{}", deal.id).as_str()),
    );
    assert_eq!(text_value(&meta, "escrow:status"), Some("Funded"));
    assert_eq!(
        text_value(&meta, "escrow:token_symbol"),
        Some(deal.token.symbol.as_str()),
    );
    assert_eq!(
        text_value(&meta, "escrow:token_ledger"),
        Some(ledger.principal().to_text().as_str()),
    );
}

#[test]
fn icrc7_metadata_unrelated_caller_sees_only_public_keys_after_settlement() {
    let (pic, escrow, ledger) = setup();
    let deal = create_tip_with_text(&pic, &escrow, &ledger);

    let result: AcceptDealResult = escrow
        .update(
            claimer(),
            "accept_deal",
            (AcceptDealArgs {
                deal_id: deal.id,
                claim_code: deal.claim_code.clone(),
            },),
        )
        .expect("accept_deal call");
    let settled = match result {
        AcceptDealResult::Ok(view) => *view,
        AcceptDealResult::Err(e) => panic!("accept_deal: {e:?}"),
    };
    assert_eq!(settled.status, DealStatus::Settled);
    assert_eq!(settled.recipient, Some(claimer()));

    let meta = token_metadata(&escrow, stranger(), deal.id);

    assert_only_public(&meta, &[payer(), claimer()]);
    assert_eq!(text_value(&meta, "escrow:status"), Some("Settled"));
}

#[test]
fn icrc7_metadata_private_details_stay_with_the_parties() {
    let (pic, escrow, ledger) = setup();
    let deal = create_tip_with_text(&pic, &escrow, &ledger);

    let stranger_view: GetDealResult = escrow
        .query(stranger(), "get_deal", (deal.id,))
        .expect("get_deal call");
    assert!(
        matches!(
            stranger_view,
            GetDealResult::Err(EscrowError::NotAuthorised)
        ),
        "get_deal must refuse a caller who is not a party, got {stranger_view:?}",
    );

    let payer_view: GetDealResult = escrow
        .query(payer(), "get_deal", (deal.id,))
        .expect("get_deal call");
    let view = match payer_view {
        GetDealResult::Ok(view) => *view,
        GetDealResult::Err(e) => panic!("get_deal: {e:?}"),
    };
    assert_eq!(view.payer, Some(payer()));
    assert_eq!(view.amount, AMOUNT);
    assert_eq!(view.title.as_deref(), Some(TITLE));
    assert_eq!(view.note.as_deref(), Some(NOTE));
}

#[test]
fn the_claim_preview_needs_the_claim_code_from_a_stranger() {
    let (pic, escrow, ledger) = setup();
    let deal = create_tip_with_text(&pic, &escrow, &ledger);
    let preview = |caller: Principal, code: Option<String>| -> GetClaimableDealResult {
        escrow
            .query(caller, "get_claimable_deal", (deal.id, code))
            .expect("get_claimable_deal call")
    };

    assert!(matches!(
        preview(stranger(), None),
        GetClaimableDealResult::Err(EscrowError::MissingClaimCode)
    ));
    assert!(matches!(
        preview(stranger(), Some("not the code".to_owned())),
        GetClaimableDealResult::Err(EscrowError::InvalidClaimCode)
    ));
    match preview(stranger(), deal.claim_code.clone()) {
        GetClaimableDealResult::Ok(view) => assert_eq!(view.amount, deal.amount),
        GetClaimableDealResult::Err(e) => panic!("with the code: {e:?}"),
    }
    assert!(matches!(
        preview(payer(), None),
        GetClaimableDealResult::Ok(_)
    ));
}

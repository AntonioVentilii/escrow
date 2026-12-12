use candid::{CandidType, Deserialize, Int, Nat, Principal};

use super::{
    asset::Asset,
    deal::{Deal, DealStatus},
    ledger_types::Account,
};

/// Generic metadata value following the ICRC-16 specification.
///
/// Used for both collection-level and token-level metadata in the ICRC-7 NFT
/// interface.
#[derive(CandidType, Deserialize, Clone, Debug, PartialEq)]
pub enum Value {
    Nat(Nat),
    Int(Int),
    Text(String),
    Blob(Vec<u8>),
    Array(Vec<Value>),
    Map(Vec<(String, Value)>),
}

/// ICRC-7 transfer argument for a single token.
#[derive(CandidType, Deserialize, Clone, Debug)]
pub struct Icrc7TransferArg {
    pub from_subaccount: Option<Vec<u8>>,
    pub to: Account,
    pub token_id: Nat,
    pub memo: Option<Vec<u8>>,
    pub created_at_time: Option<u64>,
}

/// ICRC-7 transfer error.
#[derive(CandidType, Deserialize, Clone, Debug)]
pub enum Icrc7TransferError {
    NonExistingTokenId,
    InvalidRecipient,
    Unauthorized,
    TooOld,
    CreatedInFuture { ledger_time: u64 },
    Duplicate { duplicate_of: Nat },
    GenericError { error_code: Nat, message: String },
    GenericBatchError { error_code: Nat, message: String },
}

/// Explicit response variant for `icrc7_transfer` to avoid the generic
/// fallback name in the generated Candid interface.
#[derive(CandidType, Deserialize, Clone, Debug)]
pub enum Icrc7TransferResponse {
    Ok(Nat),
    Err(Icrc7TransferError),
}

/// ICRC-10 supported standard descriptor.
#[derive(CandidType, Deserialize, Clone, Debug)]
pub struct SupportedStandard {
    pub name: String,
    pub url: String,
}

// ---------------------------------------------------------------------------
// Collection-level constants
// ---------------------------------------------------------------------------

pub const COLLECTION_NAME: &str = "Escrow Deals";
pub const COLLECTION_SYMBOL: &str = "ESCROW";
pub const COLLECTION_DESCRIPTION: &str =
    "Non-fungible tokens representing escrow deals on the Internet Computer";

pub const DEFAULT_TAKE: u64 = 50;
pub const MAX_TAKE: u64 = 500;
pub const MAX_QUERY_BATCH_SIZE: u64 = 100;

// ---------------------------------------------------------------------------
// Ownership helpers
// ---------------------------------------------------------------------------

/// Computes the ICRC-7 owner of a deal token.
///
/// `Settled` and `ArbitratedSettled` deals are owned by the
/// recipient; all other states — including `Disputed` (funds still
/// escrowed pending resolution) and the other terminals — are owned by
/// the payer. Falls back to `created_by` when the relevant principal is
/// not set.
#[must_use]
pub fn token_owner(deal: &Deal) -> Account {
    let owner = match deal.status {
        DealStatus::Settled | DealStatus::ArbitratedSettled => {
            deal.recipient.or(deal.payer).unwrap_or(deal.created_by)
        }
        DealStatus::Created
        | DealStatus::Funded
        | DealStatus::Refunded
        | DealStatus::Cancelled
        | DealStatus::Rejected
        | DealStatus::Disputed
        | DealStatus::ArbitratedRefunded
        | DealStatus::Aborted => deal.payer.unwrap_or(deal.created_by),
    };
    Account {
        owner,
        subaccount: None,
    }
}

/// The principal whose tokens `account` holds: its owner for the
/// default account, none for any other.
///
/// Ownership is always assigned to the default subaccount (`None` / all-zeros),
/// so an account with a non-default subaccount holds no token.
#[must_use]
pub fn token_holder(account: &Account) -> Option<Principal> {
    is_default_subaccount(&account.subaccount).then_some(account.owner)
}

/// Returns `true` if `account` matches the token owner of `deal`.
#[must_use]
pub fn account_owns_token(account: &Account, deal: &Deal) -> bool {
    token_holder(account) == Some(token_owner(deal).owner)
}

/// Checks whether a subaccount is the default (None or all-zeros).
///
/// Per ICRC-1, `None` and `Some([0; 32])` denote the same default account.
#[must_use]
pub fn is_default_subaccount(sub: &Option<Vec<u8>>) -> bool {
    match sub {
        None => true,
        Some(bytes) => bytes.iter().all(|&b| b == 0),
    }
}

// ---------------------------------------------------------------------------
// Metadata builders
// ---------------------------------------------------------------------------

/// Builds the ICRC-7 metadata map for a single deal token.
///
/// The ICRC-7 queries are open to any caller, anonymous included, so the
/// map carries only what a wallet needs to show the token: its name (with
/// the deal id), the deal status and the settlement asset. The full deal
/// (parties, amount, title, note, timestamps, escrow subaccount) is
/// served by `get_deal` / `list_my_deals` to its creator and parties, and
/// by `get_deal` to its dispute panel. The share-link preview
/// `get_claimable_deal` also shows amount, title and note, to those same
/// callers or to anyone holding the deal's claim code.
#[must_use]
pub fn deal_to_metadata(deal: &Deal) -> Vec<(String, Value)> {
    let mut meta = vec![
        (
            "icrc7:name".to_owned(),
            Value::Text(format!("Escrow Deal #{}", deal.id)),
        ),
        (
            "escrow:status".to_owned(),
            Value::Text(format!("{:?}", deal.status)),
        ),
        (
            "escrow:asset_kind".to_owned(),
            Value::Text(deal.asset.kind().to_owned()),
        ),
        (
            "escrow:asset".to_owned(),
            Value::Text(deal.asset.to_string()),
        ),
        (
            "escrow:token_symbol".to_owned(),
            Value::Text(deal.token.symbol.clone()),
        ),
    ];

    // For ICRC assets we additionally surface the bare ledger
    // principal under the legacy `escrow:token_ledger` key so off-
    // chain indexers built against the pre-asset interface keep
    // working. Future non-ICRC variants will simply omit this key
    // — they have their own structured representation under
    // `escrow:asset_kind` / `escrow:asset`. The `if let` is
    // irrefutable today (only `Icrc` exists) but is the natural
    // shape for variant-specific dispatch — it will start matching
    // selectively as soon as a second variant lands, at which point
    // this `expect` will start firing and force the dev to revisit.
    #[expect(
        irrefutable_let_patterns,
        reason = "Asset::Icrc is the only variant today; future variants will make this refutable"
    )]
    if let Asset::Icrc(ledger) = &deal.asset {
        meta.push((
            "escrow:token_ledger".to_owned(),
            Value::Text(ledger.to_text()),
        ));
    }

    meta
}

/// Builds ICRC-7 collection-level metadata.
#[must_use]
pub fn collection_metadata(total_supply: u64) -> Vec<(String, Value)> {
    vec![
        (
            "icrc7:name".to_owned(),
            Value::Text(COLLECTION_NAME.to_owned()),
        ),
        (
            "icrc7:symbol".to_owned(),
            Value::Text(COLLECTION_SYMBOL.to_owned()),
        ),
        (
            "icrc7:description".to_owned(),
            Value::Text(COLLECTION_DESCRIPTION.to_owned()),
        ),
        (
            "icrc7:total_supply".to_owned(),
            Value::Nat(Nat::from(total_supply)),
        ),
    ]
}

#[cfg(test)]
mod tests {
    use candid::{Nat, Principal};

    use super::{
        account_owns_token, collection_metadata, deal_to_metadata, is_default_subaccount,
        token_owner, Value, COLLECTION_NAME,
    };
    use crate::types::{
        asset::Asset,
        deal::{
            Consent, Deal, DealFees, DealMetadata, DealStatus, ExpiryPolicy, Signature,
            TokenSnapshot,
        },
        ledger_types::Account,
    };

    fn test_principal(id: u8) -> Principal {
        Principal::from_slice(&[id])
    }

    fn make_deal(
        status: DealStatus,
        payer: Option<Principal>,
        recipient: Option<Principal>,
    ) -> Deal {
        Deal {
            id: 1,
            payer,
            recipient,
            asset: Asset::Icrc(test_principal(99)),
            token: TokenSnapshot::default(),
            amount: 1000,
            created_at_ns: 100,
            created_by: payer.unwrap_or(test_principal(1)),
            updated_at_ns: None,
            updated_by: None,
            expires_at_ns: 200,
            status,
            escrow_subaccount: vec![0_u8; 32],
            funded_at_ns: None,
            settled_at_ns: None,
            refunded_at_ns: None,
            funding_tx: None,
            payout_tx: None,
            refund_tx: None,
            claim_code: None,
            payer_consent: Consent::Accepted,
            recipient_consent: Consent::Pending,
            metadata: None,
            dispute: None,
            panel_size: None,
            fees: DealFees::default(),
            payer_signature: Signature::Empty,
            recipient_signature: Signature::Empty,
            pending_payout: None,
            pending_transfer: None,
            unreturned_create_deposit: None,
            awaiting_arbitrators_since_ns: None,
            expiry_policy: ExpiryPolicy::default(),
        }
    }

    // --- token_owner ---

    #[test]
    fn owner_of_created_is_payer() {
        let payer = test_principal(1);
        let deal = make_deal(DealStatus::Created, Some(payer), None);
        assert_eq!(token_owner(&deal).owner, payer);
    }

    #[test]
    fn owner_of_funded_is_payer() {
        let payer = test_principal(1);
        let deal = make_deal(DealStatus::Funded, Some(payer), None);
        assert_eq!(token_owner(&deal).owner, payer);
    }

    #[test]
    fn owner_of_settled_is_recipient() {
        let payer = test_principal(1);
        let recip = test_principal(2);
        let deal = make_deal(DealStatus::Settled, Some(payer), Some(recip));
        assert_eq!(token_owner(&deal).owner, recip);
    }

    #[test]
    fn owner_of_settled_falls_back_to_payer() {
        let payer = test_principal(1);
        let deal = make_deal(DealStatus::Settled, Some(payer), None);
        assert_eq!(token_owner(&deal).owner, payer);
    }

    #[test]
    fn owner_of_refunded_is_payer() {
        let payer = test_principal(1);
        let deal = make_deal(DealStatus::Refunded, Some(payer), Some(test_principal(2)));
        assert_eq!(token_owner(&deal).owner, payer);
    }

    #[test]
    fn owner_of_cancelled_is_payer() {
        let payer = test_principal(1);
        let deal = make_deal(DealStatus::Cancelled, Some(payer), None);
        assert_eq!(token_owner(&deal).owner, payer);
    }

    #[test]
    fn owner_of_rejected_is_payer() {
        let payer = test_principal(1);
        let deal = make_deal(DealStatus::Rejected, Some(payer), Some(test_principal(2)));
        assert_eq!(token_owner(&deal).owner, payer);
    }

    #[test]
    fn owner_of_disputed_is_payer() {
        let payer = test_principal(1);
        let deal = make_deal(DealStatus::Disputed, Some(payer), Some(test_principal(2)));
        assert_eq!(token_owner(&deal).owner, payer);
    }

    #[test]
    fn owner_of_arbitrated_settled_is_recipient() {
        let payer = test_principal(1);
        let recip = test_principal(2);
        let deal = make_deal(DealStatus::ArbitratedSettled, Some(payer), Some(recip));
        assert_eq!(token_owner(&deal).owner, recip);
    }

    #[test]
    fn owner_of_arbitrated_refunded_is_payer() {
        let payer = test_principal(1);
        let deal = make_deal(
            DealStatus::ArbitratedRefunded,
            Some(payer),
            Some(test_principal(2)),
        );
        assert_eq!(token_owner(&deal).owner, payer);
    }

    #[test]
    fn owner_falls_back_to_created_by_when_payer_none() {
        let mut deal = make_deal(DealStatus::Created, None, Some(test_principal(2)));
        deal.created_by = test_principal(2);
        assert_eq!(token_owner(&deal).owner, test_principal(2));
    }

    #[test]
    fn owner_subaccount_is_none() {
        let deal = make_deal(DealStatus::Created, Some(test_principal(1)), None);
        assert!(token_owner(&deal).subaccount.is_none());
    }

    // --- account_owns_token ---

    #[test]
    fn matching_principal_owns_token() {
        let payer = test_principal(1);
        let deal = make_deal(DealStatus::Created, Some(payer), None);
        let account = Account {
            owner: payer,
            subaccount: None,
        };
        assert!(account_owns_token(&account, &deal));
    }

    #[test]
    fn account_with_subaccount_never_owns() {
        let payer = test_principal(1);
        let deal = make_deal(DealStatus::Created, Some(payer), None);
        let account = Account {
            owner: payer,
            subaccount: Some(vec![1_u8; 32]),
        };
        assert!(!account_owns_token(&account, &deal));
    }

    #[test]
    fn account_with_zero_subaccount_owns() {
        let payer = test_principal(1);
        let deal = make_deal(DealStatus::Created, Some(payer), None);
        let account = Account {
            owner: payer,
            subaccount: Some(vec![0_u8; 32]),
        };
        assert!(account_owns_token(&account, &deal));
    }

    #[test]
    fn different_principal_does_not_own() {
        let payer = test_principal(1);
        let other = test_principal(2);
        let deal = make_deal(DealStatus::Created, Some(payer), None);
        let account = Account {
            owner: other,
            subaccount: None,
        };
        assert!(!account_owns_token(&account, &deal));
    }

    // --- is_default_subaccount ---

    #[test]
    fn none_is_default() {
        assert!(is_default_subaccount(&None));
    }

    #[test]
    fn all_zeros_is_default() {
        assert!(is_default_subaccount(&Some(vec![0_u8; 32])));
    }

    #[test]
    fn nonzero_is_not_default() {
        assert!(!is_default_subaccount(&Some(vec![1_u8; 32])));
    }

    #[test]
    fn empty_vec_is_default() {
        assert!(is_default_subaccount(&Some(vec![])));
    }

    // --- deal_to_metadata ---

    fn fully_populated_deal() -> Deal {
        let mut deal = make_deal(
            DealStatus::Settled,
            Some(test_principal(1)),
            Some(test_principal(2)),
        );
        deal.amount = 42_000;
        deal.token.symbol = "ckUSDC".to_owned();
        deal.funded_at_ns = Some(150);
        deal.settled_at_ns = Some(180);
        deal.refunded_at_ns = Some(190);
        deal.metadata = Some(DealMetadata {
            title: Some("Coffee tip".to_owned()),
            note: Some("Thanks!".to_owned()),
        });
        deal
    }

    #[test]
    fn metadata_has_exactly_the_public_keys() {
        let meta = deal_to_metadata(&fully_populated_deal());
        let keys: Vec<&str> = meta.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(
            keys,
            vec![
                "icrc7:name",
                "escrow:status",
                "escrow:asset_kind",
                "escrow:asset",
                "escrow:token_symbol",
                "escrow:token_ledger",
            ],
        );
    }

    #[test]
    fn metadata_holds_no_party_amount_or_free_text() {
        let deal = fully_populated_deal();
        let meta = deal_to_metadata(&deal);
        let private_texts = [
            test_principal(1).to_text(),
            test_principal(2).to_text(),
            "Coffee tip".to_owned(),
            "Thanks!".to_owned(),
        ];
        for (key, value) in &meta {
            match value {
                Value::Text(text) => assert!(
                    !private_texts.iter().any(|p| text.contains(p.as_str())),
                    "{key} leaks {text}",
                ),
                Value::Nat(n) => assert_ne!(n, &Nat::from(deal.amount), "{key} leaks the amount"),
                Value::Int(_) | Value::Blob(_) | Value::Array(_) | Value::Map(_) => {
                    panic!("{key} has an unexpected value type")
                }
            }
        }
    }

    #[test]
    fn metadata_name_contains_deal_id() {
        let deal = make_deal(DealStatus::Created, Some(test_principal(1)), None);
        let meta = deal_to_metadata(&deal);
        let name_val = meta.iter().find(|(k, _)| k == "icrc7:name").map(|(_, v)| v);
        assert_eq!(name_val, Some(&Value::Text("Escrow Deal #1".to_owned())));
    }

    #[test]
    fn metadata_status_and_asset_values() {
        let meta = deal_to_metadata(&fully_populated_deal());
        let value_of = |key: &str| meta.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone());
        assert_eq!(
            value_of("escrow:status"),
            Some(Value::Text("Settled".to_owned()))
        );
        assert_eq!(
            value_of("escrow:token_symbol"),
            Some(Value::Text("ckUSDC".to_owned()))
        );
        assert_eq!(
            value_of("escrow:token_ledger"),
            Some(Value::Text(test_principal(99).to_text()))
        );
    }

    // --- collection_metadata ---

    #[test]
    fn collection_metadata_structure() {
        let meta = collection_metadata(10);
        let keys: Vec<&str> = meta.iter().map(|(k, _)| k.as_str()).collect();
        assert!(keys.contains(&"icrc7:name"));
        assert!(keys.contains(&"icrc7:symbol"));
        assert!(keys.contains(&"icrc7:description"));
        assert!(keys.contains(&"icrc7:total_supply"));
    }

    #[test]
    fn collection_metadata_name_value() {
        let meta = collection_metadata(0);
        let name_val = meta.iter().find(|(k, _)| k == "icrc7:name").map(|(_, v)| v);
        assert_eq!(name_val, Some(&Value::Text(COLLECTION_NAME.to_owned())));
    }

    #[test]
    fn collection_metadata_supply_reflects_input() {
        let meta = collection_metadata(42);
        let supply_val = meta
            .iter()
            .find(|(k, _)| k == "icrc7:total_supply")
            .map(|(_, v)| v);
        assert_eq!(supply_val, Some(&Value::Nat(Nat::from(42_u64))));
    }
}

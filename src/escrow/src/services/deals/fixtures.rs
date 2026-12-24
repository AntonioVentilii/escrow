//! The deals the unit tests of this service share.

use candid::Principal;

use crate::{
    memory::insert_new_deal,
    subaccounts::derive_deal_subaccount,
    types::{
        asset::Asset,
        deal::{Consent, Deal, DealMetadata, DealStatus},
    },
};

pub fn test_principal(id: u8) -> Principal {
    Principal::from_slice(&[id])
}

pub fn ledger_principal() -> Principal {
    test_principal(99)
}

pub fn store_deal(
    payer: Option<Principal>,
    recipient: Option<Principal>,
    status: DealStatus,
    payer_consent: Consent,
    recipient_consent: Consent,
) -> Deal {
    insert_new_deal(|deal_id| Deal {
        id: deal_id,
        payer,
        recipient,
        asset: Asset::Icrc(ledger_principal()),
        created_by: payer.or(recipient).unwrap_or(test_principal(1)),
        expires_at_ns: 1000,
        status,
        escrow_subaccount: derive_deal_subaccount(deal_id),
        claim_code: Some("test-code-abc".to_owned()),
        payer_consent,
        recipient_consent,
        metadata: Some(DealMetadata {
            title: Some("Test".to_owned()),
            note: None,
        }),
        ..Deal::sample()
    })
}

pub fn store_tip(payer: Principal) -> Deal {
    store_deal(
        Some(payer),
        None,
        DealStatus::Created,
        Consent::Accepted,
        Consent::Pending,
    )
}

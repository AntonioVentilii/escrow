//! Controller-only admin service. Wraps the canister-owned
//! treasury subaccount where every bound deal's `creation_fee`
//! accumulates.
//!
//! The treasury subaccount itself is constant
//! ([`crate::subaccounts::treasury_subaccount`]); the canister
//! never auto-drains it. Only the controller — via
//! `admin_treasury_withdraw` — can move funds out.

use candid::Principal;
use ic_cdk::api::canister_self;

use crate::{
    api::deals::errors::EscrowError,
    ledger,
    memory::CONFIG,
    subaccounts::treasury_subaccount,
    types::{asset::Asset, ledger_types::Account},
    validation,
};

/// Adds `ledger` to the ICRC ledgers a deal may settle in. Idempotent.
///
/// Only the canister id is stored: the token's symbol, decimals and
/// fee are read from the ledger when needed, so a new token needs no
/// release. Refuses the anonymous principal, which no ledger can be,
/// and a ledger past `validation::MAX_ALLOWED_LEDGERS`.
pub fn add_allowed_ledger(ledger: Principal) -> Result<(), EscrowError> {
    if ledger == Principal::anonymous() {
        return Err(EscrowError::ValidationError(
            "the anonymous principal is not a ledger".to_owned(),
        ));
    }
    CONFIG.with(|c| {
        let mut config = c.borrow_mut();
        if config.allowed_ledgers.contains(&ledger) {
            return Ok(());
        }
        validation::validate_allowed_ledger_count(config.allowed_ledgers.len().saturating_add(1))?;
        config.allowed_ledgers.push(ledger);
        Ok(())
    })
}

/// Removes `ledger` from the ICRC ledgers a deal may settle in.
/// Idempotent. Deals already on that ledger are unaffected: they settle
/// and refund on the ledger they were created on.
pub fn remove_allowed_ledger(ledger: Principal) {
    CONFIG.with(|c| c.borrow_mut().allowed_ledgers.retain(|l| *l != ledger));
}

/// Returns the canister-owned treasury subaccount as an
/// [`Account`]. Same shape every caller needs (`balance_of` /
/// `transfer`).
#[must_use]
pub fn treasury_account() -> Account {
    Account {
        owner: canister_self(),
        subaccount: Some(treasury_subaccount()),
    }
}

/// Returns the live `icrc1_balance_of` of the treasury subaccount
/// for the given asset.
pub async fn treasury_balance(asset: &Asset) -> Result<u128, EscrowError> {
    let ledger = asset.as_icrc()?;
    ledger::balance_of(ledger, treasury_account()).await
}

/// Drains `amount` of `asset` from the treasury subaccount to
/// `to`. Returns the ledger block index of the resulting
/// `icrc1_transfer`.
///
/// `amount` must exceed the live ledger fee (the ledger burns one
/// fee per transfer); otherwise the underlying ledger call returns
/// an error and we surface it as `EscrowError::TransferFailed`.
pub async fn treasury_withdraw(
    asset: &Asset,
    to: Account,
    amount: u128,
) -> Result<u128, EscrowError> {
    let ledger = asset.as_icrc()?;
    ledger::transfer(ledger, Some(treasury_subaccount()), to, amount).await
}

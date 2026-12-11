//! Controller-only admin service. Wraps the canister-owned
//! treasury subaccount where every bound deal's `creation_fee`
//! accumulates, and where `admin_collect_escrow_fees` moves the
//! `escrow_fee` each concluded deal leaves in its own subaccount.
//!
//! The treasury subaccount itself is constant
//! ([`crate::subaccounts::treasury_subaccount`]); the canister
//! never auto-drains it. Only the controller — via
//! `admin_treasury_withdraw` — can move funds out.

use std::collections::BTreeMap;

use candid::Principal;
use ic_cdk::api::{canister_self, time};

use crate::{
    api::{
        admin::results::{CollectedEscrowFee, EscrowFeeCollection, EscrowFeeCollectionError},
        deals::errors::EscrowError,
    },
    ledger::{self, TransferKey},
    memory::{get_deal, lock_deal, next_fee_batch, CONFIG},
    subaccounts::treasury_subaccount,
    types::{
        asset::Asset,
        deal::DealId,
        ledger_types::{Account, TransferLeg},
    },
    validation::{self, is_fee_collectable},
};

/// Most concluded deals one `admin_collect_escrow_fees` call checks: a
/// larger `limit` is lowered to this. Each deal costs up to three ledger
/// calls (balance, fee, transfer), so the cap keeps one call well inside
/// the instruction and message limits.
pub const MAX_FEE_COLLECTION_BATCH: u32 = 50;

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
/// `icrc1_transfer`, or of the earlier one when the ledger finds the
/// same withdrawal with the same `created_at_time` already landed.
///
/// `amount` must exceed the live ledger fee (the ledger burns one
/// fee per transfer); otherwise the underlying ledger call returns
/// an error and we surface it as `EscrowError::TransferFailed`.
pub async fn treasury_withdraw(
    asset: &Asset,
    to: Account,
    amount: u128,
    created_at_time: u64,
) -> Result<u128, EscrowError> {
    let ledger = asset.as_icrc()?;
    ledger::transfer(
        ledger,
        Some(treasury_subaccount()),
        to,
        amount,
        TransferKey::for_treasury_withdrawal(created_at_time),
    )
    .await
}

/// Moves what concluded deals left in their subaccounts to the treasury
/// subaccount on each deal's own ledger, checking up to `limit` (at most
/// [`MAX_FEE_COLLECTION_BATCH`]) deals per call. Each call starts after
/// the last deal of the previous one, so successive calls go through all
/// concluded deals and then start over.
///
/// The ledger balance of the deal subaccount is the only record: a deal
/// is collected when it holds more than the ledger fee, and the transfer
/// sends the balance minus that fee, which leaves the subaccount empty.
/// A second pass finds nothing to move, so the call is safe to repeat.
/// A deal that fails (lock held, ledger error) is reported in `failed`
/// and does not stop the others.
pub async fn collect_escrow_fees(limit: u32) -> EscrowFeeCollection {
    let batch = next_fee_batch(limit.min(MAX_FEE_COLLECTION_BATCH), is_fee_collectable);
    let mut collection = EscrowFeeCollection {
        checked: u32::try_from(batch.len()).unwrap_or(u32::MAX),
        collected: Vec::new(),
        failed: Vec::new(),
    };
    let mut ledger_fees = BTreeMap::new();
    for deal_id in batch {
        match collect_escrow_fee(deal_id, &mut ledger_fees).await {
            Ok(Some(collected)) => collection.collected.push(collected),
            Ok(None) => {}
            Err(error) => collection
                .failed
                .push(EscrowFeeCollectionError { deal_id, error }),
        }
    }
    collection
}

/// Moves the leftover of one concluded deal to the treasury. `None` when
/// there is nothing above the ledger fee to move. `ledger_fees` keeps the
/// fee of each ledger already asked during this call.
async fn collect_escrow_fee(
    deal_id: DealId,
    ledger_fees: &mut BTreeMap<Principal, u128>,
) -> Result<Option<CollectedEscrowFee>, EscrowError> {
    // Held across the ledger calls so no payout of this deal can run
    // between the balance read and the transfer.
    let _lock = lock_deal(deal_id)?;
    // The batch was taken before the lock: read the deal again.
    let deal = get_deal(deal_id).ok_or(EscrowError::NotFound)?;
    if !is_fee_collectable(&deal) {
        return Ok(None);
    }
    let ledger = deal.asset.as_icrc()?;
    let deal_account = Account {
        owner: canister_self(),
        subaccount: Some(deal.escrow_subaccount.clone()),
    };
    let balance = ledger::balance_of(ledger, deal_account).await?;
    if balance == 0 {
        return Ok(None);
    }
    let ledger_fee = if let Some(fee) = ledger_fees.get(&ledger) {
        *fee
    } else {
        let fee = ledger::fee(ledger).await?;
        ledger_fees.insert(ledger, fee);
        fee
    };
    if balance <= ledger_fee {
        return Ok(None);
    }
    let amount = balance.saturating_sub(ledger_fee);
    // A fresh `created_at_time` rather than the deal's recorded one:
    // the balance read above is this transfer's record, so a retry
    // finds nothing left to move, while a reused time would make the
    // ledger mistake a later collection of the same amount for this one.
    let block_index = ledger::transfer(
        ledger,
        Some(deal.escrow_subaccount.clone()),
        treasury_account(),
        amount,
        TransferKey::for_deal(deal_id, TransferLeg::EscrowFeeCollection, time()),
    )
    .await?;
    Ok(Some(CollectedEscrowFee {
        deal_id,
        asset: deal.asset,
        amount,
        block_index,
    }))
}

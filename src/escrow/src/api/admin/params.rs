use candid::{CandidType, Deserialize, Principal};

use crate::types::{arbitrator::ArbitratorStatus, asset::Asset, ledger_types::Account};

/// Arguments for `admin_register_arbitrator`.
///
/// Idempotent: calling for an already-registered principal returns
/// the existing profile, with two side effects on every successful
/// call (regardless of prior status):
///
/// - Status is set to `Active` (reactivating `Suspended` / `Deregistered` profiles, no-op for
///   already-`Active`).
/// - `registered_by` is refreshed to the calling controller, so the audit trail reflects the most
///   recent curation event.
///
/// Score-related counters and `registered_at_ns` are preserved across
/// re-registration.
#[derive(CandidType, Deserialize, Clone, Debug)]
pub struct AdminRegisterArbitratorArgs {
    /// The principal being registered as an arbitrator.
    pub principal: Principal,
}

/// Arguments for `admin_set_arbitrator_status`.
///
/// All transitions are allowed (Active ↔ Suspended ↔ Deregistered).
/// A self-transition (e.g. `Active → Active`) is a no-op success.
/// `Deregistered → Active` reactivates a profile previously removed,
/// but unlike `admin_register_arbitrator` it does NOT refresh
/// `registered_by` (the audit trail still points at the original
/// admin that first added the arbitrator) and does NOT re-run the
/// `validate_arbitrator_principal` check (the principal was already
/// validated at original registration time). To both reactivate AND
/// refresh the audit trail, use `admin_register_arbitrator` instead.
#[derive(CandidType, Deserialize, Clone, Debug)]
pub struct AdminSetArbitratorStatusArgs {
    pub principal: Principal,
    pub status: ArbitratorStatus,
}

/// Arguments for `admin_treasury_balance`: the controller-only update that
/// asks the ledger how much of `asset` is in the canister's treasury
/// subaccount, where the `creation_fee` of bound deals and the collected
/// escrow fees accumulate. One asset per call so the controller can
/// iterate ledgers explicitly.
#[derive(CandidType, Deserialize, Clone, Debug)]
pub struct AdminTreasuryBalanceArgs {
    /// Settlement asset to query. Today only [`Asset::Icrc`]; the
    /// query reaches the underlying ledger via
    /// [`crate::ledger::balance_of`].
    pub asset: Asset,
}

/// Arguments for `admin_treasury_withdraw`: the controller-only
/// drain endpoint. Pulls `amount` of `asset` from the treasury
/// subaccount and `icrc1_transfer`s it to `to`. Caller is
/// responsible for sizing `amount` against the live treasury
/// balance (`admin_treasury_balance`); under-funded withdrawals
/// surface as `EscrowError::TransferFailed` from the ledger.
#[derive(CandidType, Deserialize, Clone, Debug)]
pub struct AdminTreasuryWithdrawArgs {
    pub asset: Asset,
    /// Destination account. Typically a controller's own account
    /// or a downstream treasury / ops wallet.
    pub to: Account,
    /// Amount to transfer in `asset`'s base units. The ledger takes its
    /// fee on top, so the treasury must hold `amount` plus one ledger fee.
    pub amount: u128,
    /// The ledger `created_at_time` of the transfer, in nanoseconds
    /// since the epoch. To retry a withdrawal whose outcome is
    /// unknown, send it again with the same arguments and the same
    /// time: within the ledger's transaction window it recognises
    /// it and the call returns the first transfer's block instead of
    /// paying again. Left out, it is the canister's current time, so
    /// such a call is never recognised as a retry.
    pub created_at_time_ns: Option<u64>,
}

/// Arguments for `admin_add_allowed_ledger` and
/// `admin_remove_allowed_ledger`: the ICRC ledger's canister id.
#[derive(CandidType, Deserialize, Clone, Debug)]
pub struct AdminAllowedLedgerArgs {
    pub ledger: Principal,
}

/// Arguments for `admin_collect_escrow_fees`: how many concluded deals
/// to check in this call, at most `services::admin::MAX_FEE_COLLECTION_BATCH`.
#[derive(CandidType, Deserialize, Clone, Debug)]
pub struct AdminCollectEscrowFeesArgs {
    pub limit: u32,
}

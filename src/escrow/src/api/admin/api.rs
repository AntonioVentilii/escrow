use candid::Principal;
use ic_cdk::api::{canister_self, msg_caller, time};
use ic_cdk_macros::{query, update};

use super::{
    params::{
        AdminAllowedLedgerArgs, AdminCollectEscrowFeesArgs, AdminRegisterArbitratorArgs,
        AdminSetArbitratorStatusArgs, AdminTreasuryBalanceArgs, AdminTreasuryWithdrawArgs,
    },
    results::{
        AdminCollectEscrowFeesResult, AdminRegisterArbitratorResult,
        AdminSetArbitratorStatusResult, AdminTreasuryBalanceResult, AdminTreasuryWithdrawResult,
        FeesView, UpdateConfigResult,
    },
};
use crate::{guards::caller_is_controller, memory::CONFIG, services, validation, Config};

/// Returns the current global configuration of the Escrow canister.
///
/// This method is gated to canister controllers.
#[query(guard = "caller_is_controller")]
#[must_use]
pub fn config() -> Config {
    CONFIG.with(|c| c.borrow().clone())
}

/// Returns the canister's current fee schedule as a public, read-only
/// view ([`FeesView`]).
///
/// Unguarded: any caller (including anonymous) may query. Fees are
/// public economic terms that wallets, claim pages, and explorers need
/// to quote before a user commits to creating or accepting a deal.
/// Distinct from [`config`], which is controller-gated because it also
/// surfaces operational dispute parameters (panel sizes, windows,
/// eligibility thresholds) that aren't relevant to consumers.
///
/// Values reflect the **current** config. A deal created earlier may
/// have a different fee snapshot in its `Deal.fees` field (see
/// `services::deals::compute_deal_fees`) because `update_config`
/// never retroactively alters in-flight deals.
///
/// The escrow and creation fees are multiples of the deal ledger's own
/// transfer fee: a client reads `icrc1_fee` from the ledger and
/// multiplies, so the quote is right in every token's units.
#[query]
#[must_use]
pub fn get_fees() -> FeesView {
    CONFIG.with(|c| FeesView::from(&*c.borrow()))
}

/// Returns the ICRC ledgers `create_deal` accepts, as canister ids.
/// Public, like [`get_fees`]: a client reads each token's symbol,
/// decimals and fee from the ledger itself.
#[query]
#[must_use]
pub fn list_allowed_ledgers() -> Vec<Principal> {
    services::deals::load_allowed_ledgers()
}

/// Updates the global configuration for the Escrow canister.
///
/// Refuses with `EscrowError::ValidationError`, and changes nothing, a
/// `dispute_config` that breaks the invariants documented on
/// `DisputeConfig` (e.g. even `panel_size`, zero windows, fee bps > 100%),
/// a ledger that is listed twice or is anonymous, and more ledgers than
/// the canister accepts.
///
/// This method is gated to canister controllers.
#[update(guard = "caller_is_controller")]
#[must_use]
pub fn update_config(config: Config) -> UpdateConfigResult {
    if let Err(e) = validation::validate_config(&config) {
        return UpdateConfigResult::Err(e);
    }
    CONFIG.with(|c| {
        *c.borrow_mut() = config;
    });
    UpdateConfigResult::Ok
}

/// Adds an ICRC ledger to the ones `create_deal` accepts. Idempotent.
///
/// This method is gated to canister controllers.
#[update(guard = "caller_is_controller")]
#[must_use]
pub fn admin_add_allowed_ledger(
    AdminAllowedLedgerArgs { ledger }: AdminAllowedLedgerArgs,
) -> UpdateConfigResult {
    services::admin::add_allowed_ledger(ledger).into()
}

/// Removes an ICRC ledger from the ones `create_deal` accepts.
/// Idempotent; deals already on that ledger are unaffected.
///
/// This method is gated to canister controllers.
#[update(guard = "caller_is_controller")]
#[must_use]
pub fn admin_remove_allowed_ledger(
    AdminAllowedLedgerArgs { ledger }: AdminAllowedLedgerArgs,
) -> UpdateConfigResult {
    services::admin::remove_allowed_ledger(ledger);
    UpdateConfigResult::Ok
}

/// Registers `args.principal` as an arbitrator. Curated registration,
/// only canister controllers can add arbitrators to the pool.
///
/// Idempotent: re-calling for an already-registered principal returns
/// the existing profile (and reactivates it if it was `Suspended` or
/// `Deregistered`). Score counters and `registered_at_ns` are
/// preserved across reactivation; `registered_by` is updated to the
/// calling controller.
#[update(guard = "caller_is_controller")]
#[must_use]
pub fn admin_register_arbitrator(
    AdminRegisterArbitratorArgs { principal }: AdminRegisterArbitratorArgs,
) -> AdminRegisterArbitratorResult {
    services::arbitrators::admin_register(msg_caller(), principal, canister_self(), time()).into()
}

/// Sets an arbitrator's status. All transitions are allowed (Active ↔
/// Suspended ↔ Deregistered). Self-transitions are no-op success.
///
/// Returns `EscrowError::NotFound` if the target principal isn't
/// registered as an arbitrator.
#[update(guard = "caller_is_controller")]
#[must_use]
pub fn admin_set_arbitrator_status(
    args: AdminSetArbitratorStatusArgs,
) -> AdminSetArbitratorStatusResult {
    let AdminSetArbitratorStatusArgs { principal, status } = args;
    services::arbitrators::set_status(principal, status).into()
}

/// Returns the live `icrc1_balance_of` of the canister-owned
/// treasury subaccount for the requested asset. Every bound deal's
/// `creation_fee` accumulates here, and so does the `escrow_fee` of
/// concluded deals once `admin_collect_escrow_fees` moves it; both
/// stay until a controller drains them via `admin_treasury_withdraw`.
///
/// This method is gated to canister controllers: the treasury
/// balance is operationally sensitive (it reveals total accumulated
/// anti-spam fees across all deals).
#[update(guard = "caller_is_controller")]
#[must_use]
pub async fn admin_treasury_balance(
    AdminTreasuryBalanceArgs { asset }: AdminTreasuryBalanceArgs,
) -> AdminTreasuryBalanceResult {
    services::admin::treasury_balance(&asset).await.into()
}

/// Drains `amount` of `asset` from the treasury subaccount to
/// `to` via `icrc1_transfer`. Returns the ledger block index on
/// success.
///
/// Caller is responsible for sizing `amount` against the live
/// treasury balance: under-funded withdrawals surface as
/// `EscrowError::TransferFailed` from the ledger. A retry with the
/// same arguments, `created_at_time_ns` included, within the ledger's
/// window returns the block of the withdrawal that already landed.
///
/// This method is gated to canister controllers.
#[update(guard = "caller_is_controller")]
#[must_use]
pub async fn admin_treasury_withdraw(
    AdminTreasuryWithdrawArgs {
        asset,
        to,
        amount,
        created_at_time_ns,
    }: AdminTreasuryWithdrawArgs,
) -> AdminTreasuryWithdrawResult {
    let created_at_time = created_at_time_ns.unwrap_or_else(time);
    services::admin::treasury_withdraw(&asset, to, amount, created_at_time)
        .await
        .into()
}

/// Moves the `escrow_fee` that concluded deals leave in their own
/// subaccounts to the treasury subaccount, on each deal's own ledger.
///
/// Checks up to `limit` deals that settled, were refunded or were aborted
/// (capped by
/// `MAX_FEE_COLLECTION_BATCH` in the admin service); each call starts
/// after the last deal of the previous one, so repeated calls cover every
/// concluded deal. A deal holding no more than the ledger fee is skipped,
/// so calling again moves nothing twice. Deals still open, disputed,
/// arbitrated, cancelled or rejected are never touched: no escrow fee is
/// charged on them.
///
/// This method is gated to canister controllers.
#[update(guard = "caller_is_controller")]
#[must_use]
pub async fn admin_collect_escrow_fees(
    AdminCollectEscrowFeesArgs { limit }: AdminCollectEscrowFeesArgs,
) -> AdminCollectEscrowFeesResult {
    Ok(services::admin::collect_escrow_fees(limit).await).into()
}

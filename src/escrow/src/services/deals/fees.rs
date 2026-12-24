//! What a deal costs, fixed when it is created.

use candid::Principal;

use crate::{
    memory::CONFIG,
    services::disputes,
    types::{deal::DealFees, dispute::DisputeConfig},
};

/// Returns the ICRC ledgers a deal may settle in.
#[must_use]
pub fn load_allowed_ledgers() -> Vec<Principal> {
    CONFIG.with(|c| c.borrow().allowed_ledgers.clone())
}

/// Returns `(escrow_fee, creation_fee)` in tokens for a ledger whose
/// live transfer fee is `ledger_fee`. Called once per `create_deal` to
/// build the per-deal [`DealFees`] snapshot.
#[must_use]
pub(super) fn load_fees_for(ledger_fee: u128) -> (u128, u128) {
    CONFIG.with(|c| c.borrow().fees_for(ledger_fee))
}

/// Computes the per-deal fee snapshot from the current configs +
/// the deal's `amount` + the ledger's live fee. The returned
/// [`DealFees`] is stored verbatim on the new deal so subsequent
/// `update_config` calls cannot retroactively change the agreed
/// economics.
///
/// `dispute_reserve_per_party` = `compute_arbitration_fee(amount,
/// dispute_config).div_ceil(2)`. Ceiling division ensures
/// `2 × dispute_reserve_per_party ≥ full_dispute_cost` even when
/// the full cost is odd, so the panel can always be paid in full
/// at finalize time. The (at-most-one-unit) overage on odd fees
/// stays in the deal subaccount and accrues to the operator.
///
/// Returns the bound-deal snapshot. `create` zeroes the creation
/// fee and the dispute reserve for tips, which have no bound
/// counterparty to spam or to dispute with.
#[must_use]
pub fn compute_deal_fees(
    amount: u128,
    escrow_fee: u128,
    creation_fee: u128,
    dispute_cfg: &DisputeConfig,
    ledger_fee: u128,
) -> DealFees {
    let full_dispute_cost = disputes::compute_arbitration_fee(amount, dispute_cfg);
    DealFees {
        escrow_fee,
        dispute_reserve_per_party: full_dispute_cost.div_ceil(2),
        withdraw_fee_pct: dispute_cfg.withdraw_fee_pct,
        ledger_fee_at_create: ledger_fee,
        creation_fee,
    }
}

#[cfg(test)]
mod tests {

    use super::{compute_deal_fees, load_fees_for};
    use crate::{
        memory::CONFIG,
        types::{dispute::DisputeConfig, state::Config},
    };

    #[test]
    fn load_fees_for_scales_the_ledger_fee() {
        CONFIG.with(|c| {
            *c.borrow_mut() = Config {
                escrow_fee_multiplier: 3,
                creation_fee_multiplier: 5,
                ..Config::default()
            };
        });
        assert_eq!(load_fees_for(10), (30, 50));
        // Reset to default to avoid cross-test pollution.
        CONFIG.with(|c| {
            *c.borrow_mut() = Config::default();
        });
    }

    #[test]
    fn compute_deal_fees_splits_dispute_cost_in_half() {
        // amount = 1_000_000, default DisputeConfig: fee_bps=500 (5%),
        // min_fee=0 → full DC = 50_000, half = 25_000.
        let cfg = DisputeConfig::default();
        let fees = compute_deal_fees(1_000_000, 20_000, 20_000, &cfg, 10_000);
        assert_eq!(fees.escrow_fee, 20_000);
        assert_eq!(fees.dispute_reserve_per_party, 25_000);
        assert_eq!(fees.withdraw_fee_pct, cfg.withdraw_fee_pct);
        assert_eq!(fees.ledger_fee_at_create, 10_000);
        assert_eq!(fees.creation_fee, 20_000);
    }

    #[test]
    fn compute_deal_fees_honours_min_fee_floor() {
        // amount = 1_000, fee_bps=500 (5%) → bps_fee = 50,
        // min_fee = 10_000 wins → DC = 10_000, half = 5_000.
        let cfg = DisputeConfig {
            arbitration_fee_bps: 500,
            arbitration_min_fee: 10_000,
            ..DisputeConfig::default()
        };
        let fees = compute_deal_fees(1_000, 20_000, 20_000, &cfg, 10_000);
        assert_eq!(fees.dispute_reserve_per_party, 5_000);
    }

    #[test]
    fn compute_deal_fees_zero_creation_fee_preserved() {
        // Tip flow path passes 0 for creation_fee (no spam
        // counterparty to deter). Snapshot must reflect that.
        let cfg = DisputeConfig::default();
        let fees = compute_deal_fees(1_000_000, 20_000, 0, &cfg, 10_000);
        assert_eq!(fees.creation_fee, 0);
    }
}

use std::collections::BTreeMap;

use candid::{CandidType, Deserialize, Principal};

use super::{
    arbitrator::ArbitratorProfile,
    deal::{Deal, DealId},
    dispute::{Dispute, DisputeConfig, DisputeId},
};

/// Default escrow service fee, as a multiple of the deal ledger's own
/// transfer fee. The fee in tokens is computed from the live ledger
/// fee at `create_deal` and snapshotted on the deal, so it follows the
/// token's units without storing anything about the token.
pub const DEFAULT_ESCROW_FEE_MULTIPLIER: u32 = 2;

/// Default anti-spam creation fee, as a multiple of the deal ledger's
/// own transfer fee. Pulled from the creator at `create_deal` time on
/// bound deals, routed to the controller-controlled treasury
/// subaccount, and never refunded. Tips don't pay this (no bound
/// counterparty to spam).
pub const DEFAULT_CREATION_FEE_MULTIPLIER: u32 = 2;

/// A ledger the canister accepts out of the box.
///
/// Only the canister id is a fact the canister relies on. `name` is
/// for whoever reads this list; the token's symbol, decimals and fee
/// belong to the ledger, can change over its life, and are read from
/// it when needed.
pub struct KnownLedger {
    pub name: &'static str,
    pub canister_id: &'static str,
}

/// The ledgers in [`Config::default`]. TESTICP is a faucet-minted clone
/// of ICP that the staging frontend settles in.
pub const DEFAULT_LEDGERS: [KnownLedger; 5] = [
    KnownLedger {
        name: "ICP",
        canister_id: "ryjl3-tyaaa-aaaaa-aaaba-cai",
    },
    KnownLedger {
        name: "TESTICP",
        canister_id: "xafvr-biaaa-aaaai-aql5q-cai",
    },
    KnownLedger {
        name: "ckBTC",
        canister_id: "mxzaz-hqaaa-aaaar-qaada-cai",
    },
    KnownLedger {
        name: "ckETH",
        canister_id: "ss2fx-dyaaa-aaaar-qacoq-cai",
    },
    KnownLedger {
        name: "ckUSDC",
        canister_id: "xevnm-gaaaa-aaaar-qafnq-cai",
    },
];

/// Global configuration for the Escrow canister.
#[derive(CandidType, Deserialize, Clone, Debug)]
pub struct Config {
    /// Admin-tunable dispute parameters. Fallback is whole-struct
    /// (`update_config` replaces the entire `DisputeConfig` — there
    /// is no per-field "leave unchanged" merge mechanism).
    pub dispute_config: DisputeConfig,
    /// Per-deal escrow service fee, as a multiple of the deal ledger's
    /// transfer fee. Charged on every terminal state. Defaults to
    /// [`DEFAULT_ESCROW_FEE_MULTIPLIER`]. The fee in tokens is
    /// snapshotted into each `Deal.fees.escrow_fee` at `create_deal`
    /// time; subsequent changes do not retroactively alter in-flight
    /// deals.
    pub escrow_fee_multiplier: u32,
    /// Per-deal anti-spam creation fee, as a multiple of the deal
    /// ledger's transfer fee. Pulled from the creator at `create_deal`
    /// time on bound deals (recipient is `Some`) and routed to the
    /// canister's treasury subaccount. Tips (`recipient = None`) skip
    /// it entirely — there's no counterparty to spam-harass. Defaults
    /// to [`DEFAULT_CREATION_FEE_MULTIPLIER`]. The fee in tokens is
    /// snapshotted into each `Deal.fees.creation_fee` at create time.
    pub creation_fee_multiplier: u32,
    /// ICRC ledgers a deal may settle in. `create_deal` refuses any
    /// other ledger with `UnsupportedAsset` before calling it, so
    /// nobody can make the canister wait on a ledger that never answers
    /// or pass off a look-alike token. The controller changes it with
    /// `admin_add_allowed_ledger` / `admin_remove_allowed_ledger`.
    /// Defaults to [`DEFAULT_LEDGERS`].
    pub allowed_ledgers: Vec<Principal>,
}

impl Config {
    /// The escrow and creation fees, in tokens, for a ledger whose
    /// transfer fee is `ledger_fee`.
    #[must_use]
    pub fn fees_for(&self, ledger_fee: u128) -> (u128, u128) {
        (
            ledger_fee.saturating_mul(u128::from(self.escrow_fee_multiplier)),
            ledger_fee.saturating_mul(u128::from(self.creation_fee_multiplier)),
        )
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            dispute_config: DisputeConfig::const_default(),
            escrow_fee_multiplier: DEFAULT_ESCROW_FEE_MULTIPLIER,
            creation_fee_multiplier: DEFAULT_CREATION_FEE_MULTIPLIER,
            // Every id is checked by `default_ledgers_are_valid_ids`.
            allowed_ledgers: DEFAULT_LEDGERS
                .iter()
                .filter_map(|known| Principal::from_text(known.canister_id).ok())
                .collect(),
        }
    }
}

/// Complete state of the Escrow canister for persistence.
#[derive(CandidType, Deserialize, Clone, Debug)]
pub struct StableState {
    pub config: Config,
    pub deals: BTreeMap<DealId, Deal>,
    pub next_deal_id: DealId,
    pub disputes: BTreeMap<DisputeId, Dispute>,
    pub next_dispute_id: DisputeId,
    pub arbitrators: BTreeMap<Principal, ArbitratorProfile>,
}

#[cfg(test)]
mod tests {
    use candid::Principal;

    use super::{Config, DEFAULT_LEDGERS};

    #[test]
    fn default_ledgers_are_valid_ids() {
        for known in &DEFAULT_LEDGERS {
            assert!(
                Principal::from_text(known.canister_id).is_ok(),
                "{} has an invalid canister id",
                known.name
            );
        }
    }

    #[test]
    fn default_config_accepts_every_default_ledger() {
        assert_eq!(
            Config::default().allowed_ledgers.len(),
            DEFAULT_LEDGERS.len()
        );
    }

    #[test]
    fn fees_follow_the_ledger_fee() {
        let config = Config {
            escrow_fee_multiplier: 2,
            creation_fee_multiplier: 3,
            ..Config::default()
        };
        // ICP-like ledger fee, then a ckETH-like one: the fee in tokens
        // follows each ledger's units.
        assert_eq!(config.fees_for(10_000), (20_000, 30_000));
        assert_eq!(
            config.fees_for(2_000_000_000_000),
            (4_000_000_000_000, 6_000_000_000_000)
        );
    }
}

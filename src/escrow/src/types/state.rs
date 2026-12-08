use std::collections::BTreeMap;

use candid::{CandidType, Deserialize, Principal};

use super::{
    arbitrator::ArbitratorProfile,
    deal::{Deal, DealId},
    dispute::{Dispute, DisputeConfig, DisputeId},
};

/// Default escrow service fee, in token base units. Calibrated to
/// `2 × ICP_LEDGER_FEE` (= `20_000` e8s for ICP). Used by
/// [`Config::default`] for fresh deployments that haven't been
/// admin-configured yet. Denominated in the deal's token; a ledger
/// whose units it does not suit carries its own fee in
/// [`AllowedLedger`].
pub const DEFAULT_ESCROW_FEE: u128 = 20_000;

/// Default anti-spam creation fee, in token base units. Same scale
/// as [`DEFAULT_ESCROW_FEE`] — symbolic deterrent calibrated to
/// `2 × ICP_LEDGER_FEE`. Pulled from the creator at `create_deal`
/// time on bound deals, routed to the controller-controlled
/// treasury subaccount, and never refunded. Tips don't pay this
/// (no bound counterparty to spam).
pub const DEFAULT_CREATION_FEE: u128 = 20_000;

/// The ICP ledger (`ryjl3-tyaaa-aaaaa-aaaba-cai`).
pub const ICP_LEDGER: Principal = Principal::from_slice(&[0, 0, 0, 0, 0, 0, 0, 2, 1, 1]);

/// The TESTICP ledger (`xafvr-biaaa-aaaai-aql5q-cai`): a faucet-minted
/// clone of ICP with the same decimals and fee, which the staging
/// frontend settles in.
pub const TESTICP_LEDGER: Principal = Principal::from_slice(&[0, 0, 0, 0, 1, 0, 130, 251, 1, 1]);

/// The ckBTC ledger (`mxzaz-hqaaa-aaaar-qaada-cai`): 8 decimals, ledger fee 10.
pub const CKBTC_LEDGER: Principal = Principal::from_slice(&[0, 0, 0, 0, 2, 48, 0, 6, 1, 1]);

/// The ckETH ledger (`ss2fx-dyaaa-aaaar-qacoq-cai`): 18 decimals, ledger fee
/// `2_000_000_000_000`.
pub const CKETH_LEDGER: Principal = Principal::from_slice(&[0, 0, 0, 0, 2, 48, 0, 157, 1, 1]);

/// The ckUSDC ledger (`xevnm-gaaaa-aaaar-qafnq-cai`): 6 decimals, ledger fee
/// `10_000`, so the defaults suit it.
pub const CKUSDC_LEDGER: Principal = Principal::from_slice(&[0, 0, 0, 0, 2, 48, 1, 91, 1, 1]);

/// An ICRC ledger a deal may settle in.
///
/// The default fees are in base units, so they mean very different
/// amounts on ledgers with other decimals. A ledger whose units they
/// do not suit carries its own fees here; `None` uses the default.
/// The defaults are twice the ICP ledger fee, and the overrides below
/// follow the same rule: twice the ledger's own transfer fee.
#[derive(CandidType, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct AllowedLedger {
    pub ledger: Principal,
    /// Overrides [`Config::escrow_fee`] for this ledger.
    pub escrow_fee: Option<u128>,
    /// Overrides [`Config::creation_fee`] for this ledger.
    pub creation_fee: Option<u128>,
}

impl AllowedLedger {
    /// A ledger that uses the default fees.
    #[must_use]
    pub const fn with_default_fees(ledger: Principal) -> Self {
        Self {
            ledger,
            escrow_fee: None,
            creation_fee: None,
        }
    }

    /// A ledger whose escrow and creation fees are both `fee`.
    #[must_use]
    pub const fn with_fees(ledger: Principal, fee: u128) -> Self {
        Self {
            ledger,
            escrow_fee: Some(fee),
            creation_fee: Some(fee),
        }
    }
}

/// The fees a deal on one ledger pays, defaults and overrides resolved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LedgerFees {
    pub escrow_fee: u128,
    pub creation_fee: u128,
}

/// Global configuration for the Escrow canister.
#[derive(CandidType, Deserialize, Clone, Debug)]
pub struct Config {
    /// Admin-tunable dispute parameters. Fallback is whole-struct
    /// (`update_config` replaces the entire `DisputeConfig` — there
    /// is no per-field "leave unchanged" merge mechanism).
    pub dispute_config: DisputeConfig,
    /// Per-deal escrow service fee, in the deal's token. Charged on
    /// every terminal state. Defaults to [`DEFAULT_ESCROW_FEE`].
    /// Snapshotted into each `Deal.fees.escrow_fee` at `create_deal`
    /// time; subsequent `update_config` changes do not retroactively
    /// alter in-flight deals.
    pub escrow_fee: u128,
    /// Per-deal anti-spam creation fee. Pulled from the creator at
    /// `create_deal` time on bound deals (recipient is `Some`) and
    /// routed to the canister's treasury subaccount. Tips
    /// (`recipient = None`) skip it entirely — there's no
    /// counterparty to spam-harass. Defaults to
    /// [`DEFAULT_CREATION_FEE`]. Snapshotted into each
    /// `Deal.fees.creation_fee` at create time; subsequent
    /// `update_config` changes do not retroactively alter
    /// in-flight deals.
    pub creation_fee: u128,
    /// ICRC ledgers a deal may settle in, each with its own fees when
    /// the defaults above do not suit its units. `create_deal` refuses
    /// any other ledger with `UnsupportedAsset` before calling it, so
    /// nobody can make the canister wait on a ledger that never answers
    /// or pass off a look-alike token. Defaults to ICP and TESTICP with
    /// the default fees, and ckBTC, ckETH and ckUSDC.
    pub allowed_ledgers: Vec<AllowedLedger>,
}

impl Config {
    /// The fees a deal on `ledger` pays, or `None` if the ledger is not
    /// accepted.
    #[must_use]
    pub fn ledger_fees(&self, ledger: Principal) -> Option<LedgerFees> {
        self.allowed_ledgers
            .iter()
            .find(|allowed| allowed.ledger == ledger)
            .map(|allowed| LedgerFees {
                escrow_fee: allowed.escrow_fee.unwrap_or(self.escrow_fee),
                creation_fee: allowed.creation_fee.unwrap_or(self.creation_fee),
            })
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            dispute_config: DisputeConfig::const_default(),
            escrow_fee: DEFAULT_ESCROW_FEE,
            creation_fee: DEFAULT_CREATION_FEE,
            allowed_ledgers: vec![
                AllowedLedger::with_default_fees(ICP_LEDGER),
                AllowedLedger::with_default_fees(TESTICP_LEDGER),
                AllowedLedger::with_fees(CKBTC_LEDGER, 20),
                AllowedLedger::with_fees(CKETH_LEDGER, 4_000_000_000_000),
                AllowedLedger::with_default_fees(CKUSDC_LEDGER),
            ],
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

    use super::{
        AllowedLedger, Config, LedgerFees, CKBTC_LEDGER, CKETH_LEDGER, CKUSDC_LEDGER,
        DEFAULT_CREATION_FEE, DEFAULT_ESCROW_FEE, ICP_LEDGER, TESTICP_LEDGER,
    };

    #[test]
    fn ledger_constants_match_their_canister_ids() {
        assert_eq!(
            ICP_LEDGER,
            Principal::from_text("ryjl3-tyaaa-aaaaa-aaaba-cai").unwrap()
        );
        assert_eq!(
            TESTICP_LEDGER,
            Principal::from_text("xafvr-biaaa-aaaai-aql5q-cai").unwrap()
        );
        assert_eq!(
            CKBTC_LEDGER,
            Principal::from_text("mxzaz-hqaaa-aaaar-qaada-cai").unwrap()
        );
        assert_eq!(
            CKETH_LEDGER,
            Principal::from_text("ss2fx-dyaaa-aaaar-qacoq-cai").unwrap()
        );
        assert_eq!(
            CKUSDC_LEDGER,
            Principal::from_text("xevnm-gaaaa-aaaar-qafnq-cai").unwrap()
        );
    }

    #[test]
    fn default_config_accepts_icp_testicp_and_the_ck_tokens() {
        let accepted: Vec<Principal> = Config::default()
            .allowed_ledgers
            .iter()
            .map(|a| a.ledger)
            .collect();
        assert_eq!(
            accepted,
            vec![
                ICP_LEDGER,
                TESTICP_LEDGER,
                CKBTC_LEDGER,
                CKETH_LEDGER,
                CKUSDC_LEDGER
            ]
        );
    }

    #[test]
    fn ledger_fees_use_the_defaults_without_an_override() {
        assert_eq!(
            Config::default().ledger_fees(TESTICP_LEDGER),
            Some(LedgerFees {
                escrow_fee: DEFAULT_ESCROW_FEE,
                creation_fee: DEFAULT_CREATION_FEE,
            })
        );
    }

    #[test]
    fn ledger_fees_use_the_override_of_the_ledger() {
        assert_eq!(
            Config::default().ledger_fees(CKBTC_LEDGER),
            Some(LedgerFees {
                escrow_fee: 20,
                creation_fee: 20,
            })
        );
    }

    #[test]
    fn ledger_fees_mix_an_override_with_the_default() {
        let config = Config {
            allowed_ledgers: vec![AllowedLedger {
                ledger: ICP_LEDGER,
                escrow_fee: Some(7),
                creation_fee: None,
            }],
            ..Config::default()
        };
        assert_eq!(
            config.ledger_fees(ICP_LEDGER),
            Some(LedgerFees {
                escrow_fee: 7,
                creation_fee: DEFAULT_CREATION_FEE,
            })
        );
    }

    #[test]
    fn ledger_fees_refuse_an_unlisted_ledger() {
        assert_eq!(
            Config::default().ledger_fees(Principal::from_slice(&[9])),
            None
        );
    }
}

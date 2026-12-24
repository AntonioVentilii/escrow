//! What a dispute costs, and who bears it.

use crate::{
    api::deals::errors::EscrowError,
    memory::get_dispute as load_dispute,
    types::{
        deal::DealFees,
        dispute::{DisputeConfig, DisputeId},
    },
};

/// Computes the arbitration fee from `amount`:
/// `max(MIN_FEE, amount * FEE_BPS / 10_000)`.
///
/// Saturating arithmetic — overflow on huge amounts is clamped to
/// `u128::MAX` rather than panicking.
///
/// Used at `create_deal` time inside
/// `services::deals::compute_deal_fees` to build the per-deal
/// snapshot. Dispute-resolution paths read the snapshotted value
/// via [`arbitration_fee_from_snapshot`] instead of recomputing
/// from a live `DisputeConfig`.
#[must_use]
pub fn compute_arbitration_fee(amount: u128, cfg: &DisputeConfig) -> u128 {
    let bps_fee = amount.saturating_mul(u128::from(cfg.arbitration_fee_bps)) / 10_000;
    bps_fee.max(cfg.arbitration_min_fee)
}

/// Returns the full arbitration fee (the panel pool) recovered from
/// a deal's snapshotted [`DealFees`].
///
/// Both halves of the dispute reserve are deposited at consent /
/// fund / create-3b time so the subaccount holds the full panel
/// pool by the time the deal reaches `Funded`. Reading from the snapshot (instead of
/// recomputing via `compute_arbitration_fee` against the live
/// `DisputeConfig`) is what makes RFC-002's "deal terms are a
/// contract at create time" promise enforceable: a controller-side
/// `update_config` between create and dispute open cannot rewrite
/// the dispute economics for in-flight deals.
#[must_use]
pub(super) fn arbitration_fee_from_snapshot(fees: &DealFees) -> u128 {
    fees.dispute_reserve_per_party.saturating_mul(2)
}

/// Splits the part of the dispute reserve the panel was not paid.
///
/// The panel pool is the two parties' reserves, never the deal
/// amount. Whatever the panel does not take (most of it on a
/// withdrawal, rounding dust on a verdict) goes back to the parties in equal halves, so nothing is
/// stranded in the deal subaccount. The odd unit goes to the
/// prevailing party, whose payout already absorbs the panel's ledger
/// fees.
///
/// Returns `(prevailing_share, other_share)`.
#[must_use]
pub(super) fn split_unused_reserve(arbitration_fee: u128, paid_to_panel: u128) -> (u128, u128) {
    let unused = arbitration_fee.saturating_sub(paid_to_panel);
    let other_share = unused / 2;
    (unused.saturating_sub(other_share), other_share)
}

/// Returns the ledger fees the panel payouts of `dispute_id` cost, each
/// as recorded when its transfer landed.
///
/// The ledger fee can change between two attempts of a resolution, so
/// the transfers an earlier attempt made are priced at the fee they
/// cost, not at `ledger_fee`. Pricing them at today's fee would leave
/// the prevailing payout larger than the subaccount (the retry never
/// closes) or smaller (a residue stays). The fee recorded for a
/// transfer whose reply was lost is the one of the attempt that landed
/// it, kept with the pending transfer ([`send_deal_payout`]). A payout
/// recorded without its fee, before `payout_ledger_fee` existed, is
/// priced at `ledger_fee`.
pub(super) fn paid_panel_ledger_fees(
    dispute_id: DisputeId,
    ledger_fee: u128,
) -> Result<u128, EscrowError> {
    let dispute = load_dispute(dispute_id).ok_or(EscrowError::DisputeNotFound)?;
    Ok(dispute
        .panel
        .iter()
        .filter(|m| m.paid_at_ns.is_some())
        .map(|m| m.payout_ledger_fee.unwrap_or(ledger_fee))
        .fold(0, u128::saturating_add))
}

#[cfg(test)]
mod tests {

    use super::{
        super::fixtures::*, arbitration_fee_from_snapshot, compute_arbitration_fee,
        split_unused_reserve,
    };
    use crate::{
        memory::with_dispute,
        types::{
            deal::DealFees,
            dispute::{DisputeConfig, DisputePhase},
        },
    };

    #[test]
    fn fee_uses_bps_when_above_min() {
        let cfg = DisputeConfig {
            arbitration_fee_bps: 500,
            arbitration_min_fee: 0,
            ..DisputeConfig::default()
        };
        assert_eq!(compute_arbitration_fee(1_000_000, &cfg), 50_000);
    }

    #[test]
    fn arbitration_fee_from_snapshot_doubles_per_party_reserve() {
        // The two reserves are the full panel pool by RFC-002
        // construction.
        let fees = DealFees {
            escrow_fee: 20_000,
            dispute_reserve_per_party: 30_000,
            withdraw_fee_pct: 25,
            ledger_fee_at_create: 10_000,
            creation_fee: 20_000,
        };
        assert_eq!(arbitration_fee_from_snapshot(&fees), 60_000);
    }

    #[test]
    fn split_unused_reserve_returns_everything_when_panel_is_unpaid() {
        assert_eq!(
            split_unused_reserve(50_000_000, 0),
            (25_000_000, 25_000_000)
        );
    }

    #[test]
    fn split_unused_reserve_leaves_nothing_when_panel_takes_the_pool() {
        assert_eq!(split_unused_reserve(60_000, 60_000), (0, 0));
    }

    #[test]
    fn split_unused_reserve_gives_the_odd_unit_to_the_prevailing_party() {
        // Three voters on a pool of 50_000_000 are paid 16_666_666 each.
        assert_eq!(split_unused_reserve(50_000_000, 49_999_998), (1, 1));
        assert_eq!(split_unused_reserve(50_000_001, 49_999_998), (2, 1));
    }

    #[test]
    fn split_unused_reserve_never_exceeds_the_reserve() {
        assert_eq!(split_unused_reserve(10, 20), (0, 0));
        let (prevailing, other) = split_unused_reserve(12_345, 2_000);
        assert_eq!(prevailing + other, 10_345);
    }

    #[test]
    fn arbitration_fee_helper_pins_value_against_live_config_drift() {
        // A deal whose fees were snapshotted at create time survives
        // a subsequent `update_config` that would otherwise change
        // the dispute economics. This is the property that keeps
        // RFC-002's "deal terms are a contract at create time"
        // promise enforceable: as long as the dispute service reads
        // the helper, it cannot drift back to the live config and
        // silently rewrite the panel pool for in-flight deals.
        let snapshot = DealFees {
            escrow_fee: 20_000,
            // Captured at create time when DC was 60_000 → DC/2 = 30_000.
            dispute_reserve_per_party: 30_000,
            withdraw_fee_pct: 25,
            ledger_fee_at_create: 10_000,
            creation_fee: 20_000,
        };
        // Admin bumps the fee policy AFTER the deal was created.
        let live_cfg_after_update = DisputeConfig {
            arbitration_fee_bps: 10_000,
            arbitration_min_fee: 0,
            ..DisputeConfig::default()
        };

        let from_snapshot = arbitration_fee_from_snapshot(&snapshot);
        let from_live_cfg = compute_arbitration_fee(1_000_000, &live_cfg_after_update);

        // The snapshot pins 60_000. A live recompute against the
        // post-update config would have charged 1_000_000 (100% bps).
        // Since the dispute service reads via the helper, the live
        // recompute is never observed.
        assert_eq!(from_snapshot, 60_000);
        assert_eq!(from_live_cfg, 1_000_000);
        assert_ne!(from_snapshot, from_live_cfg);
    }

    #[test]
    fn fee_uses_min_when_bps_falls_below() {
        let cfg = DisputeConfig {
            arbitration_fee_bps: 100,
            arbitration_min_fee: 10_000,
            ..DisputeConfig::default()
        };
        // 1_000 * 100 / 10_000 = 10. min_fee floor wins.
        assert_eq!(compute_arbitration_fee(1_000, &cfg), 10_000);
    }

    #[test]
    fn fee_saturates_on_huge_amounts() {
        let cfg = DisputeConfig {
            arbitration_fee_bps: 10_000,
            arbitration_min_fee: 0,
            ..DisputeConfig::default()
        };
        let fee = compute_arbitration_fee(u128::MAX, &cfg);
        // FEE_BPS=10000 => effectively 100% of amount, so huge inputs cap at u128::MAX/10000*10000
        // The point is that we don't panic on overflow.
        assert!(fee > 0);
    }

    #[test]
    fn paid_panel_ledger_fees_prices_each_payout_at_the_fee_it_cost() {
        let (_, arbs, dispute_id) =
            make_dispute_with_panel(50, 51, &[52, 53, 54, 55], DisputePhase::Voting, 100, 1_000);
        with_dispute(dispute_id, |d| {
            for m in &mut d.panel {
                if m.principal == arbs[0] {
                    m.paid_at_ns = Some(1);
                    m.payout_ledger_fee = Some(10_000);
                } else if m.principal == arbs[1] {
                    m.paid_at_ns = Some(2);
                    m.payout_ledger_fee = Some(5_000);
                } else if m.principal == arbs[2] {
                    // Paid before the fee was recorded.
                    m.paid_at_ns = Some(3);
                }
            }
        });

        // The unpaid seat costs nothing; the unrecorded one is priced at
        // the current fee.
        assert_eq!(
            super::paid_panel_ledger_fees(dispute_id, 7_000),
            Ok(10_000 + 5_000 + 7_000)
        );
    }
}

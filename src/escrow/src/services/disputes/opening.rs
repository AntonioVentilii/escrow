//! Opening a dispute.

use candid::Principal;

use super::{
    panel::{count_assignments, eligible_arbitrators, random_numbers, select_panel},
    queries::get,
};
use crate::{
    api::{deals::errors::EscrowError, disputes::results::DisputeView},
    ledger,
    memory::{get_deal, insert_new_dispute, lock_deal, with_deal, CONFIG},
    types::{
        deal::{Deal, DealId, DealStatus, Signature},
        dispute::{Dispute, DisputeConfig, DisputeOpening, DisputePhase, PanelMember},
    },
    validation,
};

/// Reads `Config::dispute_config`.
#[must_use]
pub fn load_dispute_config() -> DisputeConfig {
    CONFIG.with(|c| c.borrow().dispute_config.clone())
}

/// Opens a new dispute on `deal_id`, on behalf of `opener`.
///
/// On success: creates a `Dispute` with phase `Evidence`, transitions
/// the deal `Funded → Disputed`, sets `Deal.dispute = Some(dispute_id)`,
/// and increments `disputes_assigned` for each panel arbitrator.
///
/// `opening` says whether a party asked for it or the expiry sweep
/// dispatched an expired deal whose tally is `Mixed`. The sweep passes as
/// `opener` the party whose effective signature is `No`, so the record
/// shows who triggered arbitration.
///
/// Idempotent: calling `open` on a deal that's already `Disputed`
/// returns the existing `DisputeView`: the original deadlines are
/// preserved, not reset.
pub async fn open(
    opener: Principal,
    deal_id: DealId,
    now_ns: u64,
    opening: DisputeOpening,
) -> Result<DisputeView, EscrowError> {
    let deal = get_deal(deal_id).ok_or(EscrowError::NotFound)?;
    if validation::validate_can_open_dispute(&deal, opener, now_ns, opening)? {
        return get(opener, deal.dispute.ok_or(EscrowError::DisputeNotFound)?);
    }

    // The panel size the deal locked at create time wins over the
    // canister default, so `update_config` cannot grow or shrink the
    // panel of a deal already made.
    let cfg = load_dispute_config();
    let panel_size = deal.panel_size.unwrap_or(cfg.panel_size);
    let eligible = eligible_arbitrators(&deal, &cfg);
    let have = u32::try_from(eligible.len()).unwrap_or(u32::MAX);
    if have < panel_size {
        return Err(EscrowError::InsufficientArbitrators {
            need: panel_size,
            have,
        });
    }

    // Taken before the first `await`, in the message that read the deal,
    // so nothing can move the deal between the checks and the writes
    // below.
    let _lock = lock_deal(deal_id)?;

    let arbitration_fee = deal.fees.arbitration_fee();
    let ledger_fee = ledger::fee(deal.asset.as_icrc()?).await?;
    validate_dispute_headroom(&deal, panel_size, ledger_fee)?;

    let draws = random_numbers(panel_size as usize).await?;
    let panel = select_panel(eligible, &draws);

    let evidence_deadline_ns = now_ns.saturating_add(cfg.evidence_window_ns);
    let dispute = insert_new_dispute(|dispute_id| Dispute {
        id: dispute_id,
        deal_id,
        opened_by: opener,
        opened_at_ns: now_ns,
        phase: DisputePhase::Evidence,
        evidence_deadline_ns,
        voting_deadline_ns: evidence_deadline_ns.saturating_add(cfg.voting_window_ns),
        panel: panel.iter().copied().map(PanelMember::new).collect(),
        evidence: vec![],
        arbitration_fee,
        outcome: None,
        payer_withdraw_proposal: None,
        recipient_withdraw_proposal: None,
        unused_reserve_refund_tx: None,
        replaced_arbitrators: vec![],
    });

    with_deal(deal_id, |d| {
        d.status = DealStatus::Disputed;
        d.dispute = Some(dispute.id);
        d.awaiting_arbitrators_since_ns = None;
        d.updated_at_ns = Some(now_ns);
        d.updated_by = Some(opener);
        // Opening a dispute says the deal did not complete correctly, so
        // an opener who never signed is recorded as a `No`.
        if let Some(party) = d.party(opener) {
            let signature = d.signature_of_mut(party);
            if *signature == Signature::Empty {
                *signature = Signature::No;
            }
        }
    });
    count_assignments(&panel);

    Ok(DisputeView::for_viewer(&dispute, opener))
}

/// Refuses a dispute the deal cannot pay for: the amount must be above
/// what the dispute costs, or nothing is left to pay out.
fn validate_dispute_headroom(
    deal: &Deal,
    panel_size: u32,
    ledger_fee: u128,
) -> Result<(), EscrowError> {
    let costs = deal.fees.dispute_costs(ledger_fee, panel_size);
    if deal.amount <= costs {
        return Err(EscrowError::AmountTooSmallForArbitration {
            min: costs.saturating_add(1),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{load_dispute_config, validate_dispute_headroom};
    use crate::{
        api::deals::errors::EscrowError,
        types::{deal::Deal, dispute::DisputeConfig},
    };

    #[test]
    fn a_dispute_needs_one_unit_more_than_it_costs() {
        let mut deal = Deal::sample();
        let costs = deal.fees.dispute_costs(10_000, 3);
        deal.amount = costs;
        assert_eq!(
            validate_dispute_headroom(&deal, 3, 10_000),
            Err(EscrowError::AmountTooSmallForArbitration { min: costs + 1 })
        );
        deal.amount = costs + 1;
        assert_eq!(validate_dispute_headroom(&deal, 3, 10_000), Ok(()));
    }

    #[test]
    fn load_dispute_config_reads_canister_default() {
        let cfg = load_dispute_config();
        assert_eq!(cfg.panel_size, DisputeConfig::default().panel_size);
    }
}

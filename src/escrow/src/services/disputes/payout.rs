//! Paying what an outcome entitles, however it was reached.

use candid::Principal;
use ic_cdk::api::canister_self;

use super::{
    fees::{paid_panel_ledger_fees, split_unused_reserve},
    voting::outcome_to_deal_status,
};
use crate::{
    api::deals::errors::EscrowError,
    ledger::{self, send_deal_payout, send_deal_transfer, PayoutSize},
    memory::{get_dispute as load_dispute, with_deal, with_dispute},
    types::{
        deal::{Deal, DealId, DealStatus},
        dispute::{Dispute, DisputeId, DisputeOutcome, DisputePhase},
        ledger_types::{Account, TransferLeg},
    },
};

/// Pays everyone `outcome` entitles and closes the dispute: `pool` in
/// equal shares to `arbitrators`, the unused reserve to both parties,
/// the amount to the party that prevailed.
///
/// Every transfer is recorded as it lands, so a retry after a failure
/// sends only what is still owed. The caller holds the deal's lock.
pub(super) async fn resolve(
    deal: &Deal,
    dispute: &Dispute,
    arbitrators: &[Principal],
    pool: u128,
    outcome: DisputeOutcome,
    now_ns: u64,
) -> Result<Dispute, EscrowError> {
    let new_status = outcome_to_deal_status(&outcome);
    let prevailing = match new_status {
        DealStatus::ArbitratedSettled => deal.recipient.ok_or(EscrowError::NeitherPartySet)?,
        DealStatus::ArbitratedRefunded => deal.payer.ok_or(EscrowError::PayerNotSet)?,
        _ => {
            return Err(EscrowError::wrong_phase(
                "Voting (a majority)",
                "Voting (no majority)",
            ))
        }
    };

    let seats = arbitrators.len() as u128;
    let share = pool.checked_div(seats).unwrap_or(0);
    let ledger_fee = ledger::fee(deal.asset.as_icrc()?).await?;
    if share > 0 {
        pay_panel(deal.id, dispute, arbitrators, share, now_ns).await?;
    }

    // The panel is paid out of the reserves, so the prevailing party
    // gets the full amount plus its half of whatever reserve the panel
    // did not take, minus the ledger fees of the panel transfers and of
    // its own.
    let (prevailing_reserve_share, other_reserve_share) =
        split_unused_reserve(dispute.arbitration_fee, seats.saturating_mul(share));
    let prevailing_payout = deal
        .amount
        .saturating_add(prevailing_reserve_share)
        .saturating_sub(paid_panel_ledger_fees(dispute.id, ledger_fee)?)
        .saturating_sub(ledger_fee);
    if prevailing_payout == 0 {
        return Err(EscrowError::AmountTooSmallForArbitration {
            min: deal.amount.saturating_add(1),
        });
    }

    refund_unused_reserve(
        deal,
        dispute.id,
        prevailing,
        other_reserve_share,
        ledger_fee,
    )
    .await?;
    let payout_block = send_deal_payout(
        deal.id,
        TransferLeg::DisputePayout,
        Account::of(prevailing),
        prevailing_payout,
        PayoutSize::AtMostBalance,
    )
    .await?
    .block_index;

    with_deal(deal.id, |d| {
        if new_status == DealStatus::ArbitratedSettled {
            d.settled_at_ns = Some(now_ns);
            d.payout_tx = Some(payout_block);
        } else {
            d.refunded_at_ns = Some(now_ns);
            d.refund_tx = Some(payout_block);
        }
        d.status = new_status;
        d.updated_at_ns = Some(now_ns);
        d.updated_by = Some(canister_self());
    });
    with_dispute(dispute.id, |d| {
        d.phase = DisputePhase::Resolved;
        d.outcome = Some(outcome);
        d.clone()
    })
    .ok_or(EscrowError::DisputeNotFound)
}

/// Pays `share` to each seat held by one of `arbitrators`, skipping the
/// seats an earlier attempt already paid.
async fn pay_panel(
    deal_id: DealId,
    dispute: &Dispute,
    arbitrators: &[Principal],
    share: u128,
    now_ns: u64,
) -> Result<(), EscrowError> {
    let owed = dispute
        .panel
        .iter()
        .filter(|m| m.paid_at_ns.is_none() && arbitrators.contains(&m.principal));
    for member in owed {
        let paid = send_deal_payout(
            deal_id,
            TransferLeg::ArbitratorFee,
            Account::of(member.principal),
            share,
            PayoutSize::Exact,
        )
        .await?;
        with_dispute(dispute.id, |d| {
            if let Some(m) = d.panel.iter_mut().find(|m| m.principal == member.principal) {
                m.paid_at_ns = Some(now_ns);
                m.payout_tx = Some(paid.block_index);
                m.payout_ledger_fee = Some(paid.ledger_fee);
            }
        });
    }
    Ok(())
}

/// Returns the non-prevailing party's share of the unused reserve.
///
/// Runs before the prevailing payout and records its block on the
/// dispute, so a retried resolution skips it instead of paying it
/// twice. A share that does not cover the ledger fee stays in the
/// subaccount as dust.
async fn refund_unused_reserve(
    deal: &Deal,
    dispute_id: DisputeId,
    prevailing: Principal,
    other_share: u128,
    ledger_fee: u128,
) -> Result<(), EscrowError> {
    let already_refunded = load_dispute(dispute_id)
        .ok_or(EscrowError::DisputeNotFound)?
        .unused_reserve_refund_tx
        .is_some();
    let refund = other_share.saturating_sub(ledger_fee);
    if already_refunded || refund == 0 {
        return Ok(());
    }
    let other = if deal.payer == Some(prevailing) {
        deal.recipient.ok_or(EscrowError::NeitherPartySet)?
    } else {
        deal.payer.ok_or(EscrowError::PayerNotSet)?
    };
    let block_index = send_deal_transfer(
        deal.id,
        TransferLeg::UnusedReserveReturn,
        None,
        Account::of(other),
        refund,
    )
    .await?;
    with_dispute(dispute_id, |d| {
        d.unused_reserve_refund_tx = Some(block_index);
    });
    Ok(())
}

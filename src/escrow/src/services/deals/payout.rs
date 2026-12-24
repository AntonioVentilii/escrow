//! Paying out a funded deal, without a panel.

use candid::Principal;
use ic_cdk::api::time;

use super::queries::view;
use crate::{
    api::deals::{errors::EscrowError, results::DealView},
    ledger::{self, send_deal_payout, send_deal_transfer, PayoutSize},
    memory::{get_deal as load_deal, lock_deal, with_deal},
    types::{
        deal::{Consent, Deal, DealId, DealStatus, PendingPayout},
        ledger_types::{Account, TransferLeg},
    },
    validation,
};

/// Pays the outcome a `Funded` deal can no longer leave
/// ([`validation::decided_outcome`]): both parties signed the same and the
/// payout could not start, its first transfer is still unanswered, or it
/// stopped halfway. Also resends the payout of a tip claim that got no
/// answer. Returns `None` when there is no payout to finish.
///
/// The outcome is already decided and may be paid in part, so anyone
/// may push it to the end: `accept_deal`, `reclaim_deal`, a repeated
/// signature and the expiry sweep call this before their own checks. The
/// recorded first transfer is not repeated, and a tip's recorded payout is
/// resent to its claimer ([`validation::pending_tip_claimer`]) rather than
/// refunded, since it may have landed.
///
/// Only a `Funded` deal's payout is finished here. A `Created` deal
/// with a payout recorded is a cancel or reject stopped halfway, which
/// only the same `cancel_deal` / `reject_deal` finishes, so the other
/// endpoints run their own checks on it.
pub(crate) async fn finish_pending_payout(
    deal_id: DealId,
    caller: Principal,
) -> Option<Result<DealView, EscrowError>> {
    let deal = load_deal(deal_id)?;
    if let Some(claimer) = validation::pending_tip_claimer(&deal) {
        let _lock = match lock_deal(deal_id) {
            Ok(lock) => lock,
            Err(err) => return Some(Err(err)),
        };
        return Some(execute_accept(deal_id, &deal, claimer).await);
    }
    let target = validation::decided_outcome(&deal)?;
    if deal.status != DealStatus::Funded {
        return None;
    }
    let _lock = match lock_deal(deal_id) {
        Ok(lock) => lock,
        Err(err) => return Some(Err(err)),
    };
    Some(match target {
        DealStatus::Settled => match deal.recipient {
            Some(recipient) => execute_accept(deal_id, &deal, recipient).await,
            None => Err(EscrowError::NeitherPartySet),
        },
        target => execute_refund(deal_id, &deal, caller, target).await,
    })
}

/// Returns the block index of the first transfer of a two-transfer
/// payout towards `target`: the one recorded by an earlier attempt, or
/// `None` if no attempt got that far. Errors when an earlier attempt
/// recorded a payout towards a different outcome.
pub(super) fn recorded_first_transfer(
    deal_id: DealId,
    target: &DealStatus,
) -> Result<Option<u128>, EscrowError> {
    match load_deal(deal_id).and_then(|d| d.pending_payout) {
        None => Ok(None),
        Some(p) if &p.target_status == target => Ok(Some(p.first_tx)),
        Some(p) => Err(EscrowError::InvalidState {
            expected: format!("payout to {:?}", p.target_status),
            actual: format!("payout to {target:?}"),
        }),
    }
}

/// Records the first transfer of a two-transfer payout, so that a
/// retry after a failed second transfer does not repeat it.
pub(super) fn record_first_transfer(
    deal_id: DealId,
    target: DealStatus,
    first_tx: u128,
    actor: Principal,
    now: u64,
) {
    with_deal(deal_id, |d| {
        d.pending_payout = Some(PendingPayout {
            target_status: target,
            first_tx,
        });
        d.updated_at_ns = Some(now);
        d.updated_by = Some(actor);
    });
}

/// Settles a `Funded` deal: the recipient gets the amount.
pub(crate) async fn execute_accept(
    deal_id: DealId,
    deal: &Deal,
    recipient: Principal,
) -> Result<DealView, EscrowError> {
    let payout = Payout {
        target: DealStatus::Settled,
        main: (TransferLeg::SettlementPayout, recipient),
        reserve_return: (TransferLeg::SettlementReserveReturn, deal.payer),
    };
    pay_out(deal_id, deal, payout, recipient).await
}

/// Returns the amount of a `Funded` deal to the payer and ends it in
/// `target`: `Refunded` for an expired tip, `Aborted` when both parties
/// signed `No`. The two share the whole fan-out.
pub(crate) async fn execute_refund(
    deal_id: DealId,
    deal: &Deal,
    actor: Principal,
    target: DealStatus,
) -> Result<DealView, EscrowError> {
    let payer = deal.payer.ok_or(EscrowError::PayerNotSet)?;
    let payout = Payout {
        target,
        main: (TransferLeg::RefundPayout, payer),
        reserve_return: (TransferLeg::RefundReserveReturn, deal.recipient),
    };
    pay_out(deal_id, deal, payout, actor).await
}

/// How a `Funded` deal ends without a panel.
struct Payout {
    target: DealStatus,
    /// Who gets the amount, with its own reserve.
    main: (TransferLeg, Principal),
    /// Who gets only its reserve back. Nobody on a tip.
    reserve_return: (TransferLeg, Option<Principal>),
}

/// Sends the two transfers of `payout` and flips the deal to its target
/// status. The caller holds the per-deal lock.
///
/// RFC-002 § Q5: the subaccount holds `amount + DC`. The main transfer
/// takes `amount − EF + DC/2` and the reserve return `DC/2`, the ledger
/// fee of each included, which leaves `EF`.
async fn pay_out(
    deal_id: DealId,
    deal: &Deal,
    payout: Payout,
    actor: Principal,
) -> Result<DealView, EscrowError> {
    // `deal` may have been read before the lock was taken. Another call
    // may have concluded the deal since, and then its outcome stands: no
    // money moves twice.
    let current = load_deal(deal_id).ok_or(EscrowError::NotFound)?;
    if current.status != DealStatus::Funded {
        return Ok(DealView::from(&current));
    }

    let ledger_fee = ledger::fee(deal.asset.as_icrc()?).await?;
    let reserve = deal.fees.dispute_reserve_per_party;
    let (main_leg, main_to) = payout.main;

    // The two transfers are not atomic. The first is recorded on the
    // deal before the second runs, so a retry after a failed second
    // transfer skips it instead of paying it twice.
    let main_tx = if let Some(tx) = recorded_first_transfer(deal_id, &payout.target)? {
        tx
    } else {
        let amount = deal
            .amount
            .saturating_sub(deal.fees.escrow_fee)
            .saturating_add(reserve)
            .saturating_sub(ledger_fee);
        let tx = send_deal_transfer(deal_id, main_leg, None, Account::of(main_to), amount).await?;
        if payout.target == DealStatus::Settled {
            // A tip's claimer is bound only with the payout that landed:
            // bound before it, a failed payout would leave the tip looking
            // like a two-party deal, routed to the signature tally on the
            // next claim. Until then the claim in flight is the
            // `pending_transfer` record (`validation::pending_tip_claimer`).
            with_deal(deal_id, |d| {
                d.recipient.get_or_insert(main_to);
                d.recipient_consent = Consent::Accepted;
            });
        }
        record_first_transfer(deal_id, payout.target.clone(), tx, actor, time());
        tx
    };

    let reserve_refund = reserve.saturating_sub(ledger_fee);
    if let (true, (leg, Some(to))) = (reserve_refund > 0, payout.reserve_return) {
        // A retry of the first transfer pays the fee of today out of a sum
        // made with an older one, so less than the reserve may be left.
        let size = PayoutSize::AtMostBalance;
        send_deal_payout(deal_id, leg, Account::of(to), reserve_refund, size).await?;
    }

    let concluded_at = time();
    with_deal(deal_id, |d| {
        if payout.target == DealStatus::Settled {
            d.settled_at_ns = Some(concluded_at);
            d.payout_tx = Some(main_tx);
        } else {
            d.refunded_at_ns = Some(concluded_at);
            d.refund_tx = Some(main_tx);
        }
        d.status = payout.target;
        d.pending_payout = None;
        d.updated_at_ns = Some(concluded_at);
        d.updated_by = Some(actor);
    });
    view(deal_id)
}

//! Ending a deal before it is funded, and returning the deposits.

use candid::Principal;
use ic_cdk::api::time;

use super::{
    payout::{record_first_transfer, recorded_first_transfer},
    queries::view,
};
use crate::{
    api::deals::{errors::EscrowError, results::DealView},
    ledger::{self, send_deal_payout, send_deal_transfer, PayoutSize},
    memory::{get_deal as load_deal, lock_deal, with_deal},
    subaccounts::deal_account,
    types::{
        deal::{Consent, Deal, DealId, DealStatus, Party},
        ledger_types::{Account, TransferLeg},
    },
    validation,
};

pub async fn cancel(caller: Principal, deal_id: DealId, now: u64) -> Result<DealView, EscrowError> {
    let deal = load_deal(deal_id).ok_or(EscrowError::NotFound)?;

    let already_cancelled = validation::validate_can_cancel(&deal, caller)?;

    let _lock = lock_deal(deal_id)?;
    if already_cancelled {
        // A create whose creation fee failed is cancelled with the
        // creator's deposit recorded, and its refund may have failed
        // too: cancelling again is how that deposit comes back.
        return_cancelled_deposit(deal_id, caller).await?;
        return view(deal_id);
    }
    execute_terminate(deal_id, caller, now, DealStatus::Cancelled).await
}

pub async fn reject(caller: Principal, deal_id: DealId, now: u64) -> Result<DealView, EscrowError> {
    let deal = load_deal(deal_id).ok_or(EscrowError::NotFound)?;

    let party = validation::validate_can_reject(&deal, caller)?;

    let _lock = lock_deal(deal_id)?;
    execute_terminate_with_reject(deal_id, caller, now, party).await
}

/// Returns the creator's create-time deposit recorded on a deal that
/// `create_deal` cancelled (`Deal::unreturned_create_deposit`), minus
/// one ledger fee, and clears the record. The caller holds the
/// per-deal lock.
///
/// Only the recorded deposit is ever sent, and never more than the
/// subaccount holds. A deal cancelled any other way records nothing,
/// so nothing moves: money left in its subaccount (such as money
/// anyone sent to it directly) cannot be attributed and stays there. A
/// counterparty deposit whose `consent_deal` reply was lost is not in
/// that case: the cancel or reject that ended the deal returned it
/// (see `count_unanswered_deposit`). The retry is idempotent: the refund
/// goes through `send_deal_transfer`, so a retry after a lost reply
/// resends the same recorded transaction, a successful refund clears
/// the record, and an empty subaccount (a deposit that never landed,
/// or a refund that took it all) clears it too, with any record of
/// this leg still waiting.
pub(super) async fn return_cancelled_deposit(
    deal_id: DealId,
    actor: Principal,
) -> Result<(), EscrowError> {
    let deal = load_deal(deal_id).ok_or(EscrowError::NotFound)?;
    let Some(deposit) = deal.unreturned_create_deposit else {
        return Ok(());
    };
    if deal.status != DealStatus::Cancelled {
        return Ok(());
    }
    let token_ledger = deal.asset.as_icrc()?;
    let balance = ledger::balance_of(token_ledger, deal_account(&deal)).await?;
    if balance == 0 {
        with_deal(deal_id, |d| {
            d.unreturned_create_deposit = None;
            if d.pending_transfer
                .as_ref()
                .is_some_and(|p| p.leg == TransferLeg::CreatorDepositReturn)
            {
                d.pending_transfer = None;
            }
        });
        return Ok(());
    }
    let ledger_fee = ledger::fee(token_ledger).await?;
    let Some(refund) = create_deposit_refund(deposit, balance, ledger_fee) else {
        return Ok(());
    };
    let refund_tx = send_deal_transfer(
        deal_id,
        TransferLeg::CreatorDepositReturn,
        None,
        Account::of(deal.created_by),
        refund,
    )
    .await?;
    let refunded_at = time();
    with_deal(deal_id, |d| {
        d.unreturned_create_deposit = None;
        d.refund_tx = Some(refund_tx);
        d.refunded_at_ns = Some(refunded_at);
        d.updated_at_ns = Some(refunded_at);
        d.updated_by = Some(actor);
    });
    Ok(())
}

/// What returning the recorded create-time `deposit` sends to the
/// creator: never more than the deposit, even when the subaccount holds
/// more, nor more than it holds, minus the ledger fee.
fn create_deposit_refund(deposit: u128, balance: u128, ledger_fee: u128) -> Option<u128> {
    ledger::amount_after_fee(deposit.min(balance), ledger_fee)
}

/// Returns the deposits made on a `Created` deal and flips the status
/// to the supplied terminal (`Cancelled` or `Rejected`). The caller
/// holds the per-deal lock.
///
/// In the commit-at-first-action model, `Consent::Accepted` means the
/// party has deposited its obligation, at `create_deal` as the creator
/// or at `consent_deal` as the counterparty: the payer `amount + DC/2`,
/// the recipient `DC/2`. Each gets it back minus one outgoing ledger
/// fee. A counterparty deposit whose `consent_deal` reply was lost is
/// counted first (see [`count_unanswered_deposit`]), so it comes back
/// too.
///
/// The operator does NOT take `escrow_fee` on a pre-funding
/// termination: `cancel_deal` / `reject_deal` are callable by either
/// party, so charging `EF` to whatever's in the subaccount would
/// unfairly penalise the non-rejecting side. The operator's revenue
/// model fires only on the post-funding terminal states reached
/// without arbitration (`Settled`, `Refunded`, `Aborted`); an
/// arbitrated outcome pays the panel from the reserves instead. The
/// `creation_fee` is already in the
/// treasury subaccount and stays there (forfeited by design).
///
/// The payer's return and the recipient's are two transfers, not
/// atomic with each other. The payer's is recorded in `pending_payout`
/// as soon as it lands, as in [`execute_accept`], so a retry of the
/// same call after a failed recipient return skips it and sends only
/// what is still owed. A retry through the other call (a reject after
/// a cancel stopped halfway, or the reverse) is refused, so the deal
/// ends in the status its first return was sent for.
async fn execute_terminate(
    deal_id: DealId,
    caller: Principal,
    now: u64,
    new_status: DealStatus,
) -> Result<DealView, EscrowError> {
    // The caller validated a snapshot taken before it locked the deal.
    // Nothing can change the deal in between today, but a refund sent
    // to a deal that is no longer `Created` would never be followed by
    // the status flip below, so the status is checked again under the
    // lock before any money moves.
    let current = load_deal(deal_id).ok_or(EscrowError::NotFound)?;
    match current.status {
        DealStatus::Created => {}
        ref status if *status == new_status => return Ok(DealView::from(&current)),
        ref status => return Err(EscrowError::wrong_status("Created", status)),
    }
    let payer_refund_tx = recorded_first_transfer(deal_id, &new_status)?;
    count_unanswered_deposit(deal_id, caller, now).await?;
    let deal = load_deal(deal_id).ok_or(EscrowError::NotFound)?;
    let reserve = deal.fees.dispute_reserve_per_party;
    let (payer_refund_to, recipient_refund_to) = termination_depositors(&deal);
    // A reserve that did not even cover the ledger fee at create stays in
    // the subaccount, as when a payout ends the deal, instead of keeping the
    // deal open until the ledger lowers its fee.
    let recipient_refund_to =
        recipient_refund_to.filter(|_| reserve > deal.fees.ledger_fee_at_create);

    if payer_refund_to.is_some() || recipient_refund_to.is_some() {
        let ledger_fee = ledger::fee(deal.asset.as_icrc()?).await?;

        if let (Some(payer), None) = (payer_refund_to, payer_refund_tx) {
            let refund = deal
                .amount
                .saturating_add(reserve)
                .saturating_sub(ledger_fee);
            if refund > 0 {
                let tx = send_deal_transfer(
                    deal_id,
                    TransferLeg::PayerDepositReturn,
                    None,
                    Account::of(payer),
                    refund,
                )
                .await?;
                record_first_transfer(deal_id, new_status.clone(), tx, caller, time());
            }
        }

        if let Some(recipient) = recipient_refund_to {
            // `checked_sub` so a `reserve < ledger_fee` (the ledger
            // raised its fee past the reserve after create) surfaces
            // explicitly instead of silently confiscating the
            // receiver's deposit. The payer's return above is
            // recorded by then, so a retry once the fee allows it
            // sends only this one.
            let refund = reserve.checked_sub(ledger_fee).ok_or_else(|| {
                EscrowError::ValidationError(format!(
                    "reserve ({reserve}) too small to cover ledger_fee ({ledger_fee}); \
                     refund would underflow",
                ))
            })?;
            if refund > 0 {
                // As in `pay_out`: a retried first return may have paid a
                // higher fee than its sum was made with.
                send_deal_payout(
                    deal_id,
                    TransferLeg::RecipientDepositReturn,
                    Account::of(recipient),
                    refund,
                    PayoutSize::AtMostBalance,
                )
                .await?;
            }
        }
    }

    with_deal(deal_id, |d| {
        if d.status == DealStatus::Created {
            d.status = new_status;
            d.pending_payout = None;
            d.updated_at_ns = Some(now);
            d.updated_by = Some(caller);
        }
    });

    view(deal_id)
}

/// The parties a cancel or reject of `deal` returns a deposit to, as
/// `(payer, recipient)`: each is set when that party is bound and its
/// consent is `Accepted`, which means it deposited. The recipient's
/// deposit is the dispute reserve, so there is nothing to return to it
/// when the reserve is zero.
fn termination_depositors(deal: &Deal) -> (Option<Principal>, Option<Principal>) {
    let payer = match (&deal.payer_consent, deal.payer) {
        (Consent::Accepted, Some(payer)) => Some(payer),
        _ => None,
    };
    let recipient = match (&deal.recipient_consent, deal.recipient) {
        (Consent::Accepted, Some(recipient)) if deal.fees.dispute_reserve_per_party > 0 => {
            Some(recipient)
        }
        _ => None,
    };
    (payer, recipient)
}

/// Settles a `consent_deal` deposit whose outcome the deal never
/// stored (its reply was lost, so `pending_transfer` still holds it and
/// the consent stayed `Pending`), before a cancel or reject returns the
/// deposits.
///
/// The deal subaccount balance decides, as for any record another leg
/// finds (`ledger::recorded_transfer_landed`). If the deposit landed,
/// the depositor's consent becomes `Accepted`, so the termination
/// returns it with the other party's; if it did not, nothing is owed.
/// Either way the record is dropped in the same message, so a retry of
/// the termination finds the outcome on the deal.
async fn count_unanswered_deposit(
    deal_id: DealId,
    caller: Principal,
    now: u64,
) -> Result<(), EscrowError> {
    let deal = load_deal(deal_id).ok_or(EscrowError::NotFound)?;
    let Some(pending) = deal
        .pending_transfer
        .as_ref()
        .filter(|p| p.leg == TransferLeg::CounterpartyDeposit)
    else {
        return Ok(());
    };
    let Some(depositor) = pending.from.as_ref().map(|from| from.owner) else {
        return Ok(());
    };
    let balance = ledger::balance_of(deal.asset.as_icrc()?, deal_account(&deal)).await?;
    let landed = ledger::recorded_transfer_landed(pending, balance);
    with_deal(deal_id, |d| {
        d.pending_transfer = None;
        if landed {
            record_landed_deposit(d, depositor, caller, now);
        }
    });
    Ok(())
}

/// Marks `depositor`'s consent `Accepted` on a `Created` deal whose
/// `consent_deal` deposit landed without the consent being stored. A
/// principal that is not a party changes nothing.
fn record_landed_deposit(deal: &mut Deal, depositor: Principal, actor: Principal, now: u64) {
    let Some(party) = deal.party(depositor) else {
        return;
    };
    *deal.consent_of_mut(party) = Consent::Accepted;
    deal.updated_at_ns = Some(now);
    deal.updated_by = Some(actor);
}

async fn execute_terminate_with_reject(
    deal_id: DealId,
    caller: Principal,
    now: u64,
    party: Party,
) -> Result<DealView, EscrowError> {
    execute_terminate(deal_id, caller, now, DealStatus::Rejected).await?;
    with_deal(deal_id, |d| {
        *d.consent_of_mut(party) = Consent::Rejected;
    });
    // Read again so the reply shows the rejection just stored.
    view(deal_id)
}

#[cfg(test)]
mod tests {

    use super::{
        super::{
            fixtures::*,
            payout::{record_first_transfer, recorded_first_transfer},
        },
        create_deposit_refund, record_landed_deposit, termination_depositors,
    };
    use crate::{
        api::deals::errors::EscrowError,
        memory::{get_deal, with_deal},
        types::deal::{Consent, Deal, DealStatus, PendingPayout},
    };

    fn store_bound(payer_consent: Consent, recipient_consent: Consent, reserve: u128) -> Deal {
        let deal = store_deal(
            Some(test_principal(1)),
            Some(test_principal(2)),
            DealStatus::Created,
            payer_consent,
            recipient_consent,
        );
        with_deal(deal.id, |d| d.fees.dispute_reserve_per_party = reserve);
        get_deal(deal.id).unwrap()
    }

    #[test]
    fn termination_returns_a_deposit_to_each_party_that_consented() {
        let both = store_bound(Consent::Accepted, Consent::Accepted, 500);
        assert_eq!(
            termination_depositors(&both),
            (Some(test_principal(1)), Some(test_principal(2)))
        );
        let payer_only = store_bound(Consent::Accepted, Consent::Pending, 500);
        assert_eq!(
            termination_depositors(&payer_only),
            (Some(test_principal(1)), None)
        );
        let recipient_only = store_bound(Consent::Pending, Consent::Accepted, 500);
        assert_eq!(
            termination_depositors(&recipient_only),
            (None, Some(test_principal(2)))
        );
    }

    #[test]
    fn termination_returns_nothing_to_a_recipient_without_a_reserve() {
        let deal = store_bound(Consent::Accepted, Consent::Accepted, 0);
        assert_eq!(
            termination_depositors(&deal),
            (Some(test_principal(1)), None)
        );
    }

    #[test]
    fn termination_returns_nothing_to_an_unbound_party() {
        let tip = store_tip(test_principal(1));
        with_deal(tip.id, |d| d.recipient_consent = Consent::Accepted);
        let tip = get_deal(tip.id).unwrap();
        assert_eq!(
            termination_depositors(&tip),
            (Some(test_principal(1)), None)
        );
    }

    #[test]
    fn a_landed_consent_deposit_counts_as_the_depositor_s_consent() {
        let mut deal = store_bound(Consent::Accepted, Consent::Pending, 500);
        record_landed_deposit(&mut deal, test_principal(2), test_principal(1), 7);
        assert_eq!(deal.recipient_consent, Consent::Accepted);
        assert_eq!(deal.payer_consent, Consent::Accepted);
        assert_eq!(deal.updated_at_ns, Some(7));
        assert_eq!(deal.updated_by, Some(test_principal(1)));

        let mut deal = store_bound(Consent::Pending, Consent::Accepted, 500);
        record_landed_deposit(&mut deal, test_principal(1), test_principal(2), 7);
        assert_eq!(deal.payer_consent, Consent::Accepted);
    }

    #[test]
    fn a_landed_deposit_from_a_stranger_changes_nothing() {
        let mut deal = store_bound(Consent::Accepted, Consent::Pending, 500);
        record_landed_deposit(&mut deal, test_principal(9), test_principal(1), 7);
        assert_eq!(deal.payer_consent, Consent::Accepted);
        assert_eq!(deal.recipient_consent, Consent::Pending);
        assert_eq!(deal.updated_at_ns, None);
    }

    #[test]
    fn a_recorded_termination_return_is_found_by_the_same_call_only() {
        let deal = store_bound(Consent::Accepted, Consent::Accepted, 500);
        assert_eq!(
            recorded_first_transfer(deal.id, &DealStatus::Cancelled),
            Ok(None)
        );

        record_first_transfer(deal.id, DealStatus::Cancelled, 42, test_principal(1), 7);

        assert_eq!(
            get_deal(deal.id).unwrap().pending_payout,
            Some(PendingPayout {
                target_status: DealStatus::Cancelled,
                first_tx: 42,
            })
        );
        assert_eq!(
            recorded_first_transfer(deal.id, &DealStatus::Cancelled),
            Ok(Some(42))
        );
        assert!(matches!(
            recorded_first_transfer(deal.id, &DealStatus::Rejected),
            Err(EscrowError::InvalidState { .. })
        ));
    }

    #[test]
    fn create_deposit_refund_leaves_what_is_beyond_the_deposit() {
        // A counterparty deposit next to the creator's stays put.
        assert_eq!(
            create_deposit_refund(25_000_000, 50_000_000, 10_000),
            Some(24_990_000)
        );
    }

    #[test]
    fn create_deposit_refund_sends_no_more_than_the_subaccount_holds() {
        assert_eq!(
            create_deposit_refund(25_000_000, 1_000_000, 10_000),
            Some(990_000)
        );
        assert_eq!(create_deposit_refund(25_000_000, 10_000, 10_000), None);
        assert_eq!(create_deposit_refund(25_000_000, 0, 10_000), None);
    }
}

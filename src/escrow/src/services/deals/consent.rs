//! The other party accepting a deal, with its deposit.

use candid::Principal;

use super::queries::view;
use crate::{
    api::deals::{errors::EscrowError, results::DealView},
    ledger::send_deal_transfer,
    memory::{get_deal as load_deal, lock_deal, with_deal},
    subaccounts::deal_account,
    types::{
        deal::{Consent, Deal, DealId, DealStatus, Party},
        ledger_types::{Account, TransferLeg},
    },
    validation,
};

pub async fn consent(
    caller: Principal,
    deal_id: DealId,
    now: u64,
) -> Result<DealView, EscrowError> {
    let deal = load_deal(deal_id).ok_or(EscrowError::NotFound)?;

    let party = validation::validate_can_consent(&deal, caller, now)?;

    // A second call must not pull a second deposit, which a generous
    // allowance would let through.
    if *deal.consent_of(party) == Consent::Accepted {
        if holds_both_deposits(&deal) && deal.expires_at_ns > now {
            let _lock = lock_deal(deal_id)?;
            record_consent(deal_id, caller, party, now);
            return view(deal_id);
        }
        return Ok(DealView::from(&deal));
    }

    let _lock = lock_deal(deal_id)?;
    execute_counterparty_consent(deal_id, &deal, caller, party, now).await
}

/// Pulls what the counterparty owes (`DC/2` from a recipient, `amount +
/// DC/2` from a payer) and makes the deal `Funded` once both parties have
/// consented.
///
/// When the ledger fails, the deal stays `Created` with the consent still
/// `Pending`, so the caller can fix its approval and try again.
async fn execute_counterparty_consent(
    deal_id: DealId,
    deal: &Deal,
    caller: Principal,
    party: Party,
    now: u64,
) -> Result<DealView, EscrowError> {
    let reserve = deal.fees.dispute_reserve_per_party;
    let pull = match party {
        Party::Payer => deal.amount.saturating_add(reserve),
        Party::Recipient => reserve,
    };

    if pull > 0 {
        send_deal_transfer(
            deal_id,
            TransferLeg::CounterpartyDeposit,
            Some(Account::of(caller)),
            deal_account(deal),
            pull,
        )
        .await
        .map_err(|_| EscrowError::DisputeReserveRequired)?;
    } else if let Some(pending) = &deal.pending_transfer {
        // Sending a deposit checks what became of an earlier transfer. With
        // none to send, a cancel whose return may have landed must finish
        // first, or the deal would be `Funded` and empty.
        return Err(EscrowError::InvalidState {
            expected: format!("the {:?} transfer to finish", pending.leg),
            actual: "no deposit to make".to_owned(),
        });
    }

    record_consent(deal_id, caller, party, now);
    view(deal_id)
}

/// Whether `deal` waits only to be marked `Funded`: a cancel or a reject
/// found the deposit of a `consent_deal` whose reply was lost, stored that
/// consent, and stopped before it returned anything.
fn holds_both_deposits(deal: &Deal) -> bool {
    deal.status == DealStatus::Created
        && deal.payer_consent == Consent::Accepted
        && deal.recipient_consent == Consent::Accepted
        && deal.pending_transfer.is_none()
        && deal.pending_payout.is_none()
}

/// Stores the consent of `party`, and makes the deal `Funded` when it is the
/// second one. `funding_tx` stays `None`: the funds came in two transfers,
/// at `create_deal` and at `consent_deal`.
fn record_consent(deal_id: DealId, caller: Principal, party: Party, now: u64) {
    with_deal(deal_id, |d| {
        *d.consent_of_mut(party) = Consent::Accepted;
        d.updated_at_ns = Some(now);
        d.updated_by = Some(caller);
        if d.status == DealStatus::Created
            && matches!(d.payer_consent, Consent::Accepted)
            && matches!(d.recipient_consent, Consent::Accepted)
        {
            d.status = DealStatus::Funded;
            d.funded_at_ns = Some(now);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::{super::fixtures::*, holds_both_deposits, record_consent};
    use crate::{
        memory::get_deal,
        types::{
            deal::{Consent, Deal, DealStatus, Party, PendingPayout},
            ledger_types::{Account, PendingTransfer, TransferLeg},
        },
    };

    fn store_bound(payer_consent: Consent, recipient_consent: Consent) -> Deal {
        store_deal(
            Some(test_principal(1)),
            Some(test_principal(2)),
            DealStatus::Created,
            payer_consent,
            recipient_consent,
        )
    }

    #[test]
    fn a_deal_with_both_consents_and_nothing_under_way_holds_both_deposits() {
        let both = store_bound(Consent::Accepted, Consent::Accepted);
        assert!(holds_both_deposits(&both));

        for one_missing in [
            store_bound(Consent::Pending, Consent::Accepted),
            store_bound(Consent::Accepted, Consent::Pending),
        ] {
            assert!(!holds_both_deposits(&one_missing));
        }
    }

    #[test]
    fn a_deal_that_started_to_return_its_deposits_does_not_hold_them() {
        let mut returning = store_bound(Consent::Accepted, Consent::Accepted);
        returning.pending_transfer = Some(PendingTransfer {
            leg: TransferLeg::PayerDepositReturn,
            from: None,
            to: Account::of(test_principal(1)),
            amount: 1,
            created_at_time: 1,
            deal_balance_before: 1,
            ledger_fee: None,
        });
        assert!(!holds_both_deposits(&returning));

        let mut half_returned = store_bound(Consent::Accepted, Consent::Accepted);
        half_returned.pending_payout = Some(PendingPayout {
            target_status: DealStatus::Cancelled,
            first_tx: 1,
        });
        assert!(!holds_both_deposits(&half_returned));
    }

    #[test]
    fn a_deal_is_funded_by_the_second_consent_only() {
        let deal = store_bound(Consent::Pending, Consent::Pending);

        record_consent(deal.id, test_principal(1), Party::Payer, 7);
        assert_eq!(get_deal(deal.id).unwrap().status, DealStatus::Created);

        record_consent(deal.id, test_principal(2), Party::Recipient, 8);
        let funded = get_deal(deal.id).unwrap();
        assert_eq!(funded.status, DealStatus::Funded);
        assert_eq!(funded.funded_at_ns, Some(8));
    }
}

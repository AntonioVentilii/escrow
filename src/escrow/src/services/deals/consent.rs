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

    // `funding_tx` stays `None`: the funds came in two transfers, at
    // `create_deal` and here.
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

    view(deal_id)
}

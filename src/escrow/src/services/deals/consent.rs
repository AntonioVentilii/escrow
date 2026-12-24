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
    validation::{self},
};

pub async fn consent(
    caller: Principal,
    deal_id: DealId,
    now: u64,
) -> Result<DealView, EscrowError> {
    let deal = load_deal(deal_id).ok_or(EscrowError::NotFound)?;

    let party = validation::validate_can_consent(&deal, caller, now)?;

    // Idempotent short-circuit: caller already consented (and, if
    // they were the counterparty, already deposited their
    // obligation at that earlier consent). Both bound parties end
    // up here when the deal is `Funded` — no further consent work
    // is needed. The check covers the wallet-with-stale-allowance
    // attack vector that previously affected receiver-consent: a
    // generous open allowance could otherwise be drained by
    // accidental (UI retry) or malicious repeated calls, each
    // pulling another deposit.
    if *deal.consent_of(party) == Consent::Accepted {
        return Ok(DealView::from(&deal));
    }

    // First-time counterparty consent now ALSO pulls their money,
    // per the commit-at-first-action design:
    //
    // - 3a recipient consent: pulls `DC/2` from recipient → deal subaccount.
    // - 3b payer consent: pulls `amount + DC/2` from payer → deal subaccount.
    //
    // Once both consents are `Accepted` the status auto-flips from
    // `Created` to `Funded`, putting the deal in the two-signature
    // tally state.
    let _lock = lock_deal(deal_id)?;
    execute_counterparty_consent(deal_id, &deal, caller, party, now).await
}

/// Pulls the counterparty's deposit during `consent_deal` and
/// auto-flips status to `Funded` once both parties have consented.
/// Shared between 3a recipient consent and 3b payer consent — the
/// only thing that varies is **what** they deposit:
///
/// - 3a recipient: pulls `DC/2` to the deal subaccount.
/// - 3b payer: pulls `amount + DC/2` to the deal subaccount.
///
/// On ledger failure the deal stays `Created` with the caller's
/// consent still `Pending` so they can retry after fixing approval.
/// Maps the ledger error to `DisputeReserveRequired` (the
/// canonical "create-time / consent-time pull failed" variant).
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
    }

    // Set this party's consent + auto-flip status to Funded if both
    // consents are now Accepted (which is the normal case for the
    // counterparty's first consent). The funded_at_ns / funding_tx
    // pair is set on the auto-flip for backward audit-trail
    // compatibility — in this commit-at-first-action world there's
    // no single "funding tx" to point at (funding is split across
    // create_deal and consent_deal), so funding_tx is left None.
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

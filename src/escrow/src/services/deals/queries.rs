//! Reading deals.

use candid::Principal;

use crate::{
    api::{
        deals::{
            errors::EscrowError,
            results::{ClaimableDealView, DealView},
        },
        Page,
    },
    memory::{deal_ids_of, get_deal as load_deal, get_dispute},
    subaccounts::deal_account,
    types::{
        deal::{Deal, DealId},
        ledger_types::Account,
    },
    validation,
};

/// Returns the full deal view. Caller must be a party of the deal, or
/// an arbitrator on the panel of its dispute: the panel needs the
/// amount, title and note to judge, and the public ICRC-7 metadata no
/// longer carries them.
pub fn get(caller: Principal, deal_id: DealId) -> Result<DealView, EscrowError> {
    let deal = load_deal(deal_id).ok_or(EscrowError::NotFound)?;
    if !deal.is_participant(caller) && !is_on_dispute_panel(&deal, caller) {
        return Err(EscrowError::NotAuthorised);
    }
    Ok(DealView::from(&deal))
}

/// Whether `caller` sits on the panel of the deal's dispute. Replaced
/// arbitrators are no longer on it.
fn is_on_dispute_panel(deal: &Deal, caller: Principal) -> bool {
    deal.dispute
        .and_then(get_dispute)
        .is_some_and(|dispute| dispute.panel.iter().any(|m| m.principal == caller))
}

/// The caller's deals, newest first. Ids grow with each deal, so the page
/// is cut from the ids and only its deals are read: anyone can name a
/// principal in a deal, and a long list must not cost it the call.
#[must_use]
pub fn list_for_caller(caller: Principal, page: Page) -> Vec<DealView> {
    page.of(deal_ids_of(caller).into_iter().rev())
        .into_iter()
        .filter_map(load_deal)
        .map(|d| DealView::from(&d))
        .collect()
}

/// Reduced view for claim/share-link pages: the deal's creator and
/// parties, or a caller with its claim code (see
/// `validation::validate_can_preview_claim`).
pub fn get_claimable(
    caller: Principal,
    deal_id: DealId,
    claim_code: Option<&str>,
) -> Result<ClaimableDealView, EscrowError> {
    let deal = load_deal(deal_id).ok_or(EscrowError::NotFound)?;
    validation::validate_can_preview_claim(&deal, caller, claim_code)?;
    Ok(ClaimableDealView::from(&deal))
}

/// Returns the escrow account for a deal. Caller must be payer or recipient.
pub fn get_escrow_account(caller: Principal, deal_id: DealId) -> Result<Account, EscrowError> {
    let deal = load_deal(deal_id).ok_or(EscrowError::NotFound)?;
    if !deal.is_participant(caller) {
        return Err(EscrowError::NotAuthorised);
    }
    Ok(deal_account(&deal))
}

/// The deal as it is stored now.
pub(super) fn view(deal_id: DealId) -> Result<DealView, EscrowError> {
    load_deal(deal_id)
        .map(|d| DealView::from(&d))
        .ok_or(EscrowError::NotFound)
}

#[cfg(test)]
mod tests {

    use super::{super::fixtures::*, get, get_claimable, get_escrow_account, list_for_caller};
    use crate::{
        api::{deals::errors::EscrowError, Page},
        types::deal::{Consent, DealStatus},
    };

    #[test]
    fn get_returns_deal_for_payer() {
        let payer = test_principal(1);
        let deal = store_tip(payer);
        let fetched = get(payer, deal.id).unwrap();
        assert_eq!(fetched.id, deal.id);
    }

    #[test]
    fn get_returns_deal_for_recipient() {
        let payer = test_principal(1);
        let recipient = test_principal(2);
        let deal = store_deal(
            Some(payer),
            Some(recipient),
            DealStatus::Created,
            Consent::Accepted,
            Consent::Pending,
        );
        let fetched = get(recipient, deal.id).unwrap();
        assert_eq!(fetched.id, deal.id);
    }

    #[test]
    fn get_rejects_unrelated_caller() {
        let payer = test_principal(1);
        let stranger = test_principal(3);
        let deal = store_tip(payer);
        let err = get(stranger, deal.id).unwrap_err();
        assert_eq!(err, EscrowError::NotAuthorised);
    }

    #[test]
    fn get_returns_not_found() {
        assert!(get(test_principal(1), 999_999).is_err());
    }

    #[test]
    fn get_escrow_account_rejects_unrelated_caller() {
        let payer = test_principal(1);
        let stranger = test_principal(3);
        let deal = store_tip(payer);
        let err = get_escrow_account(stranger, deal.id).unwrap_err();
        assert_eq!(err, EscrowError::NotAuthorised);
    }

    #[test]
    fn list_returns_own_deals_only() {
        let payer = test_principal(1);
        let other = test_principal(2);
        let deal = store_tip(payer);

        let own = list_for_caller(payer, Page::new(Some(0), Some(50)));
        assert!(own.iter().any(|d| d.id == deal.id));

        let theirs = list_for_caller(other, Page::new(Some(0), Some(50)));
        assert!(!theirs.iter().any(|d| d.id == deal.id));
    }

    #[test]
    fn list_cuts_the_page_from_the_newest_deal_on() {
        let payer = test_principal(1);
        let ids: Vec<_> = (0..4).map(|_| store_tip(payer).id).collect();
        let page = list_for_caller(payer, Page::new(Some(1), Some(2)));
        assert_eq!(
            page.iter().map(|d| d.id).collect::<Vec<_>>(),
            vec![ids[2], ids[1]]
        );
    }

    #[test]
    fn get_claimable_hides_sensitive_fields() {
        let payer = test_principal(1);
        let deal = store_tip(payer);
        let claimer = test_principal(2);
        let claimable = get_claimable(claimer, deal.id, Some("test-code-abc")).unwrap();
        assert!(!claimable.is_recipient_bound);
        assert_eq!(claimable.amount, 1_000_000);
    }

    #[test]
    fn get_claimable_refuses_a_stranger_without_the_code() {
        let deal = store_tip(test_principal(1));
        assert_eq!(
            get_claimable(test_principal(2), deal.id, None).map(|v| v.amount),
            Err(EscrowError::MissingClaimCode)
        );
    }

    #[test]
    fn deal_view_contains_claim_code() {
        let payer = test_principal(1);
        let deal = store_tip(payer);
        let view = get(payer, deal.id).unwrap();
        assert_eq!(view.claim_code.as_deref(), Some("test-code-abc"));
    }
}

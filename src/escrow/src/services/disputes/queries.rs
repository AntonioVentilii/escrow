//! Reading disputes.

use candid::Principal;
use ic_stable_structures::Storable;

use crate::{
    api::{
        deals::errors::EscrowError,
        disputes::results::{DisputeView, PublicDisputeView},
        Page,
    },
    memory::{dispute_ids_of, get_deal, get_dispute as load_dispute},
    types::{
        deal::Deal,
        dispute::{Dispute, DisputeId, DisputePhase},
    },
};

/// Returns the full dispute view. Caller must be a party of the parent
/// deal or an arbitrator on the panel.
pub fn get(caller: Principal, dispute_id: DisputeId) -> Result<DisputeView, EscrowError> {
    let dispute = load_dispute(dispute_id).ok_or(EscrowError::DisputeNotFound)?;
    let deal = get_deal(dispute.deal_id).ok_or(EscrowError::NotFound)?;
    authorize_dispute_view(&dispute, &deal, caller)?;
    Ok(DisputeView::for_viewer(&dispute, caller))
}

/// Returns the reduced public dispute view. Any non-anonymous caller
/// may query, so it leaves out the parties, the panel and the evidence.
pub fn get_public(dispute_id: DisputeId) -> Result<PublicDisputeView, EscrowError> {
    let dispute = load_dispute(dispute_id).ok_or(EscrowError::DisputeNotFound)?;
    Ok(PublicDisputeView::from(&dispute))
}

/// The most evidence and votes one page carries. A reply has to stay under
/// 3 MiB, and one dispute with every submitter at the evidence cap is about
/// 0.8 MB, so a page always has room for the first.
const MAX_PAGE_BYTES: usize = 2_000_000;

/// Lists disputes the caller is involved with (party of the parent deal
/// or arbitrator on the panel), newest first. Ids grow with each dispute,
/// and reading stops at the end of the page, which comes before `limit`
/// when the disputes are full of evidence.
#[must_use]
pub fn list_for_caller(
    caller: Principal,
    phase: Option<&DisputePhase>,
    page: Page,
) -> Vec<DisputeView> {
    let disputes = dispute_ids_of(caller)
        .into_iter()
        .rev()
        .filter_map(load_dispute)
        .filter(|d| phase.is_none_or(|p| d.phase == *p));
    page.of_at_most(disputes, MAX_PAGE_BYTES, |d| d.to_bytes().len())
        .iter()
        .map(|d| DisputeView::for_viewer(d, caller))
        .collect()
}

pub(super) fn authorize_dispute_view(
    dispute: &Dispute,
    deal: &Deal,
    caller: Principal,
) -> Result<(), EscrowError> {
    let on_panel = dispute.panel.iter().any(|m| m.principal == caller);
    if on_panel || deal.party(caller).is_some() {
        Ok(())
    } else {
        Err(EscrowError::NotAuthorised)
    }
}

#[cfg(test)]
mod tests {

    use candid::encode_one;

    use super::{super::fixtures::*, get, get_public, list_for_caller};
    use crate::{
        api::{deals::errors::EscrowError, Page},
        memory::{insert_new_dispute, with_dispute},
        types::{
            deal::DealStatus,
            dispute::{Dispute, DisputePhase, Evidence, PanelMember},
        },
    };

    #[test]
    fn get_returns_dispute_for_party() {
        let payer = principal(120);
        let recipient = principal(121);
        let deal = make_deal(payer, recipient, DealStatus::Disputed);
        let dispute = insert_new_dispute(|id| Dispute {
            id,
            deal_id: deal.id,
            opened_by: payer,
            opened_at_ns: 100,
            phase: DisputePhase::Evidence,
            evidence_deadline_ns: 1000,
            voting_deadline_ns: 2000,
            panel: vec![PanelMember {
                principal: principal(150),
                vote: None,
                paid_at_ns: None,
                payout_tx: None,
                payout_ledger_fee: None,
            }],
            evidence: vec![],
            arbitration_fee: 50_000,
            outcome: None,
            payer_withdraw_proposal: None,
            recipient_withdraw_proposal: None,
            unused_reserve_refund_tx: None,
            replaced_arbitrators: vec![],
        });
        let view = get(payer, dispute.id).unwrap();
        assert_eq!(view.id, dispute.id);
    }

    #[test]
    fn get_returns_dispute_for_panel_member() {
        let payer = principal(130);
        let recipient = principal(131);
        let arbitrator = principal(150);
        let deal = make_deal(payer, recipient, DealStatus::Disputed);
        let dispute = insert_new_dispute(|id| Dispute {
            id,
            deal_id: deal.id,
            opened_by: payer,
            opened_at_ns: 100,
            phase: DisputePhase::Evidence,
            evidence_deadline_ns: 1000,
            voting_deadline_ns: 2000,
            panel: vec![PanelMember {
                principal: arbitrator,
                vote: None,
                paid_at_ns: None,
                payout_tx: None,
                payout_ledger_fee: None,
            }],
            evidence: vec![],
            arbitration_fee: 50_000,
            outcome: None,
            payer_withdraw_proposal: None,
            recipient_withdraw_proposal: None,
            unused_reserve_refund_tx: None,
            replaced_arbitrators: vec![],
        });
        assert!(get(arbitrator, dispute.id).is_ok());
    }

    #[test]
    fn get_rejects_unrelated_caller() {
        let payer = principal(140);
        let recipient = principal(141);
        let stranger = principal(199);
        let deal = make_deal(payer, recipient, DealStatus::Disputed);
        let dispute = insert_new_dispute(|id| Dispute {
            id,
            deal_id: deal.id,
            opened_by: payer,
            opened_at_ns: 100,
            phase: DisputePhase::Evidence,
            evidence_deadline_ns: 1000,
            voting_deadline_ns: 2000,
            panel: vec![],
            evidence: vec![],
            arbitration_fee: 50_000,
            outcome: None,
            payer_withdraw_proposal: None,
            recipient_withdraw_proposal: None,
            unused_reserve_refund_tx: None,
            replaced_arbitrators: vec![],
        });
        let err = get(stranger, dispute.id).unwrap_err();
        assert_eq!(err, EscrowError::NotAuthorised);
    }

    #[test]
    fn get_returns_dispute_not_found() {
        let err = get(principal(1), 999_999).unwrap_err();
        assert_eq!(err, EscrowError::DisputeNotFound);
    }

    #[test]
    fn get_public_works_without_authorization() {
        let payer = principal(160);
        let recipient = principal(161);
        let deal = make_deal(payer, recipient, DealStatus::Disputed);
        let dispute = insert_new_dispute(|id| Dispute {
            id,
            deal_id: deal.id,
            opened_by: payer,
            opened_at_ns: 100,
            phase: DisputePhase::Evidence,
            evidence_deadline_ns: 1000,
            voting_deadline_ns: 2000,
            panel: vec![],
            evidence: vec![],
            arbitration_fee: 50_000,
            outcome: None,
            payer_withdraw_proposal: None,
            recipient_withdraw_proposal: None,
            unused_reserve_refund_tx: None,
            replaced_arbitrators: vec![],
        });
        let stranger = principal(200);
        let view = get_public(dispute.id).unwrap();
        assert_eq!(view.id, dispute.id);
        // Caller is irrelevant for public, no auth check.
        let _ = stranger;
        // Tally is None pre-resolution.
        assert!(view.tally.is_none());
    }

    #[test]
    fn list_for_caller_filters_by_party() {
        let payer = principal(170);
        let recipient = principal(171);
        let other = principal(172);
        let deal = make_deal(payer, recipient, DealStatus::Disputed);
        let _ = insert_new_dispute(|id| Dispute {
            id,
            deal_id: deal.id,
            opened_by: payer,
            opened_at_ns: 100,
            phase: DisputePhase::Evidence,
            evidence_deadline_ns: 1000,
            voting_deadline_ns: 2000,
            panel: vec![],
            evidence: vec![],
            arbitration_fee: 50_000,
            outcome: None,
            payer_withdraw_proposal: None,
            recipient_withdraw_proposal: None,
            unused_reserve_refund_tx: None,
            replaced_arbitrators: vec![],
        });
        let mine = list_for_caller(payer, None, Page::new(None, None));
        assert!(mine.iter().any(|d| d.deal_id == deal.id));
        let theirs = list_for_caller(other, None, Page::new(None, None));
        assert!(!theirs.iter().any(|d| d.deal_id == deal.id));
    }

    #[test]
    fn list_keeps_only_the_phase_asked_for() {
        let payer = principal(160);
        let recipient = principal(161);
        let dispute_in = |phase| {
            make_disputed_deal_with_dispute(payer, recipient, vec![], phase, 1_000)
                .1
                .id
        };
        let evidence = dispute_in(DisputePhase::Evidence);
        let voting = dispute_in(DisputePhase::Voting);
        let listed = |phase: Option<&DisputePhase>| -> Vec<_> {
            list_for_caller(payer, phase, Page::new(None, None))
                .iter()
                .map(|d| d.id)
                .collect()
        };

        assert_eq!(listed(Some(&DisputePhase::Evidence)), vec![evidence]);
        assert_eq!(listed(Some(&DisputePhase::Voting)), vec![voting]);
        assert_eq!(listed(None), vec![voting, evidence]);
    }

    #[test]
    fn a_page_of_disputes_full_of_evidence_fits_in_a_reply() {
        let payer = principal(170);
        let piece = Evidence {
            submitter: payer,
            submitted_at_ns: 1,
            note: Some("x".repeat(4096)),
            artefact_url: Some("y".repeat(2048)),
            artefact_sha256: Some(vec![0; 32]),
        };
        for _ in 0..30 {
            let (_, dispute) = make_disputed_deal_with_dispute(
                payer,
                principal(171),
                vec![],
                DisputePhase::Evidence,
                1_000,
            );
            with_dispute(dispute.id, |d| d.evidence = vec![piece.clone(); 20]);
        }

        let first = list_for_caller(payer, None, Page::new(None, None));

        assert!(first.len() < 30, "{} disputes", first.len());
        assert!(encode_one(&first).unwrap().len() < 3 * 1024 * 1024);
        let next = Page::new(Some(first.len() as u64), None);
        let rest = list_for_caller(payer, None, next);
        assert_eq!(first.len() + rest.len(), 30);
    }
}

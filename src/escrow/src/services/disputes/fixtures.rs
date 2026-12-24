//! Disputes, deals and arbitrators the unit tests of this service share.

use candid::Principal;

use crate::{
    memory::{insert_new_deal, insert_new_dispute, upsert_arbitrator, with_deal},
    subaccounts::derive_deal_subaccount,
    types::{
        arbitrator::{ArbitratorProfile, ArbitratorStatus},
        deal::{Consent, Deal, DealStatus},
        dispute::{Dispute, DisputeId, DisputePhase, PanelMember, Vote},
    },
};

pub fn principal(id: u8) -> Principal {
    Principal::from_slice(&[id])
}

pub fn make_arbitrator(id: u8, score: Option<u32>, status: ArbitratorStatus) -> Principal {
    let p = principal(id);
    upsert_arbitrator(ArbitratorProfile {
        principal: p,
        registered_at_ns: 100,
        registered_by: principal(200),
        disputes_assigned: 0,
        disputes_voted: 0,
        disputes_with_majority: 0,
        score,
        status,
    });
    p
}

pub fn make_deal(payer: Principal, recipient: Principal, status: DealStatus) -> Deal {
    insert_new_deal(|deal_id| Deal {
        id: deal_id,
        payer: Some(payer),
        recipient: Some(recipient),
        created_by: payer,
        expires_at_ns: 10_000,
        status,
        escrow_subaccount: derive_deal_subaccount(deal_id),
        payer_consent: Consent::Accepted,
        recipient_consent: Consent::Accepted,
        ..Deal::sample()
    })
}

pub fn make_disputed_deal_with_dispute(
    payer: Principal,
    recipient: Principal,
    arbitrators: Vec<Principal>,
    phase: DisputePhase,
    evidence_deadline_ns: u64,
) -> (Deal, Dispute) {
    let deal = make_deal(payer, recipient, DealStatus::Disputed);
    let panel = arbitrators
        .into_iter()
        .map(|p| PanelMember {
            principal: p,
            vote: None,
            paid_at_ns: None,
            payout_tx: None,
            payout_ledger_fee: None,
        })
        .collect();
    let dispute = insert_new_dispute(|id| Dispute {
        id,
        deal_id: deal.id,
        opened_by: payer,
        opened_at_ns: 100,
        phase,
        evidence_deadline_ns,
        voting_deadline_ns: evidence_deadline_ns + 1000,
        panel,
        evidence: vec![],
        arbitration_fee: 50_000,
        outcome: None,
        payer_withdraw_proposal: None,
        recipient_withdraw_proposal: None,
        unused_reserve_refund_tx: None,
        replaced_arbitrators: vec![],
    });
    with_deal(deal.id, |d| {
        d.dispute = Some(dispute.id);
    });
    (deal, dispute)
}

pub fn make_dispute_with_panel(
    payer_id: u8,
    recipient_id: u8,
    arbitrator_ids: &[u8],
    phase: DisputePhase,
    evidence_deadline_ns: u64,
    voting_deadline_ns: u64,
) -> (Principal, Vec<Principal>, DisputeId) {
    let payer = principal(payer_id);
    let recipient = principal(recipient_id);
    let arbitrators: Vec<_> = arbitrator_ids
        .iter()
        .map(|id| make_arbitrator(*id, None, ArbitratorStatus::Active))
        .collect();
    let deal = make_deal(payer, recipient, DealStatus::Disputed);
    let panel = arbitrators
        .iter()
        .map(|p| PanelMember {
            principal: *p,
            vote: None,
            paid_at_ns: None,
            payout_tx: None,
            payout_ledger_fee: None,
        })
        .collect();
    let dispute = insert_new_dispute(|id| Dispute {
        id,
        deal_id: deal.id,
        opened_by: payer,
        opened_at_ns: 100,
        phase,
        evidence_deadline_ns,
        voting_deadline_ns,
        panel,
        evidence: vec![],
        arbitration_fee: 50_000,
        outcome: None,
        payer_withdraw_proposal: None,
        recipient_withdraw_proposal: None,
        unused_reserve_refund_tx: None,
        replaced_arbitrators: vec![],
    });
    (payer, arbitrators, dispute.id)
}

pub fn pm(vote: Option<Vote>) -> PanelMember {
    PanelMember {
        principal: principal(0),
        vote,
        paid_at_ns: None,
        payout_tx: None,
        payout_ledger_fee: None,
    }
}

pub fn seat(id: u8, vote: Option<Vote>) -> PanelMember {
    PanelMember {
        principal: principal(id),
        ..pm(vote)
    }
}

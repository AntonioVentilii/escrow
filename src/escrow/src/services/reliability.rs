use candid::Principal;

use crate::{
    api::deals::errors::EscrowError,
    memory,
    types::{
        deal::{Deal, DealStatus},
        dispute::DisputeOutcome,
    },
    validation,
};

/// Concluded deals a principal needs before it has a score.
const MIN_CONCLUDED_DEALS: u32 = 5;
/// Lowest score with which a principal may still create deals.
const MIN_RELIABILITY_PERCENT: u32 = 25;
/// Open deals a principal may have while it has no score yet (fewer than
/// [`MIN_CONCLUDED_DEALS`] concluded deals). A new identity costs nothing,
/// so without this limit it could open many deals before anyone can judge
/// it. Three still lets a newcomer run a few deals side by side while it
/// builds the history that lifts the limit.
const MAX_OPEN_DEALS_WITHOUT_HISTORY: u32 = 3;

/// Reliability score for a principal, computed from concluded deal outcomes.
pub struct ReliabilityScore {
    /// Percentage 0–100, or `None` when fewer than [`MIN_CONCLUDED_DEALS`]
    /// deals have been concluded (not enough data to judge).
    pub score: Option<u32>,
    /// Concluded deals that count in the principal's favour.
    pub positive: u32,
    /// Concluded deals that count for the principal, in its favour or against it.
    pub concluded: u32,
}

/// Computes the reliability score for a principal.
///
/// Scans every deal where `principal` is the payer or the recipient, whoever
/// created it, and counts each concluded one as [`counts_for`] says.
///
/// Returns `score: None` when the principal has fewer than
/// [`MIN_CONCLUDED_DEALS`] concluded deals — there is not enough history
/// to produce a meaningful percentage.
#[must_use]
pub fn compute(principal: Principal) -> ReliabilityScore {
    let (positive, concluded) = memory::with_deals(|deals| {
        deals
            .values()
            .filter_map(|deal| {
                let withdrawn = deal
                    .dispute
                    .and_then(memory::get_dispute)
                    .is_some_and(|d| matches!(d.outcome, Some(DisputeOutcome::Withdrawn { .. })));
                counts_for(&deal, principal, withdrawn)
            })
            .fold((0_u32, 0_u32), |(positive, concluded), in_favour| {
                (
                    positive.saturating_add(u32::from(in_favour)),
                    concluded.saturating_add(1),
                )
            })
    });
    let score = if concluded < MIN_CONCLUDED_DEALS {
        None
    } else {
        let pct = u64::from(positive) * 100 / u64::from(concluded);
        Some(u32::try_from(pct).unwrap_or(100))
    };
    ReliabilityScore {
        score,
        positive,
        concluded,
    }
}

/// How one deal counts for `principal`: `Some(true)` in its favour,
/// `Some(false)` against it, `None` not at all. `withdrawn` says whether
/// the deal's dispute was withdrawn by both parties.
///
/// - Deals where `principal` is neither payer nor recipient, and deals not concluded yet
///   (`Created`, `Funded`, `Disputed`), do not count.
/// - `Settled`, `Refunded` and `Aborted` end with both parties' agreement or without any objection:
///   in favour of both.
/// - An arbitrated outcome decided by the panel is in favour of the party that prevailed and
///   against the one that lost: `ArbitratedSettled` means the recipient prevailed,
///   `ArbitratedRefunded` the payer.
/// - A withdrawn dispute also ends in `ArbitratedSettled` or `ArbitratedRefunded`, but both parties
///   agreed on that outcome, as they do for `Settled` or `Aborted`: in favour of both.
/// - `Rejected` by the counterparty counts against the creator only: the party that declined an
///   invitation did nothing wrong. A creator rejecting its own deal and `Cancelled` do not count.
fn counts_for(deal: &Deal, principal: Principal, withdrawn: bool) -> Option<bool> {
    let is_payer = deal.payer == Some(principal);
    if !is_payer && deal.recipient != Some(principal) {
        return None;
    }
    match deal.status {
        DealStatus::Settled | DealStatus::Refunded | DealStatus::Aborted => Some(true),
        DealStatus::ArbitratedSettled => Some(withdrawn || !is_payer),
        DealStatus::ArbitratedRefunded => Some(withdrawn || is_payer),
        DealStatus::Rejected => (deal.created_by == principal
            && deal.updated_by.is_some_and(|by| by != principal))
        .then_some(false),
        DealStatus::Created | DealStatus::Funded | DealStatus::Disputed | DealStatus::Cancelled => {
            None
        }
    }
}

/// Checks that `caller` may create one more deal.
///
/// - Without a score (fewer than [`MIN_CONCLUDED_DEALS`] concluded deals) the caller may have at
///   most [`MAX_OPEN_DEALS_WITHOUT_HISTORY`] open deals.
/// - With a score below [`MIN_RELIABILITY_PERCENT`] it may not create deals.
/// - Otherwise the canister-wide cap on open deals applies.
pub fn validate(caller: Principal) -> Result<(), EscrowError> {
    let max_open_deals = match compute(caller).score {
        None => MAX_OPEN_DEALS_WITHOUT_HISTORY,
        Some(score) if score < MIN_RELIABILITY_PERCENT => {
            return Err(EscrowError::ReliabilityTooLow {
                score,
                threshold: MIN_RELIABILITY_PERCENT,
            });
        }
        Some(_) => validation::MAX_ACTIVE_DEALS_PER_PRINCIPAL,
    };
    validation::validate_caller_deal_limit(caller, max_open_deals)
}

#[cfg(test)]
mod tests {
    use candid::Principal;

    use super::{
        compute, validate, MAX_OPEN_DEALS_WITHOUT_HISTORY, MIN_CONCLUDED_DEALS,
        MIN_RELIABILITY_PERCENT,
    };
    use crate::{
        api::deals::errors::EscrowError,
        memory::{insert_new_deal, insert_new_dispute, with_deal},
        subaccounts::derive_deal_subaccount,
        types::{
            asset::Asset,
            deal::{
                Consent, Deal, DealFees, DealId, DealStatus, ExpiryPolicy, Signature, TokenSnapshot,
            },
            dispute::{Dispute, DisputeOutcome, DisputePhase, Vote},
        },
    };

    fn test_principal(id: u8) -> Principal {
        Principal::from_slice(&[id])
    }

    fn store_concluded_deal(creator: Principal, status: DealStatus, updated_by: Principal) {
        store_deal(creator, test_principal(250), status, updated_by);
    }

    fn store_deal(
        payer: Principal,
        recipient: Principal,
        status: DealStatus,
        updated_by: Principal,
    ) -> DealId {
        insert_new_deal(|deal_id| Deal {
            id: deal_id,
            payer: Some(payer),
            recipient: Some(recipient),
            asset: Asset::Icrc(test_principal(99)),
            token: TokenSnapshot::default(),
            amount: 1000,
            created_at_ns: 100,
            created_by: payer,
            updated_at_ns: Some(200),
            updated_by: Some(updated_by),
            expires_at_ns: 300,
            status,
            escrow_subaccount: derive_deal_subaccount(deal_id),
            funded_at_ns: None,
            settled_at_ns: None,
            refunded_at_ns: None,
            funding_tx: None,
            payout_tx: None,
            refund_tx: None,
            claim_code: None,
            payer_consent: Consent::Accepted,
            recipient_consent: Consent::Accepted,
            metadata: None,
            dispute: None,
            panel_size: None,
            fees: DealFees::default(),
            payer_signature: Signature::Empty,
            recipient_signature: Signature::Empty,
            pending_payout: None,
            pending_transfer: None,
            unreturned_create_deposit: None,
            awaiting_arbitrators_since_ns: None,
            expiry_policy: ExpiryPolicy::default(),
        })
        .id
    }

    /// Stores a deal the payer created that ended in `status` through a
    /// dispute resolved with `outcome`.
    fn store_disputed_deal(
        payer: Principal,
        recipient: Principal,
        status: DealStatus,
        outcome: DisputeOutcome,
    ) {
        let deal_id = store_deal(payer, recipient, status, payer);
        let dispute = insert_new_dispute(|dispute_id| Dispute {
            id: dispute_id,
            deal_id,
            opened_by: payer,
            opened_at_ns: 100,
            phase: DisputePhase::Resolved,
            evidence_deadline_ns: 200,
            voting_deadline_ns: 300,
            panel: vec![],
            evidence: vec![],
            arbitration_fee: 0,
            outcome: Some(outcome),
            payer_withdraw_proposal: None,
            recipient_withdraw_proposal: None,
            unused_reserve_refund_tx: None,
            replaced_arbitrators: vec![],
        });
        with_deal(deal_id, |deal| deal.dispute = Some(dispute.id));
    }

    fn panel_settled() -> DisputeOutcome {
        DisputeOutcome::Settled {
            cc: 2,
            ic: 1,
            abstain: 0,
        }
    }

    fn panel_refunded() -> DisputeOutcome {
        DisputeOutcome::Refunded {
            cc: 1,
            ic: 2,
            abstain: 0,
        }
    }

    #[test]
    fn new_user_has_no_score() {
        let creator = test_principal(210);
        let r = compute(creator);
        assert!(r.score.is_none());
        assert_eq!(r.concluded, 0);
    }

    #[test]
    fn under_min_concluded_has_no_score() {
        let creator = test_principal(211);
        let other = test_principal(212);
        for _ in 0..2 {
            store_concluded_deal(creator, DealStatus::Settled, other);
        }
        for _ in 0..2 {
            store_concluded_deal(creator, DealStatus::Rejected, other);
        }
        let r = compute(creator);
        assert!(r.score.is_none());
        assert_eq!(r.concluded, 4);
    }

    #[test]
    fn above_threshold_passes() {
        let creator = test_principal(213);
        let other = test_principal(214);
        for _ in 0..4 {
            store_concluded_deal(creator, DealStatus::Settled, other);
        }
        store_concluded_deal(creator, DealStatus::Rejected, other);
        let r = compute(creator);
        assert_eq!(r.score, Some(80));
        assert!(validate(creator).is_ok());
    }

    #[test]
    fn below_threshold_blocks() {
        let creator = test_principal(215);
        let other = test_principal(216);
        store_concluded_deal(creator, DealStatus::Settled, other);
        for _ in 0..4 {
            store_concluded_deal(creator, DealStatus::Rejected, other);
        }
        let r = compute(creator);
        assert_eq!(r.score, Some(20));
        assert!(matches!(
            validate(creator),
            Err(EscrowError::ReliabilityTooLow { score, threshold })
                if score == 20 && threshold == MIN_RELIABILITY_PERCENT
        ));
    }

    #[test]
    fn self_rejections_ignored() {
        let creator = test_principal(217);
        let other = test_principal(218);
        store_concluded_deal(creator, DealStatus::Settled, other);
        for _ in 0..10 {
            store_concluded_deal(creator, DealStatus::Rejected, creator);
        }
        let r = compute(creator);
        assert_eq!(r.concluded, 1);
        assert!(r.score.is_none());
    }

    #[test]
    fn in_progress_deals_ignored() {
        let creator = test_principal(219);
        let other = test_principal(220);
        store_concluded_deal(creator, DealStatus::Settled, other);
        for _ in 0..4 {
            store_concluded_deal(creator, DealStatus::Rejected, other);
        }
        for status in [
            DealStatus::Created,
            DealStatus::Funded,
            DealStatus::Cancelled,
        ] {
            for _ in 0..33 {
                store_concluded_deal(creator, status.clone(), other);
            }
        }
        let r = compute(creator);
        assert_eq!(r.score, Some(20));
        assert_eq!(r.concluded, 5);
    }

    #[test]
    fn refunded_counts_as_positive() {
        let creator = test_principal(221);
        let other = test_principal(222);
        for _ in 0..3 {
            store_concluded_deal(creator, DealStatus::Refunded, other);
        }
        for _ in 0..2 {
            store_concluded_deal(creator, DealStatus::Rejected, other);
        }
        let r = compute(creator);
        assert_eq!(r.score, Some(60));
        assert_eq!(r.positive, 3);
        assert_eq!(r.concluded, 5);
    }

    #[test]
    fn validate_allows_under_min_concluded() {
        let creator = test_principal(223);
        let other = test_principal(224);
        for _ in 0..(MIN_CONCLUDED_DEALS - 1) {
            store_concluded_deal(creator, DealStatus::Rejected, other);
        }
        assert!(validate(creator).is_ok());
    }

    #[test]
    fn counts_deals_where_the_principal_was_invited() {
        let creator = test_principal(230);
        let invited = test_principal(231);
        for _ in 0..MIN_CONCLUDED_DEALS {
            store_deal(creator, invited, DealStatus::Settled, invited);
        }
        let r = compute(invited);
        assert_eq!(r.score, Some(100));
        assert_eq!(r.concluded, MIN_CONCLUDED_DEALS);
    }

    #[test]
    fn deals_of_other_principals_ignored() {
        let payer = test_principal(232);
        let recipient = test_principal(233);
        store_deal(payer, recipient, DealStatus::Settled, recipient);
        assert_eq!(compute(test_principal(234)).concluded, 0);
    }

    #[test]
    fn dispute_settled_by_the_panel_counts_against_the_payer() {
        let payer = test_principal(235);
        let recipient = test_principal(236);
        store_disputed_deal(
            payer,
            recipient,
            DealStatus::ArbitratedSettled,
            panel_settled(),
        );
        let lost = compute(payer);
        assert_eq!((lost.positive, lost.concluded), (0, 1));
        let won = compute(recipient);
        assert_eq!((won.positive, won.concluded), (1, 1));
    }

    #[test]
    fn dispute_refunded_by_the_panel_counts_against_the_recipient() {
        let payer = test_principal(237);
        let recipient = test_principal(238);
        store_disputed_deal(
            payer,
            recipient,
            DealStatus::ArbitratedRefunded,
            panel_refunded(),
        );
        let won = compute(payer);
        assert_eq!((won.positive, won.concluded), (1, 1));
        let lost = compute(recipient);
        assert_eq!((lost.positive, lost.concluded), (0, 1));
    }

    #[test]
    fn withdrawn_dispute_counts_for_both_parties() {
        let payer = test_principal(239);
        let recipient = test_principal(240);
        store_disputed_deal(
            payer,
            recipient,
            DealStatus::ArbitratedSettled,
            DisputeOutcome::Withdrawn {
                agreed: Vote::ConcludedCorrectly,
            },
        );
        store_disputed_deal(
            payer,
            recipient,
            DealStatus::ArbitratedRefunded,
            DisputeOutcome::Withdrawn {
                agreed: Vote::IncorrectlyConcluded,
            },
        );
        for principal in [payer, recipient] {
            let r = compute(principal);
            assert_eq!((r.positive, r.concluded), (2, 2));
        }
    }

    #[test]
    fn lost_disputes_block_the_loser_from_creating() {
        let payer = test_principal(241);
        let recipient = test_principal(242);
        for _ in 0..MIN_CONCLUDED_DEALS {
            store_disputed_deal(
                payer,
                recipient,
                DealStatus::ArbitratedRefunded,
                panel_refunded(),
            );
        }
        assert_eq!(compute(recipient).score, Some(0));
        assert!(matches!(
            validate(recipient),
            Err(EscrowError::ReliabilityTooLow { score: 0, .. })
        ));
        assert_eq!(compute(payer).score, Some(100));
        assert!(validate(payer).is_ok());
    }

    #[test]
    fn rejection_counts_against_the_creator_only() {
        let creator = test_principal(243);
        let invited = test_principal(244);
        store_deal(creator, invited, DealStatus::Rejected, invited);
        let creator_r = compute(creator);
        assert_eq!((creator_r.positive, creator_r.concluded), (0, 1));
        assert_eq!(compute(invited).concluded, 0);
    }

    #[test]
    fn new_principal_may_open_up_to_the_cap() {
        let creator = test_principal(245);
        let other = test_principal(246);
        for _ in 0..(MAX_OPEN_DEALS_WITHOUT_HISTORY - 1) {
            store_deal(creator, other, DealStatus::Created, creator);
        }
        assert!(validate(creator).is_ok());
    }

    #[test]
    fn new_principal_refused_at_the_cap() {
        let creator = test_principal(247);
        let other = test_principal(248);
        for _ in 0..MAX_OPEN_DEALS_WITHOUT_HISTORY {
            store_deal(creator, other, DealStatus::Funded, creator);
        }
        assert!(matches!(
            validate(creator),
            Err(EscrowError::TooManyActiveDeals { max })
                if max == MAX_OPEN_DEALS_WITHOUT_HISTORY
        ));
    }

    #[test]
    fn principal_with_history_passes_the_new_principal_cap() {
        let creator = test_principal(249);
        let other = test_principal(251);
        for _ in 0..MIN_CONCLUDED_DEALS {
            store_deal(creator, other, DealStatus::Settled, other);
        }
        for _ in 0..MAX_OPEN_DEALS_WITHOUT_HISTORY {
            store_deal(creator, other, DealStatus::Funded, creator);
        }
        assert!(validate(creator).is_ok());
    }
}

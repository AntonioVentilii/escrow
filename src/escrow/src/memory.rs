use core::{
    cell::{Cell, RefCell},
    ops::Bound::{Excluded, Unbounded},
};
use std::collections::{BTreeMap, BTreeSet};

use candid::Principal;
use ic_cdk::{storage, trap};

use crate::{
    api::deals::errors::EscrowError,
    types::{
        arbitrator::ArbitratorProfile,
        deal::{Deal, DealId, DealStatus},
        dispute::{Dispute, DisputeId},
        state::{Config, StableState},
    },
};

thread_local! {
    pub static CONFIG: RefCell<Config> = RefCell::new(Config::default());
    static DEALS: RefCell<BTreeMap<DealId, Deal>> = const { RefCell::new(BTreeMap::new()) };
    static NEXT_DEAL_ID: RefCell<DealId> = const { RefCell::new(1) };
    /// Transient lock preventing concurrent async processing of the same deal.
    static PROCESSING: RefCell<BTreeSet<DealId>> = const { RefCell::new(BTreeSet::new()) };
    static DISPUTES: RefCell<BTreeMap<DisputeId, Dispute>> = const { RefCell::new(BTreeMap::new()) };
    static NEXT_DISPUTE_ID: RefCell<DisputeId> = const { RefCell::new(1) };
    static ARBITRATORS: RefCell<BTreeMap<Principal, ArbitratorProfile>> = const { RefCell::new(BTreeMap::new()) };
    /// Last deal handed to the expiry sweep. Transient like `PROCESSING`:
    /// after an upgrade the sweep simply starts again from the first deal.
    static EXPIRY_CURSOR: Cell<Option<DealId>> = const { Cell::new(None) };
    /// Last dispute handed to the auto-finalize sweep. Same lifetime as
    /// `EXPIRY_CURSOR`.
    static FINALIZE_CURSOR: Cell<Option<DisputeId>> = const { Cell::new(None) };
    /// Last deal handed to `admin_collect_escrow_fees`. Same lifetime as
    /// `EXPIRY_CURSOR`.
    static FEE_CURSOR: Cell<Option<DealId>> = const { Cell::new(None) };
}

// --- Sweep batches ---

/// Returns up to `limit` keys of `map` whose value is `due`, starting
/// right after `cursor` and wrapping around to the first key.
///
/// The sweeps take their batches in turn this way: a batch that keeps
/// failing (for example a ledger that never answers) no longer comes
/// back first on every run, so the items after it are reached too.
fn take_in_turn<V>(
    map: &BTreeMap<u64, V>,
    cursor: Option<u64>,
    limit: u32,
    due: impl Fn(&V) -> bool,
) -> Vec<u64> {
    let limit = usize::try_from(limit).unwrap_or(usize::MAX);
    let (after, up_to) = match cursor {
        Some(c) => (map.range((Excluded(c), Unbounded)), map.range(..=c)),
        None => (map.range(..), map.range(..0)),
    };
    after
        .chain(up_to)
        .filter(|(_, v)| due(v))
        .take(limit)
        .map(|(k, _)| *k)
        .collect()
}

/// The expiry sweep's next batch: up to `limit` deals matching `due`,
/// starting after the last deal of the previous batch.
pub fn next_deal_batch(limit: u32, due: impl Fn(&Deal) -> bool) -> Vec<DealId> {
    let batch = DEALS.with(|d| take_in_turn(&d.borrow(), EXPIRY_CURSOR.get(), limit, due));
    if let Some(last) = batch.last() {
        EXPIRY_CURSOR.set(Some(*last));
    }
    batch
}

/// The escrow fee collection's next batch: up to `limit` deals matching
/// `due`, starting after the last deal of the previous batch. Kept apart
/// from the expiry cursor so a controller collecting fees does not make
/// the expiry sweep skip deals.
pub fn next_fee_batch(limit: u32, due: impl Fn(&Deal) -> bool) -> Vec<DealId> {
    let batch = DEALS.with(|d| take_in_turn(&d.borrow(), FEE_CURSOR.get(), limit, due));
    if let Some(last) = batch.last() {
        FEE_CURSOR.set(Some(*last));
    }
    batch
}

/// The auto-finalize sweep's next batch: up to `limit` disputes
/// matching `due`, starting after the last dispute of the previous
/// batch.
pub fn next_dispute_batch(limit: u32, due: impl Fn(&Dispute) -> bool) -> Vec<DisputeId> {
    let batch = DISPUTES.with(|d| take_in_turn(&d.borrow(), FINALIZE_CURSOR.get(), limit, due));
    if let Some(last) = batch.last() {
        FINALIZE_CURSOR.set(Some(*last));
    }
    batch
}

// --- Deal storage ---

/// Atomically allocates a unique `DealId`, builds the deal via `build`, and
/// inserts it into the store.
///
/// This is the **only** public way to create a deal — guaranteeing that every
/// stored deal has a unique, canister-assigned ID.  The `build` closure
/// receives the freshly allocated ID so it can derive subaccounts and populate
/// the struct.  After `build` returns, the deal's `id` field is forcibly set
/// to the allocated value (belt-and-suspenders) before insertion.
pub fn insert_new_deal(build: impl FnOnce(DealId) -> Deal) -> Deal {
    let deal_id = allocate_deal_id();
    let mut deal = build(deal_id);
    deal.id = deal_id;
    DEALS.with(|d| d.borrow_mut().insert(deal_id, deal.clone()));
    deal
}

/// Removes a deal from the store.
///
/// Only `services::deals::create` calls this, to undo its own insert when
/// the ledger refuses the creator's first deposit: no money has moved, so a record would
/// only let anyone grow the state for free with calls that are bound to
/// fail. Every other deal keeps its record for the audit trail.
pub fn remove_deal(deal_id: DealId) {
    DEALS.with(|d| {
        d.borrow_mut().remove(&deal_id);
    });
}

#[must_use]
pub fn get_deal(deal_id: DealId) -> Option<Deal> {
    DEALS.with(|d| d.borrow().get(&deal_id).cloned())
}

/// Runs `f` with a mutable reference to the deal, returning `Some(R)` if the deal exists.
pub fn with_deal<R>(deal_id: DealId, f: impl FnOnce(&mut Deal) -> R) -> Option<R> {
    DEALS.with(|d| d.borrow_mut().get_mut(&deal_id).map(f))
}

/// Runs `f` with a read-only reference to the full deal map.
pub fn with_deals<R>(f: impl FnOnce(&BTreeMap<DealId, Deal>) -> R) -> R {
    DEALS.with(|d| f(&d.borrow()))
}

/// Returns the total number of deals in storage.
///
/// Used by the ICRC-7 layer for `icrc7_total_supply`.
#[must_use]
pub fn deal_count() -> u64 {
    DEALS.with(|d| d.borrow().len() as u64)
}

/// Counts non-terminal deals created by `principal`.
///
/// Terminal statuses are: `Settled`, `Refunded`, `Cancelled`,
/// `Rejected`, `ArbitratedSettled`, `ArbitratedRefunded`. `Disputed`
/// is **non-terminal** — funds are still in escrow pending resolution.
#[must_use]
pub fn count_active_deals_for(principal: Principal) -> u32 {
    DEALS.with(|d| {
        u32::try_from(
            d.borrow()
                .values()
                .filter(|deal| {
                    deal.created_by == principal
                        && !matches!(
                            deal.status,
                            DealStatus::Settled
                                | DealStatus::Refunded
                                | DealStatus::Cancelled
                                | DealStatus::Rejected
                                | DealStatus::ArbitratedSettled
                                | DealStatus::ArbitratedRefunded
                                | DealStatus::Aborted
                        )
                })
                .count(),
        )
        .unwrap_or(u32::MAX)
    })
}

/// Returns `(positive, concluded)` deal counts for a principal's reliability.
///
/// - **positive**: deals with status `Settled`, `Refunded`, `ArbitratedSettled`, or
///   `ArbitratedRefunded`. Arbitrated outcomes count alongside unilateral ones — a deal that ended
///   in a fund-release decision is positive regardless of whether it took arbitration to get there.
/// - **concluded**: positive + counterparty rejections (where `updated_by != created_by`).
///
/// Deals that are `Created`, `Funded`, `Disputed`, `Cancelled`, or
/// self-rejected are excluded. `Disputed` is non-terminal — funds
/// are still escrowed and the outcome isn't yet known.
#[must_use]
pub fn compute_reliability_for(principal: Principal) -> (u32, u32) {
    DEALS.with(|d| {
        let (mut positive, mut concluded) = (0_u32, 0_u32);
        for deal in d.borrow().values() {
            if deal.created_by != principal {
                continue;
            }
            match deal.status {
                // Arbitrated outcomes count as positive just like their
                // unilateral counterparts — successful resolution via
                // arbitration is still a "deal that ended in a fund-
                // release decision". `Aborted` is a mutually-agreed
                // refund (both parties signed `No`) — it's a clean
                // resolution like `Refunded`, so it counts the same
                // way for reliability purposes.
                DealStatus::Settled
                | DealStatus::Refunded
                | DealStatus::ArbitratedSettled
                | DealStatus::ArbitratedRefunded
                | DealStatus::Aborted => {
                    positive = positive.saturating_add(1);
                    concluded = concluded.saturating_add(1);
                }
                DealStatus::Rejected if deal.updated_by.is_some_and(|by| by != principal) => {
                    concluded = concluded.saturating_add(1);
                }
                _ => {}
            }
        }
        (positive, concluded)
    })
}

fn allocate_deal_id() -> DealId {
    NEXT_DEAL_ID.with(|id| {
        let mut id = id.borrow_mut();
        let current = *id;
        *id = current.checked_add(1).expect("DealId overflow");
        current
    })
}

// --- Dispute storage ---

/// Atomically allocates a unique `DisputeId`, builds the dispute via `build`,
/// and inserts it into the store.
///
/// The **only** public way to create a dispute — guarantees every stored
/// dispute has a canister-assigned ID. The `build` closure receives the
/// freshly allocated ID; after `build` returns, the dispute's `id` field
/// is forcibly set to the allocated value before insertion (matches the
/// `insert_new_deal` belt-and-suspenders pattern).
pub fn insert_new_dispute(build: impl FnOnce(DisputeId) -> Dispute) -> Dispute {
    let dispute_id = allocate_dispute_id();
    let mut dispute = build(dispute_id);
    dispute.id = dispute_id;
    DISPUTES.with(|d| d.borrow_mut().insert(dispute_id, dispute.clone()));
    dispute
}

#[must_use]
pub fn get_dispute(dispute_id: DisputeId) -> Option<Dispute> {
    DISPUTES.with(|d| d.borrow().get(&dispute_id).cloned())
}

/// Runs `f` with a mutable reference to the dispute, returning `Some(R)`
/// if the dispute exists.
pub fn with_dispute<R>(dispute_id: DisputeId, f: impl FnOnce(&mut Dispute) -> R) -> Option<R> {
    DISPUTES.with(|d| d.borrow_mut().get_mut(&dispute_id).map(f))
}

/// Runs `f` with a read-only reference to the full dispute map.
pub fn with_disputes<R>(f: impl FnOnce(&BTreeMap<DisputeId, Dispute>) -> R) -> R {
    DISPUTES.with(|d| f(&d.borrow()))
}

/// Runs `f` with a mutable reference to the full dispute map. Used by the
/// auto-finalize sweep to iterate without per-call clone.
pub fn with_disputes_mut<R>(f: impl FnOnce(&mut BTreeMap<DisputeId, Dispute>) -> R) -> R {
    DISPUTES.with(|d| f(&mut d.borrow_mut()))
}

#[must_use]
pub fn dispute_count() -> u64 {
    DISPUTES.with(|d| d.borrow().len() as u64)
}

fn allocate_dispute_id() -> DisputeId {
    NEXT_DISPUTE_ID.with(|id| {
        let mut id = id.borrow_mut();
        let current = *id;
        *id = current.checked_add(1).expect("DisputeId overflow");
        current
    })
}

// --- Arbitrator storage ---

/// Inserts or replaces an arbitrator profile keyed by principal.
///
/// Used by `services::arbitrators::admin_register` (idempotent
/// re-registration that reactivates Suspended/Deregistered profiles)
/// and by `services::disputes::apply_score_updates` (called from
/// `finalize` to bump per-arbitrator score counters).
pub fn upsert_arbitrator(profile: ArbitratorProfile) {
    ARBITRATORS.with(|a| a.borrow_mut().insert(profile.principal, profile));
}

#[must_use]
pub fn get_arbitrator(principal: Principal) -> Option<ArbitratorProfile> {
    ARBITRATORS.with(|a| a.borrow().get(&principal).cloned())
}

/// Runs `f` with a mutable reference to the arbitrator profile, returning
/// `Some(R)` if the arbitrator exists.
pub fn with_arbitrator<R>(
    principal: Principal,
    f: impl FnOnce(&mut ArbitratorProfile) -> R,
) -> Option<R> {
    ARBITRATORS.with(|a| a.borrow_mut().get_mut(&principal).map(f))
}

/// Runs `f` with a read-only reference to the full arbitrator map. Used by
/// `services::arbitrators::select_panel` to enumerate eligible arbitrators.
pub fn with_arbitrators<R>(f: impl FnOnce(&BTreeMap<Principal, ArbitratorProfile>) -> R) -> R {
    ARBITRATORS.with(|a| f(&a.borrow()))
}

#[must_use]
pub fn arbitrator_count() -> u64 {
    ARBITRATORS.with(|a| a.borrow().len() as u64)
}

// --- Processing lock ---

/// The per-deal processing lock, released when dropped.
///
/// Dropping is what makes the lock safe across `await`: when a call
/// traps after an inter-canister call, the executor cancels the
/// pending future and its locals are dropped, so the lock taken before
/// the first `await` is released even though the code after it never
/// runs. Explicit release calls would be skipped on that path and leave
/// the deal blocked until the next upgrade.
#[must_use = "the lock is released as soon as the guard is dropped"]
pub struct DealLock {
    deal_id: DealId,
}

impl Drop for DealLock {
    fn drop(&mut self) {
        release_lock(self.deal_id);
    }
}

/// Takes the processing lock of `deal_id`, or fails if another call
/// holds it. Keep the returned guard alive for as long as the lock is
/// needed.
pub fn lock_deal(deal_id: DealId) -> Result<DealLock, EscrowError> {
    try_acquire_lock(deal_id)?;
    Ok(DealLock { deal_id })
}

fn try_acquire_lock(deal_id: DealId) -> Result<(), EscrowError> {
    PROCESSING.with(|p| {
        if p.borrow().contains(&deal_id) {
            Err(EscrowError::ValidationError(
                "Deal is currently being processed".to_owned(),
            ))
        } else {
            p.borrow_mut().insert(deal_id);
            Ok(())
        }
    })
}

fn release_lock(deal_id: DealId) {
    PROCESSING.with(|p| {
        p.borrow_mut().remove(&deal_id);
    });
}

// --- Stable storage ---
//
// `save_state` / `restore_state` round-trip the entire `StableState`
// blob through `storage::stable_save` / `storage::stable_restore`.
// Candid encoding handles forward-compatible *variant* additions,
// but record-field renames or removals on `Deal` (or any nested
// struct) are NOT upgrade-safe — `stable_restore` will trap on any
// state that was saved with the prior schema. The project is
// pre-1.0 and matches PR #39's "strip dev-mode backward-compat
// scaffolding" stance: schema breaks are landed without migration
// shims and re-deployed via `dfx deploy --mode reinstall`. If a
// future change needs to preserve in-flight state across an
// upgrade, add a versioned `StableState` enum and a per-version
// migration here.

pub fn save_state() {
    let config: Config = CONFIG.with(|c| c.borrow().clone());
    let deals = DEALS.with(|d| d.borrow().clone());
    let next_deal_id = NEXT_DEAL_ID.with(|id| *id.borrow());
    let disputes = DISPUTES.with(|d| d.borrow().clone());
    let next_dispute_id = NEXT_DISPUTE_ID.with(|id| *id.borrow());
    let arbitrators = ARBITRATORS.with(|a| a.borrow().clone());

    let state = StableState {
        config,
        deals,
        next_deal_id,
        disputes,
        next_dispute_id,
        arbitrators,
    };

    storage::stable_save((state,)).expect("Save failed");
}

pub fn restore_state() {
    let result: Result<(StableState,), String> = storage::stable_restore();

    let state = match result {
        Ok((s,)) => s,
        Err(e) => {
            trap(format!("Failed to restore stable state: {e:?}"));
        }
    };

    let StableState {
        config,
        deals,
        next_deal_id,
        disputes,
        next_dispute_id,
        arbitrators,
    } = state;

    CONFIG.with(|c| *c.borrow_mut() = config);
    DEALS.with(|d| *d.borrow_mut() = deals);
    NEXT_DEAL_ID.with(|id| *id.borrow_mut() = next_deal_id);
    DISPUTES.with(|d| *d.borrow_mut() = disputes);
    NEXT_DISPUTE_ID.with(|id| *id.borrow_mut() = next_dispute_id);
    ARBITRATORS.with(|a| *a.borrow_mut() = arbitrators);
}

#[cfg(test)]
mod tests {
    use std::{
        collections::{BTreeMap, BTreeSet},
        panic::catch_unwind,
    };

    use candid::Principal;

    use super::{get_deal, insert_new_deal, lock_deal, with_deal, with_deals};
    use crate::types::{
        asset::Asset,
        deal::{Consent, Deal, DealFees, DealStatus, ExpiryPolicy, Signature, TokenSnapshot},
    };

    fn test_principal(id: u8) -> Principal {
        Principal::from_slice(&[id])
    }

    fn make_stored_deal(status: DealStatus) -> Deal {
        insert_new_deal(|deal_id| Deal {
            id: deal_id,
            payer: Some(test_principal(1)),
            recipient: None,
            asset: Asset::Icrc(test_principal(99)),
            token: TokenSnapshot::default(),
            amount: 1000,
            created_at_ns: 100,
            created_by: test_principal(1),
            updated_at_ns: None,
            updated_by: None,
            expires_at_ns: 200,
            status,
            escrow_subaccount: vec![0_u8; 32],
            funded_at_ns: None,
            settled_at_ns: None,
            refunded_at_ns: None,
            funding_tx: None,
            payout_tx: None,
            refund_tx: None,
            claim_code: None,
            payer_consent: Consent::Accepted,
            recipient_consent: Consent::Pending,
            metadata: None,
            dispute: None,
            panel_size: None,
            fees: DealFees::default(),
            payer_signature: Signature::Empty,
            recipient_signature: Signature::Empty,
            pending_payout: None,
            awaiting_arbitrators_since_ns: None,
            expiry_policy: ExpiryPolicy::default(),
        })
    }

    #[test]
    fn insert_and_retrieve() {
        let deal = make_stored_deal(DealStatus::Created);
        let loaded = get_deal(deal.id).expect("deal should exist");
        assert_eq!(loaded.id, deal.id);
        assert_eq!(loaded.status, DealStatus::Created);
    }

    #[test]
    fn returns_none_for_unknown_id() {
        assert!(get_deal(999_999).is_none());
    }

    #[test]
    fn ids_are_sequential() {
        let a = make_stored_deal(DealStatus::Created);
        let b = make_stored_deal(DealStatus::Created);
        assert_eq!(b.id, a.id + 1);
    }

    #[test]
    fn ids_are_globally_unique() {
        let mut seen = BTreeSet::new();
        for _ in 0..100 {
            let deal = make_stored_deal(DealStatus::Created);
            assert!(seen.insert(deal.id), "duplicate DealId: {}", deal.id);
        }
    }

    #[test]
    fn builder_cannot_forge_id() {
        let deal = insert_new_deal(|_deal_id| Deal {
            id: 999_999_999,
            payer: Some(test_principal(1)),
            recipient: None,
            asset: Asset::Icrc(test_principal(99)),
            token: TokenSnapshot::default(),
            amount: 1000,
            created_at_ns: 100,
            created_by: test_principal(1),
            updated_at_ns: None,
            updated_by: None,
            expires_at_ns: 200,
            status: DealStatus::Created,
            escrow_subaccount: vec![0_u8; 32],
            funded_at_ns: None,
            settled_at_ns: None,
            refunded_at_ns: None,
            funding_tx: None,
            payout_tx: None,
            refund_tx: None,
            claim_code: None,
            payer_consent: Consent::Accepted,
            recipient_consent: Consent::Pending,
            metadata: None,
            dispute: None,
            panel_size: None,
            fees: DealFees::default(),
            payer_signature: Signature::Empty,
            recipient_signature: Signature::Empty,
            pending_payout: None,
            awaiting_arbitrators_since_ns: None,
            expiry_policy: ExpiryPolicy::default(),
        });
        assert_ne!(deal.id, 999_999_999);
        assert!(get_deal(deal.id).is_some());
        assert!(get_deal(999_999_999).is_none());
    }

    #[test]
    fn with_deal_mutates_in_place() {
        let deal = make_stored_deal(DealStatus::Created);
        with_deal(deal.id, |d| {
            d.status = DealStatus::Funded;
            d.funded_at_ns = Some(500);
        });

        let loaded = get_deal(deal.id).unwrap();
        assert_eq!(loaded.status, DealStatus::Funded);
        assert_eq!(loaded.funded_at_ns, Some(500));
    }

    #[test]
    fn with_deals_reads_all() {
        let deal = make_stored_deal(DealStatus::Created);
        let found = with_deals(|deals: &BTreeMap<_, _>| deals.values().any(|d| d.id == deal.id));
        assert!(found);
    }

    #[test]
    fn deal_count_reflects_insertions() {
        let before = super::deal_count();
        make_stored_deal(DealStatus::Created);
        make_stored_deal(DealStatus::Funded);
        assert_eq!(super::deal_count(), before + 2);
    }

    #[test]
    fn lock_prevents_double_processing() {
        let id = 9_999_999;
        let lock = lock_deal(id).expect("first lock");
        assert!(lock_deal(id).is_err());
        drop(lock);
        let again = lock_deal(id).expect("lock after release");
        drop(again);
    }

    #[test]
    fn lock_is_released_when_the_guard_unwinds() {
        let id = 9_999_998;
        let result = catch_unwind(|| {
            let _lock = lock_deal(id).expect("lock");
            panic!("trap while holding the lock");
        });
        assert!(result.is_err());
        assert!(lock_deal(id).is_ok());
    }

    // --- Dispute storage ---

    use super::{
        arbitrator_count, dispute_count, get_arbitrator, get_dispute, insert_new_dispute,
        upsert_arbitrator, with_arbitrator, with_arbitrators, with_dispute, with_disputes,
    };
    use crate::types::{
        arbitrator::{ArbitratorProfile, ArbitratorStatus},
        dispute::{Dispute, DisputeOutcome, DisputePhase, PanelMember, Vote},
    };

    fn make_dispute(deal_id: u64) -> Dispute {
        insert_new_dispute(|dispute_id| Dispute {
            id: dispute_id,
            deal_id,
            opened_by: test_principal(1),
            opened_at_ns: 100,
            phase: DisputePhase::Evidence,
            evidence_deadline_ns: 200,
            voting_deadline_ns: 300,
            panel: vec![PanelMember {
                principal: test_principal(2),
                vote: None,
                paid_at_ns: None,
                payout_tx: None,
            }],
            evidence: vec![],
            arbitration_fee: 1_000,
            outcome: None,
            payer_withdraw_proposal: None,
            recipient_withdraw_proposal: None,
            unused_reserve_refund_tx: None,
            replaced_arbitrators: vec![],
        })
    }

    #[test]
    fn insert_and_retrieve_dispute() {
        let dispute = make_dispute(7);
        let loaded = get_dispute(dispute.id).expect("dispute should exist");
        assert_eq!(loaded.id, dispute.id);
        assert_eq!(loaded.deal_id, 7);
    }

    #[test]
    fn dispute_ids_are_sequential() {
        let a = make_dispute(1);
        let b = make_dispute(2);
        assert_eq!(b.id, a.id + 1);
    }

    #[test]
    fn dispute_count_reflects_inserts() {
        let before = dispute_count();
        make_dispute(1);
        make_dispute(2);
        assert_eq!(dispute_count(), before + 2);
    }

    #[test]
    fn with_dispute_mutates_in_place() {
        let dispute = make_dispute(99);
        let res = with_dispute(dispute.id, |d| {
            d.phase = DisputePhase::Voting;
            d.outcome = Some(DisputeOutcome::Settled {
                cc: 2,
                ic: 1,
                abstain: 0,
            });
            d.panel[0].vote = Some(Vote::ConcludedCorrectly);
            "ok"
        });
        assert_eq!(res, Some("ok"));
        let reloaded = get_dispute(dispute.id).unwrap();
        assert_eq!(reloaded.phase, DisputePhase::Voting);
        assert!(matches!(
            reloaded.outcome,
            Some(DisputeOutcome::Settled { .. })
        ));
        assert_eq!(reloaded.panel[0].vote, Some(Vote::ConcludedCorrectly));
    }

    #[test]
    fn with_dispute_returns_none_for_unknown() {
        assert!(with_dispute(9_999_999, |_| ()).is_none());
    }

    #[test]
    fn with_disputes_iterates_all() {
        make_dispute(11);
        make_dispute(12);
        let count = with_disputes(|map| map.values().filter(|d| d.deal_id >= 11).count());
        assert!(count >= 2);
    }

    // --- Arbitrator storage ---

    fn make_arbitrator(p: u8) -> ArbitratorProfile {
        let profile = ArbitratorProfile {
            principal: test_principal(p),
            registered_at_ns: 100,
            registered_by: test_principal(200),
            disputes_assigned: 0,
            disputes_voted: 0,
            disputes_with_majority: 0,
            score: None,
            status: ArbitratorStatus::Active,
        };
        upsert_arbitrator(profile.clone());
        profile
    }

    #[test]
    fn upsert_and_retrieve_arbitrator() {
        let profile = make_arbitrator(50);
        let loaded = get_arbitrator(profile.principal).expect("present");
        assert_eq!(loaded.principal, profile.principal);
        assert_eq!(loaded.status, ArbitratorStatus::Active);
    }

    #[test]
    fn upsert_replaces_existing() {
        let profile = make_arbitrator(51);
        let mut updated = profile.clone();
        updated.disputes_assigned = 5;
        updated.status = ArbitratorStatus::Suspended;
        upsert_arbitrator(updated);
        let loaded = get_arbitrator(profile.principal).unwrap();
        assert_eq!(loaded.disputes_assigned, 5);
        assert_eq!(loaded.status, ArbitratorStatus::Suspended);
    }

    #[test]
    fn with_arbitrator_mutates_in_place() {
        let profile = make_arbitrator(52);
        let res = with_arbitrator(profile.principal, |a| {
            a.disputes_assigned += 1;
            a.disputes_voted += 1;
            a.disputes_with_majority += 1;
        });
        assert!(res.is_some());
        let loaded = get_arbitrator(profile.principal).unwrap();
        assert_eq!(loaded.disputes_assigned, 1);
        assert_eq!(loaded.disputes_voted, 1);
        assert_eq!(loaded.disputes_with_majority, 1);
    }

    #[test]
    fn arbitrator_count_reflects_inserts() {
        let before = arbitrator_count();
        make_arbitrator(60);
        make_arbitrator(61);
        assert_eq!(arbitrator_count(), before + 2);
    }

    #[test]
    fn with_arbitrators_filters_active() {
        make_arbitrator(70);
        make_arbitrator(71);
        with_arbitrator(test_principal(71), |a| {
            a.status = ArbitratorStatus::Suspended;
        });
        let active = with_arbitrators(|map| {
            map.values()
                .filter(|a| {
                    matches!(a.status, ArbitratorStatus::Active)
                        && (a.principal == test_principal(70) || a.principal == test_principal(71))
                })
                .count()
        });
        assert_eq!(active, 1);
    }
}

#[cfg(test)]
mod sweep_batch_tests {
    use std::collections::BTreeMap;

    use super::take_in_turn;

    fn map(keys: &[u64]) -> BTreeMap<u64, bool> {
        keys.iter().map(|k| (*k, true)).collect()
    }

    #[test]
    fn starts_from_the_first_key_without_a_cursor() {
        assert_eq!(
            take_in_turn(&map(&[1, 2, 3]), None, 2, |_| true),
            vec![1, 2]
        );
    }

    #[test]
    fn starts_after_the_cursor_and_wraps_around() {
        assert_eq!(
            take_in_turn(&map(&[1, 2, 3, 4]), Some(2), 3, |_| true),
            vec![3, 4, 1]
        );
    }

    #[test]
    fn never_returns_a_key_twice() {
        assert_eq!(
            take_in_turn(&map(&[1, 2, 3]), Some(2), 10, |_| true),
            vec![3, 1, 2]
        );
    }

    #[test]
    fn skips_keys_that_are_not_due() {
        let mut m = map(&[1, 2, 3, 4]);
        m.insert(3, false);
        assert_eq!(take_in_turn(&m, Some(1), 10, |due| *due), vec![2, 4, 1]);
    }

    #[test]
    fn reaches_every_due_key_when_a_full_batch_keeps_failing() {
        // Keys 1..=3 stay due forever (their dispatch always fails); key 4
        // is due too. With a batch of 3, the second batch must reach it.
        let m = map(&[1, 2, 3, 4]);
        let first = take_in_turn(&m, None, 3, |_| true);
        assert_eq!(first, vec![1, 2, 3]);
        let second = take_in_turn(&m, first.last().copied(), 3, |_| true);
        assert!(second.contains(&4));
    }
}

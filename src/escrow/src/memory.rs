use core::{
    cell::{Cell, RefCell},
    ops::Bound::{Excluded, Unbounded},
};
use std::{borrow::Cow, collections::BTreeSet};

use candid::{decode_one, encode_one, CandidType, Deserialize, Principal};
use ic_cdk::{
    stable::{stable_read, stable_size},
    trap,
};
use ic_stable_structures::{
    memory_manager::{MemoryId, MemoryManager, VirtualMemory},
    storable::Bound,
    DefaultMemoryImpl, Memory, StableBTreeMap, StableCell, Storable,
};

use crate::{
    api::deals::errors::EscrowError,
    ledger::{reusable_created_at_time, TransferKey, TransferLeg},
    types::{
        arbitrator::ArbitratorProfile,
        deal::{Deal, DealId, DealStatus},
        dispute::{Dispute, DisputeId},
        state::Config,
    },
};

// --- Stable memory layout ---
//
// Deals, disputes, arbitrators and the two ID counters live in stable
// memory, each in its own virtual memory of one `MemoryManager`, so an
// upgrade copies nothing: `pre_upgrade` only writes the small `Config`.
//
// A `MemoryId` belongs to its structure for the life of the canister.
// Never reuse or renumber one: the bytes written under it survive every
// upgrade. A new structure takes the next free id.

/// `Config`, written by `pre_upgrade` and read back by `post_upgrade`.
const CONFIG_MEMORY_ID: MemoryId = MemoryId::new(0);
/// `DealId -> Deal`.
const DEALS_MEMORY_ID: MemoryId = MemoryId::new(1);
/// The next `DealId` to allocate.
const NEXT_DEAL_ID_MEMORY_ID: MemoryId = MemoryId::new(2);
/// `DisputeId -> Dispute`.
const DISPUTES_MEMORY_ID: MemoryId = MemoryId::new(3);
/// The next `DisputeId` to allocate.
const NEXT_DISPUTE_ID_MEMORY_ID: MemoryId = MemoryId::new(4);
/// `Principal -> ArbitratorProfile`.
const ARBITRATORS_MEMORY_ID: MemoryId = MemoryId::new(5);

type StableMemory = VirtualMemory<DefaultMemoryImpl>;

pub type DealMap = StableBTreeMap<DealId, Deal, StableMemory>;
pub type DisputeMap = StableBTreeMap<DisputeId, Dispute, StableMemory>;
pub type ArbitratorMap = StableBTreeMap<Principal, ArbitratorProfile, StableMemory>;

fn stable_memory(id: MemoryId) -> StableMemory {
    MEMORY_MANAGER.with(|m| m.borrow().get(id))
}

thread_local! {
    // The crate's idiom: each structure is opened lazily on first use.
    // Opening only traps (inside the crate) on a layout version it
    // cannot read, where there is nothing sensible left to do.
    static MEMORY_MANAGER: RefCell<MemoryManager<DefaultMemoryImpl>> =
        RefCell::new(MemoryManager::init(DefaultMemoryImpl::default()));

    /// Heap copy of the configuration: small and bounded, so it is
    /// persisted whole by `save_state` instead of on every change.
    pub static CONFIG: RefCell<Config> = RefCell::new(Config::default());
    static DEALS: RefCell<DealMap> =
        RefCell::new(StableBTreeMap::init(stable_memory(DEALS_MEMORY_ID)));
    static NEXT_DEAL_ID: RefCell<StableCell<DealId, StableMemory>> =
        RefCell::new(StableCell::init(stable_memory(NEXT_DEAL_ID_MEMORY_ID), 1));
    /// Transient lock preventing concurrent async processing of the same deal.
    static PROCESSING: RefCell<BTreeSet<DealId>> = const { RefCell::new(BTreeSet::new()) };
    static DISPUTES: RefCell<DisputeMap> =
        RefCell::new(StableBTreeMap::init(stable_memory(DISPUTES_MEMORY_ID)));
    static NEXT_DISPUTE_ID: RefCell<StableCell<DisputeId, StableMemory>> =
        RefCell::new(StableCell::init(stable_memory(NEXT_DISPUTE_ID_MEMORY_ID), 1));
    static ARBITRATORS: RefCell<ArbitratorMap> =
        RefCell::new(StableBTreeMap::init(stable_memory(ARBITRATORS_MEMORY_ID)));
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

// --- Stored values ---
//
// Values are stored as Candid and decoded entry by entry when read, not
// at upgrade time. How a stored type may change without breaking the
// entries already written: docs/ai/backend/patterns.md, "Stable storage
// and upgrades".

fn encode_stored<T: CandidType>(value: &T) -> Vec<u8> {
    encode_one(value).unwrap_or_else(|e| trap(format!("Failed to encode a stored value: {e}")))
}

fn decode_stored<T: CandidType + for<'de> Deserialize<'de>>(bytes: &[u8]) -> T {
    decode_one(bytes).unwrap_or_else(|e| trap(format!("Failed to decode a stored value: {e}")))
}

macro_rules! candid_storable {
    ($($t:ty),+ $(,)?) => {$(
        impl Storable for $t {
            const BOUND: Bound = Bound::Unbounded;

            fn to_bytes(&self) -> Cow<'_, [u8]> {
                Cow::Owned(encode_stored(self))
            }

            fn into_bytes(self) -> Vec<u8> {
                encode_stored(&self)
            }

            fn from_bytes(bytes: Cow<[u8]>) -> Self {
                decode_stored(&bytes)
            }
        }
    )+};
}

candid_storable!(Deal, Dispute, ArbitratorProfile, Config);

// --- Sweep batches ---

/// Returns up to `limit` keys of `map` whose value is `due`, starting
/// right after `cursor` and wrapping around to the first key.
///
/// The sweeps take their batches in turn this way: a batch that keeps
/// failing (for example a ledger that never answers) no longer comes
/// back first on every run, so the items after it are reached too.
fn take_in_turn<V: Storable, M: Memory>(
    map: &StableBTreeMap<u64, V, M>,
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
        .filter(|entry| due(&entry.value()))
        .take(limit)
        .map(|entry| *entry.key())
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
    DEALS.with(|d| d.borrow().get(&deal_id))
}

/// Runs `f` with a mutable reference to the deal, returning `Some(R)` if the deal exists.
///
/// The deal is read, handed to `f` and written back within the same
/// borrow, so no other access can interleave.
pub fn with_deal<R>(deal_id: DealId, f: impl FnOnce(&mut Deal) -> R) -> Option<R> {
    DEALS.with(|d| {
        let mut deals = d.borrow_mut();
        let mut deal = deals.get(&deal_id)?;
        let result = f(&mut deal);
        deals.insert(deal_id, deal);
        Some(result)
    })
}

/// Returns the key of `leg` of deal `deal_id`, recording on the deal
/// the `created_at_time` it carries when there is none to reuse (see
/// `ledger::reusable_created_at_time`).
///
/// Call it right before sending the transfer, never after: the record
/// is committed when the call goes out, so it survives a reply that
/// never comes back, and the retry sends the same transaction.
pub fn deal_transfer_key(
    deal_id: DealId,
    leg: TransferLeg,
    now: u64,
) -> Result<TransferKey, EscrowError> {
    let created_at_time = with_deal(deal_id, |deal| {
        let time = reusable_created_at_time(deal.transfer_created_at_ns, now);
        deal.transfer_created_at_ns = Some(time);
        time
    })
    .ok_or(EscrowError::NotFound)?;
    Ok(TransferKey::for_deal(deal_id, leg, created_at_time))
}

/// Runs `f` with a read-only reference to the full deal map.
///
/// Every value the map yields is decoded from stable memory: prefer
/// `keys` / `keys_range` when the deals themselves are not needed.
pub fn with_deals<R>(f: impl FnOnce(&DealMap) -> R) -> R {
    DEALS.with(|d| f(&d.borrow()))
}

/// Returns the total number of deals in storage.
///
/// Used by the ICRC-7 layer for `icrc7_total_supply`.
#[must_use]
pub fn deal_count() -> u64 {
    DEALS.with(|d| d.borrow().len())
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

fn allocate_deal_id() -> DealId {
    NEXT_DEAL_ID.with(|id| {
        let mut id = id.borrow_mut();
        let current = *id.get();
        id.set(current.checked_add(1).expect("DealId overflow"));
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
    DISPUTES.with(|d| d.borrow().get(&dispute_id))
}

/// Runs `f` with a mutable reference to the dispute, returning `Some(R)`
/// if the dispute exists. Read, mutated and written back within one
/// borrow, like [`with_deal`].
pub fn with_dispute<R>(dispute_id: DisputeId, f: impl FnOnce(&mut Dispute) -> R) -> Option<R> {
    DISPUTES.with(|d| {
        let mut disputes = d.borrow_mut();
        let mut dispute = disputes.get(&dispute_id)?;
        let result = f(&mut dispute);
        disputes.insert(dispute_id, dispute);
        Some(result)
    })
}

/// Runs `f` with a read-only reference to the full dispute map.
pub fn with_disputes<R>(f: impl FnOnce(&DisputeMap) -> R) -> R {
    DISPUTES.with(|d| f(&d.borrow()))
}

/// Runs `f` with a mutable reference to the full dispute map. A changed
/// dispute must be written back with `insert`.
pub fn with_disputes_mut<R>(f: impl FnOnce(&mut DisputeMap) -> R) -> R {
    DISPUTES.with(|d| f(&mut d.borrow_mut()))
}

#[must_use]
pub fn dispute_count() -> u64 {
    DISPUTES.with(|d| d.borrow().len())
}

fn allocate_dispute_id() -> DisputeId {
    NEXT_DISPUTE_ID.with(|id| {
        let mut id = id.borrow_mut();
        let current = *id.get();
        id.set(current.checked_add(1).expect("DisputeId overflow"));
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
    ARBITRATORS.with(|a| a.borrow().get(&principal))
}

/// Runs `f` with a mutable reference to the arbitrator profile, returning
/// `Some(R)` if the arbitrator exists. Read, mutated and written back
/// within one borrow, like [`with_deal`].
pub fn with_arbitrator<R>(
    principal: Principal,
    f: impl FnOnce(&mut ArbitratorProfile) -> R,
) -> Option<R> {
    ARBITRATORS.with(|a| {
        let mut arbitrators = a.borrow_mut();
        let mut profile = arbitrators.get(&principal)?;
        let result = f(&mut profile);
        arbitrators.insert(principal, profile);
        Some(result)
    })
}

/// Runs `f` with a read-only reference to the full arbitrator map. Used by
/// `services::arbitrators::select_panel` to enumerate eligible arbitrators.
pub fn with_arbitrators<R>(f: impl FnOnce(&ArbitratorMap) -> R) -> R {
    ARBITRATORS.with(|a| f(&a.borrow()))
}

#[must_use]
pub fn arbitrator_count() -> u64 {
    ARBITRATORS.with(|a| a.borrow().len())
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

// --- Upgrades ---
//
// Everything but `Config` already lives in stable memory, so an upgrade
// only writes the configuration and reads it back: a cost bounded by
// the size of `Config`, whatever the number of deals.

/// The first bytes of the layout used before the stable structures: the
/// whole state, Candid-encoded at offset 0 by `ic_cdk::storage::stable_save`.
const LEGACY_LAYOUT_MAGIC: &[u8; 4] = b"DIDL";

pub fn save_state() {
    let config = CONFIG.with(|c| c.borrow().clone());
    StableCell::new(stable_memory(CONFIG_MEMORY_ID), config);
}

pub fn restore_state() {
    refuse_legacy_layout();
    let config = StableCell::init(stable_memory(CONFIG_MEMORY_ID), Config::default())
        .get()
        .clone();
    CONFIG.with(|c| *c.borrow_mut() = config);
    check_stored_entries_decode();
}

/// Traps when stable memory still holds the layout from before the
/// stable structures. The memory manager would take it for empty memory:
/// every deal would vanish and the deal IDs, hence the deal subaccounts,
/// would start again from 1. The pre-1.0 canister is reinstalled rather
/// than migrated, and this makes an upgrade from the old layout fail
/// instead of silently starting over.
fn refuse_legacy_layout() {
    if stable_size() == 0 {
        return;
    }
    let mut magic = [0_u8; 4];
    stable_read(0, &mut magic);
    if &magic == LEGACY_LAYOUT_MAGIC {
        trap(
            "Stable memory holds the layout from before the stable structures: \
             reinstall the canister",
        );
    }
}

/// Decodes the oldest entry of each map, so a schema change the stored
/// entries can no longer decode fails the upgrade, which is then rolled
/// back, rather than every later read of those entries.
fn check_stored_entries_decode() {
    DEALS.with(|d| d.borrow().first_key_value());
    DISPUTES.with(|d| d.borrow().first_key_value());
    ARBITRATORS.with(|a| a.borrow().first_key_value());
}

#[cfg(test)]
mod tests {
    use std::{collections::BTreeSet, panic::catch_unwind};

    use candid::Principal;

    use super::{
        deal_count, deal_transfer_key, get_deal, insert_new_deal, lock_deal, with_deal, with_deals,
    };
    use crate::{
        api::deals::errors::EscrowError,
        ledger::{TransferLeg, CREATED_AT_TIME_REUSE_NS},
        types::{
            asset::Asset,
            deal::{Consent, Deal, DealFees, DealStatus, ExpiryPolicy, Signature, TokenSnapshot},
        },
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
            transfer_created_at_ns: None,
            awaiting_arbitrators_since_ns: None,
            expiry_policy: ExpiryPolicy::default(),
        })
    }

    #[test]
    fn a_deal_transfer_key_reuses_the_recorded_time_until_the_window_ends() {
        let deal = make_stored_deal(DealStatus::Funded);

        let first = deal_transfer_key(deal.id, TransferLeg::RefundPayout, 1_000).expect("deal");
        let retry = deal_transfer_key(deal.id, TransferLeg::RefundPayout, 5_000).expect("deal");
        let late_now = 1_000 + CREATED_AT_TIME_REUSE_NS;
        let late = deal_transfer_key(deal.id, TransferLeg::RefundPayout, late_now).expect("deal");

        assert_eq!(first.created_at_time, 1_000);
        assert_eq!(retry, first);
        assert_eq!(late.created_at_time, late_now);
        assert_eq!(
            get_deal(deal.id).and_then(|d| d.transfer_created_at_ns),
            Some(late_now)
        );
    }

    #[test]
    fn a_deal_transfer_key_of_a_missing_deal_is_not_found() {
        assert_eq!(
            deal_transfer_key(u64::MAX, TransferLeg::RefundPayout, 1),
            Err(EscrowError::NotFound)
        );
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
            transfer_created_at_ns: None,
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
        let found = with_deals(|deals| deals.values().any(|d| d.id == deal.id));
        assert!(found);
    }

    #[test]
    fn with_deal_on_an_unknown_id_stores_nothing() {
        let before = deal_count();
        assert!(with_deal(9_999_997, |d| d.status = DealStatus::Funded).is_none());
        assert!(get_deal(9_999_997).is_none());
        assert_eq!(deal_count(), before);
    }

    #[test]
    fn a_stored_deal_round_trips_every_field() {
        let deal = make_stored_deal(DealStatus::Disputed);
        with_deal(deal.id, |d| {
            d.claim_code = Some("code".to_owned());
            d.payer_signature = Signature::Yes;
        });
        let loaded = get_deal(deal.id).expect("stored");
        let mut expected = deal;
        expected.claim_code = Some("code".to_owned());
        expected.payer_signature = Signature::Yes;
        assert_eq!(format!("{loaded:?}"), format!("{expected:?}"));
    }

    #[test]
    fn deal_count_reflects_insertions() {
        let before = deal_count();
        make_stored_deal(DealStatus::Created);
        make_stored_deal(DealStatus::Funded);
        assert_eq!(deal_count(), before + 2);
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
    use ic_stable_structures::{DefaultMemoryImpl, StableBTreeMap};

    use super::take_in_turn;

    fn map(keys: &[u64]) -> StableBTreeMap<u64, bool, DefaultMemoryImpl> {
        let mut m = StableBTreeMap::init(DefaultMemoryImpl::default());
        for k in keys {
            m.insert(*k, true);
        }
        m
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

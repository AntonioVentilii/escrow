use core::{
    cell::{Cell, RefCell},
    ops::{
        Bound::{Excluded, Included, Unbounded},
        RangeInclusive,
    },
};
use std::{borrow::Cow, collections::BTreeSet};

use candid::{decode_one, encode_one, CandidType, Deserialize, Principal};
use ic_cdk::trap;
use ic_stable_structures::{
    memory_manager::{MemoryId, MemoryManager, VirtualMemory},
    storable::Bound,
    DefaultMemoryImpl, Memory, StableBTreeMap, StableCell, Storable,
};

use crate::{
    api::deals::errors::EscrowError,
    types::{
        arbitrator::ArbitratorProfile,
        deal::{Deal, DealId, DealStatus, ReliabilityCounts},
        dispute::{Dispute, DisputeId, DisputeOutcome, DisputePhase},
        icrc7::token_owner,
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
/// `(principal, DealId)` for each deal's creator, payer and recipient.
const DEALS_BY_PARTY_MEMORY_ID: MemoryId = MemoryId::new(6);
/// `(owner, DealId)`: who owns each deal's ICRC-7 token.
const DEALS_BY_OWNER_MEMORY_ID: MemoryId = MemoryId::new(7);
/// `(creator, DealId)` for each open deal.
const OPEN_DEALS_BY_CREATOR_MEMORY_ID: MemoryId = MemoryId::new(8);
/// `(expires_at_ns, DealId)` for each `Funded` deal.
const FUNDED_BY_EXPIRY_MEMORY_ID: MemoryId = MemoryId::new(9);
/// `Principal -> ReliabilityCounts`.
const RELIABILITY_MEMORY_ID: MemoryId = MemoryId::new(10);
/// `(principal, DisputeId)` for each dispute's panel and deal parties.
const DISPUTES_BY_PARTY_MEMORY_ID: MemoryId = MemoryId::new(11);
/// `DisputeId` of each dispute not resolved yet.
const OPEN_DISPUTES_MEMORY_ID: MemoryId = MemoryId::new(12);
/// The version of the indexes kept in memories 6 to 12.
const INDEX_VERSION_MEMORY_ID: MemoryId = MemoryId::new(13);

/// Bump when an index changes what it holds: the next upgrade then
/// rebuilds every index from the deals and disputes.
const INDEX_VERSION: u32 = 1;

type StableMemory = VirtualMemory<DefaultMemoryImpl>;

pub type DealMap = StableBTreeMap<DealId, Deal, StableMemory>;
pub type DisputeMap = StableBTreeMap<DisputeId, Dispute, StableMemory>;
pub type ArbitratorMap = StableBTreeMap<Principal, ArbitratorProfile, StableMemory>;
type KeySet<K> = StableBTreeMap<K, (), StableMemory>;
type ReliabilityMap = StableBTreeMap<Principal, ReliabilityCounts, StableMemory>;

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
    static DEALS_BY_PARTY: RefCell<KeySet<(Principal, DealId)>> =
        RefCell::new(StableBTreeMap::init(stable_memory(DEALS_BY_PARTY_MEMORY_ID)));
    static DEALS_BY_OWNER: RefCell<KeySet<(Principal, DealId)>> =
        RefCell::new(StableBTreeMap::init(stable_memory(DEALS_BY_OWNER_MEMORY_ID)));
    static OPEN_DEALS_BY_CREATOR: RefCell<KeySet<(Principal, DealId)>> =
        RefCell::new(StableBTreeMap::init(stable_memory(OPEN_DEALS_BY_CREATOR_MEMORY_ID)));
    static FUNDED_BY_EXPIRY: RefCell<KeySet<(u64, DealId)>> =
        RefCell::new(StableBTreeMap::init(stable_memory(FUNDED_BY_EXPIRY_MEMORY_ID)));
    static RELIABILITY: RefCell<ReliabilityMap> =
        RefCell::new(StableBTreeMap::init(stable_memory(RELIABILITY_MEMORY_ID)));
    static DISPUTES_BY_PARTY: RefCell<KeySet<(Principal, DisputeId)>> =
        RefCell::new(StableBTreeMap::init(stable_memory(DISPUTES_BY_PARTY_MEMORY_ID)));
    static OPEN_DISPUTES: RefCell<KeySet<DisputeId>> =
        RefCell::new(StableBTreeMap::init(stable_memory(OPEN_DISPUTES_MEMORY_ID)));
    /// 0 on a canister upgraded from a version without the indexes,
    /// whose memories 6 to 12 are then empty.
    static STORED_INDEX_VERSION: RefCell<StableCell<u32, StableMemory>> =
        RefCell::new(StableCell::init(stable_memory(INDEX_VERSION_MEMORY_ID), 0));
    /// Last entry of the expiry queue handed to the expiry sweep.
    /// Transient like `PROCESSING`: after an upgrade the sweep simply
    /// starts again from the first deal.
    static EXPIRY_CURSOR: Cell<Option<(u64, DealId)>> = const { Cell::new(None) };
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

candid_storable!(Deal, Dispute, ArbitratorProfile, Config, ReliabilityCounts);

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
    due: impl Fn(u64, &V) -> bool,
) -> Vec<u64> {
    let limit = usize::try_from(limit).unwrap_or(usize::MAX);
    let (after, up_to) = match cursor {
        Some(c) => (map.range((Excluded(c), Unbounded)), map.range(..=c)),
        None => (map.range(..), map.range(..0)),
    };
    after
        .chain(up_to)
        .filter(|entry| due(*entry.key(), &entry.value()))
        .take(limit)
        .map(|entry| *entry.key())
        .collect()
}

/// The expiry sweep's next batch: up to `limit` `Funded` deals whose
/// `expires_at_ns` is at most `now_ns`, starting after the last deal of
/// the previous batch and wrapping around, like [`take_in_turn`]. Reads
/// only the keys of the expiry queue, which holds the `Funded` deals
/// ordered by expiry, so it decodes no deal.
#[must_use]
pub fn next_expired_batch(limit: u32, now_ns: u64) -> Vec<DealId> {
    let limit = usize::try_from(limit).unwrap_or(usize::MAX);
    let last_due = (now_ns, DealId::MAX);
    let batch: Vec<(u64, DealId)> = FUNDED_BY_EXPIRY.with(|q| {
        let queue = q.borrow();
        let (after, up_to) = match EXPIRY_CURSOR.get().filter(|c| *c <= last_due) {
            Some(c) => (
                queue.keys_range((Excluded(c), Included(last_due))),
                queue.keys_range(..=c),
            ),
            None => (queue.keys_range(..=last_due), queue.keys_range(..(0, 0))),
        };
        after.chain(up_to).take(limit).collect()
    });
    if let Some(last) = batch.last() {
        EXPIRY_CURSOR.set(Some(*last));
    }
    batch.into_iter().map(|(_, deal_id)| deal_id).collect()
}

/// The escrow fee collection's next batch: up to `limit` deals matching
/// `due`, starting after the last deal of the previous batch. Kept apart
/// from the expiry cursor so a controller collecting fees does not make
/// the expiry sweep skip deals.
pub fn next_fee_batch(limit: u32, due: impl Fn(&Deal) -> bool) -> Vec<DealId> {
    let batch =
        DEALS.with(|d| take_in_turn(&d.borrow(), FEE_CURSOR.get(), limit, |_, deal| due(deal)));
    if let Some(last) = batch.last() {
        FEE_CURSOR.set(Some(*last));
    }
    batch
}

/// The auto-finalize sweep's next batch: up to `limit` disputes not
/// resolved yet and matching `due`, starting after the last dispute of
/// the previous batch. Only the open disputes are decoded.
pub fn next_dispute_batch(limit: u32, due: impl Fn(&Dispute) -> bool) -> Vec<DisputeId> {
    let batch = OPEN_DISPUTES.with(|o| {
        take_in_turn(&o.borrow(), FINALIZE_CURSOR.get(), limit, |id, ()| {
            get_dispute(id).is_some_and(|dispute| due(&dispute))
        })
    });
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
    reindex_deal(None, Some(&deal));
    deal
}

/// Removes a deal from the store.
///
/// Only `services::deals::create` calls this, to undo its own insert when
/// the ledger refuses the creator's first deposit: no money has moved, so a record would
/// only let anyone grow the state for free with calls that are bound to
/// fail. Every other deal keeps its record for the audit trail.
pub fn remove_deal(deal_id: DealId) {
    let removed = DEALS.with(|d| d.borrow_mut().remove(&deal_id));
    reindex_deal(removed.as_ref(), None);
}

#[must_use]
pub fn get_deal(deal_id: DealId) -> Option<Deal> {
    DEALS.with(|d| d.borrow().get(&deal_id))
}

/// Runs `f` with a mutable reference to the deal, returning `Some(R)` if the deal exists.
///
/// The deal is read, handed to `f` and written back within the same
/// borrow, so no other access can interleave. The indexes are updated
/// right after.
pub fn with_deal<R>(deal_id: DealId, f: impl FnOnce(&mut Deal) -> R) -> Option<R> {
    let (result, before, after) = DEALS.with(|d| {
        let mut deals = d.borrow_mut();
        let mut deal = deals.get(&deal_id)?;
        let before = deal.clone();
        let result = f(&mut deal);
        deals.insert(deal_id, deal.clone());
        Some((result, before, deal))
    })?;
    reindex_deal(Some(&before), Some(&after));
    Some(result)
}

/// Runs `f` with a read-only reference to the full deal map.
///
/// Every value the map yields is decoded from stable memory: prefer
/// `keys` / `keys_range` when the deals themselves are not needed, and
/// the indexes (`deal_ids_of`, `deal_ids_owned_by`, ...) over a scan.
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

/// Counts the open deals created by `principal` (see
/// [`DealStatus::is_open`]).
#[must_use]
pub fn count_active_deals_for(principal: Principal) -> u32 {
    OPEN_DEALS_BY_CREATOR.with(|s| {
        u32::try_from(s.borrow().keys_range(keys_of(principal)).count()).unwrap_or(u32::MAX)
    })
}

/// IDs of the deals `principal` created, pays or receives, in
/// ascending order.
#[must_use]
pub fn deal_ids_of(principal: Principal) -> Vec<DealId> {
    DEALS_BY_PARTY.with(|s| {
        s.borrow()
            .keys_range(keys_of(principal))
            .map(|(_, deal_id)| deal_id)
            .collect()
    })
}

/// Up to `limit` IDs, from `from` on in ascending order, of the deals
/// whose ICRC-7 token `owner` owns (see `types::icrc7::token_owner`).
#[must_use]
pub fn deal_ids_owned_by(owner: Principal, from: DealId, limit: usize) -> Vec<DealId> {
    DEALS_BY_OWNER.with(|s| {
        s.borrow()
            .keys_range((owner, from)..=(owner, DealId::MAX))
            .take(limit)
            .map(|(_, deal_id)| deal_id)
            .collect()
    })
}

/// How many deal tokens `owner` owns.
#[must_use]
pub fn count_deals_owned_by(owner: Principal) -> u64 {
    DEALS_BY_OWNER
        .with(|s| u64::try_from(s.borrow().keys_range(keys_of(owner)).count()).unwrap_or(u64::MAX))
}

/// The concluded deals that count for the reliability of `principal`.
#[must_use]
pub fn reliability_counts(principal: Principal) -> ReliabilityCounts {
    RELIABILITY.with(|r| r.borrow().get(&principal).unwrap_or_default())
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
    reindex_dispute(None, &dispute);
    dispute
}

#[must_use]
pub fn get_dispute(dispute_id: DisputeId) -> Option<Dispute> {
    DISPUTES.with(|d| d.borrow().get(&dispute_id))
}

/// Runs `f` with a mutable reference to the dispute, returning `Some(R)`
/// if the dispute exists. Read, mutated and written back within one
/// borrow, then indexed, like [`with_deal`].
pub fn with_dispute<R>(dispute_id: DisputeId, f: impl FnOnce(&mut Dispute) -> R) -> Option<R> {
    let (result, before, after) = DISPUTES.with(|d| {
        let mut disputes = d.borrow_mut();
        let mut dispute = disputes.get(&dispute_id)?;
        let before = dispute.clone();
        let result = f(&mut dispute);
        disputes.insert(dispute_id, dispute.clone());
        Some((result, before, dispute))
    })?;
    reindex_dispute(Some(&before), &after);
    Some(result)
}

/// Runs `f` with a read-only reference to the full dispute map.
pub fn with_disputes<R>(f: impl FnOnce(&DisputeMap) -> R) -> R {
    DISPUTES.with(|d| f(&d.borrow()))
}

/// IDs of the disputes `principal` sits on the panel of, or whose deal
/// it pays or receives, in ascending order.
#[must_use]
pub fn dispute_ids_of(principal: Principal) -> Vec<DisputeId> {
    DISPUTES_BY_PARTY.with(|s| {
        s.borrow()
            .keys_range(keys_of(principal))
            .map(|(_, dispute_id)| dispute_id)
            .collect()
    })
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

// --- Indexes ---
//
// Secondary indexes kept in step with the deals and disputes, so the
// calls that need one principal's deals, the open deals or the due
// ones read a range of keys instead of decoding every deal ever stored.
// `insert_new_deal`, `with_deal`, `remove_deal`, `insert_new_dispute`
// and `with_dispute` update them after each write, and nothing else
// writes a deal or a dispute. `restore_state` rebuilds them all when
// `INDEX_VERSION` is newer than the stored one.

/// Every key of an index keyed by `(principal, id)` that belongs to
/// `principal`.
const fn keys_of(principal: Principal) -> RangeInclusive<(Principal, u64)> {
    (principal, 0)..=(principal, u64::MAX)
}

/// Removes from `index` the keys of `before` that are not in `after`,
/// and inserts the keys of `after` that were not in `before`.
fn update_index<K: Storable + Ord + Clone>(
    index: &RefCell<KeySet<K>>,
    before: &BTreeSet<K>,
    after: &BTreeSet<K>,
) {
    if before == after {
        return;
    }
    let mut index = index.borrow_mut();
    for key in before.difference(after) {
        index.remove(key);
    }
    for key in after.difference(before) {
        index.insert(key.clone(), ());
    }
}

/// The keys `deal`, if any, has in an index: `keys(deal)`, or none.
fn keys_for<T, K: Ord>(value: Option<&T>, keys: impl Fn(&T) -> BTreeSet<K>) -> BTreeSet<K> {
    value.map(keys).unwrap_or_default()
}

fn party_keys(deal: &Deal) -> BTreeSet<(Principal, DealId)> {
    [Some(deal.created_by), deal.payer, deal.recipient]
        .into_iter()
        .flatten()
        .map(|principal| (principal, deal.id))
        .collect()
}

fn owner_keys(deal: &Deal) -> BTreeSet<(Principal, DealId)> {
    BTreeSet::from([(token_owner(deal).owner, deal.id)])
}

fn open_keys(deal: &Deal) -> BTreeSet<(Principal, DealId)> {
    deal.status
        .is_open()
        .then_some((deal.created_by, deal.id))
        .into_iter()
        .collect()
}

fn expiry_keys(deal: &Deal) -> BTreeSet<(u64, DealId)> {
    (deal.status == DealStatus::Funded)
        .then_some((deal.expires_at_ns, deal.id))
        .into_iter()
        .collect()
}

/// Brings every deal index from `before` to `after`: `None` for a deal
/// that does not exist (yet, or any more).
fn reindex_deal(before: Option<&Deal>, after: Option<&Deal>) {
    DEALS_BY_PARTY.with(|i| {
        update_index(
            i,
            &keys_for(before, party_keys),
            &keys_for(after, party_keys),
        );
    });
    DEALS_BY_OWNER.with(|i| {
        update_index(
            i,
            &keys_for(before, owner_keys),
            &keys_for(after, owner_keys),
        );
    });
    OPEN_DEALS_BY_CREATOR.with(|i| {
        update_index(i, &keys_for(before, open_keys), &keys_for(after, open_keys));
    });
    FUNDED_BY_EXPIRY.with(|i| {
        update_index(
            i,
            &keys_for(before, expiry_keys),
            &keys_for(after, expiry_keys),
        );
    });
    count_votes(
        &keys_for(before, |deal| {
            reliability_votes(deal, dispute_withdrawn(deal))
        }),
        &keys_for(after, |deal| {
            reliability_votes(deal, dispute_withdrawn(deal))
        }),
    );
}

fn is_withdrawn(dispute: &Dispute) -> bool {
    matches!(dispute.outcome, Some(DisputeOutcome::Withdrawn { .. }))
}

/// Whether the deal's dispute was withdrawn, read only when it matters
/// to the deal's reliability votes.
fn dispute_withdrawn(deal: &Deal) -> bool {
    deal.reliability_depends_on_withdrawal()
        && deal
            .dispute
            .and_then(get_dispute)
            .is_some_and(|dispute| is_withdrawn(&dispute))
}

/// How `deal` counts for each of its parties: `(principal, in_favour)`.
fn reliability_votes(deal: &Deal, withdrawn: bool) -> BTreeSet<(Principal, bool)> {
    [deal.payer, deal.recipient]
        .into_iter()
        .flatten()
        .filter_map(|principal| {
            deal.reliability_vote(principal, withdrawn)
                .map(|in_favour| (principal, in_favour))
        })
        .collect()
}

/// Takes the votes of `before` out of the reliability counts and adds
/// those of `after`.
fn count_votes(before: &BTreeSet<(Principal, bool)>, after: &BTreeSet<(Principal, bool)>) {
    RELIABILITY.with(|r| {
        let mut counts = r.borrow_mut();
        let changes = before
            .difference(after)
            .map(|vote| (vote, false))
            .chain(after.difference(before).map(|vote| (vote, true)));
        for (&(principal, in_favour), add) in changes {
            let mut c = counts.get(&principal).unwrap_or_default();
            let step = |n: u32| {
                if add {
                    n.saturating_add(1)
                } else {
                    n.saturating_sub(1)
                }
            };
            c.concluded = step(c.concluded);
            if in_favour {
                c.positive = step(c.positive);
            }
            counts.insert(principal, c);
        }
    });
}

fn dispute_party_keys(dispute: &Dispute, deal: Option<&Deal>) -> BTreeSet<(Principal, DisputeId)> {
    let parties = deal.map_or([None, None], |deal| [deal.payer, deal.recipient]);
    dispute
        .panel
        .iter()
        .map(|member| member.principal)
        .chain(parties.into_iter().flatten())
        .map(|principal| (principal, dispute.id))
        .collect()
}

fn open_dispute_keys(dispute: &Dispute) -> BTreeSet<DisputeId> {
    (dispute.phase != DisputePhase::Resolved)
        .then_some(dispute.id)
        .into_iter()
        .collect()
}

/// Brings every dispute index from `before` (`None` for a new dispute)
/// to `after`. The deal is decoded only when the panel changes or the
/// dispute becomes, or stops being, withdrawn.
fn reindex_dispute(before: Option<&Dispute>, after: &Dispute) {
    OPEN_DISPUTES.with(|i| {
        update_index(
            i,
            &keys_for(before, open_dispute_keys),
            &open_dispute_keys(after),
        );
    });
    let panel_changed = before.is_none_or(|b| {
        !b.panel
            .iter()
            .map(|m| m.principal)
            .eq(after.panel.iter().map(|m| m.principal))
    });
    // A new dispute (or a rebuild) leaves the reliability counts alone:
    // the deal's own indexing reads the withdrawal when it concludes.
    let withdrawal_changed = before.is_some_and(|b| is_withdrawn(b) != is_withdrawn(after));
    if !panel_changed && !withdrawal_changed {
        return;
    }
    let deal = get_deal(after.deal_id);
    if panel_changed {
        let keys = |dispute: &Dispute| dispute_party_keys(dispute, deal.as_ref());
        DISPUTES_BY_PARTY.with(|i| update_index(i, &keys_for(before, keys), &keys(after)));
    }
    if let (true, Some(deal)) = (withdrawal_changed, deal.as_ref()) {
        if deal.reliability_depends_on_withdrawal() {
            count_votes(
                &reliability_votes(deal, !is_withdrawn(after)),
                &reliability_votes(deal, is_withdrawn(after)),
            );
        }
    }
}

/// Empties every index and fills it again from the deals and disputes.
fn rebuild_indexes() {
    DEALS_BY_PARTY.with(|i| i.borrow_mut().clear_new());
    DEALS_BY_OWNER.with(|i| i.borrow_mut().clear_new());
    OPEN_DEALS_BY_CREATOR.with(|i| i.borrow_mut().clear_new());
    FUNDED_BY_EXPIRY.with(|i| i.borrow_mut().clear_new());
    RELIABILITY.with(|r| r.borrow_mut().clear_new());
    DISPUTES_BY_PARTY.with(|i| i.borrow_mut().clear_new());
    OPEN_DISPUTES.with(|i| i.borrow_mut().clear_new());
    DEALS.with(|d| {
        for deal in d.borrow().values() {
            reindex_deal(None, Some(&deal));
        }
    });
    DISPUTES.with(|d| {
        for dispute in d.borrow().values() {
            reindex_dispute(None, &dispute);
        }
    });
}

fn set_index_version(version: u32) {
    STORED_INDEX_VERSION.with(|v| v.borrow_mut().set(version));
}

/// Rebuilds the indexes when the code expects a newer version than the
/// one stored: once, on the first upgrade to code that changed them.
fn ensure_indexes() {
    if STORED_INDEX_VERSION.with(|v| *v.borrow().get()) < INDEX_VERSION {
        rebuild_indexes();
        set_index_version(INDEX_VERSION);
    }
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

/// Records on a fresh install that the (empty) indexes are current, so
/// the first upgrade does not rebuild them.
pub fn init_state() {
    set_index_version(INDEX_VERSION);
}

pub fn save_state() {
    let config = CONFIG.with(|c| c.borrow().clone());
    StableCell::new(stable_memory(CONFIG_MEMORY_ID), config);
}

pub fn restore_state() {
    let config = StableCell::init(stable_memory(CONFIG_MEMORY_ID), Config::default())
        .get()
        .clone();
    CONFIG.with(|c| *c.borrow_mut() = config);
    check_stored_entries_decode();
    ensure_indexes();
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

    use super::{deal_count, get_deal, insert_new_deal, lock_deal, with_deal, with_deals};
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
            pending_transfer: None,
            unreturned_create_deposit: None,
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
            pending_transfer: None,
            unreturned_create_deposit: None,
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
                payout_ledger_fee: None,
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
mod index_tests {
    use candid::Principal;

    use super::{
        count_active_deals_for, count_deals_owned_by, deal_ids_of, deal_ids_owned_by,
        dispute_ids_of, ensure_indexes, init_state, insert_new_deal, insert_new_dispute,
        next_dispute_batch, next_expired_batch, rebuild_indexes, reliability_counts, remove_deal,
        set_index_version, with_deal, with_dispute, DEALS_BY_OWNER, DEALS_BY_PARTY,
        DISPUTES_BY_PARTY, FUNDED_BY_EXPIRY, OPEN_DEALS_BY_CREATOR, OPEN_DISPUTES, RELIABILITY,
        STORED_INDEX_VERSION,
    };
    use crate::types::{
        asset::Asset,
        deal::{
            Consent, Deal, DealFees, DealId, DealStatus, ExpiryPolicy, ReliabilityCounts,
            Signature, TokenSnapshot,
        },
        dispute::{Dispute, DisputeOutcome, DisputePhase, PanelMember, Vote},
    };

    fn principal(id: u8) -> Principal {
        Principal::from_slice(&[id])
    }

    fn store_deal(
        creator: u8,
        payer: Option<u8>,
        recipient: Option<u8>,
        status: DealStatus,
    ) -> Deal {
        insert_new_deal(|deal_id| Deal {
            id: deal_id,
            payer: payer.map(principal),
            recipient: recipient.map(principal),
            asset: Asset::Icrc(principal(99)),
            token: TokenSnapshot::default(),
            amount: 1000,
            created_at_ns: 100,
            created_by: principal(creator),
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
            pending_transfer: None,
            unreturned_create_deposit: None,
            awaiting_arbitrators_since_ns: None,
            expiry_policy: ExpiryPolicy::default(),
        })
    }

    fn store_dispute(deal_id: DealId, panel: &[u8]) -> Dispute {
        insert_new_dispute(|id| Dispute {
            id,
            deal_id,
            opened_by: principal(1),
            opened_at_ns: 100,
            phase: DisputePhase::Evidence,
            evidence_deadline_ns: 200,
            voting_deadline_ns: 300,
            panel: panel
                .iter()
                .map(|p| PanelMember {
                    principal: principal(*p),
                    vote: None,
                    paid_at_ns: None,
                    payout_tx: None,
                    payout_ledger_fee: None,
                })
                .collect(),
            evidence: vec![],
            arbitration_fee: 0,
            outcome: None,
            payer_withdraw_proposal: None,
            recipient_withdraw_proposal: None,
            unused_reserve_refund_tx: None,
            replaced_arbitrators: vec![],
        })
    }

    fn counts(positive: u32, concluded: u32) -> ReliabilityCounts {
        ReliabilityCounts {
            positive,
            concluded,
        }
    }

    /// Every index, as text, to compare the live indexes with rebuilt ones.
    fn snapshot() -> Vec<String> {
        vec![
            DEALS_BY_PARTY.with(|i| format!("{:?}", i.borrow().keys().collect::<Vec<_>>())),
            DEALS_BY_OWNER.with(|i| format!("{:?}", i.borrow().keys().collect::<Vec<_>>())),
            OPEN_DEALS_BY_CREATOR.with(|i| format!("{:?}", i.borrow().keys().collect::<Vec<_>>())),
            FUNDED_BY_EXPIRY.with(|i| format!("{:?}", i.borrow().keys().collect::<Vec<_>>())),
            RELIABILITY.with(|r| {
                format!(
                    "{:?}",
                    r.borrow()
                        .iter()
                        .map(|e| (*e.key(), e.value()))
                        .collect::<Vec<_>>()
                )
            }),
            DISPUTES_BY_PARTY.with(|i| format!("{:?}", i.borrow().keys().collect::<Vec<_>>())),
            OPEN_DISPUTES.with(|i| format!("{:?}", i.borrow().keys().collect::<Vec<_>>())),
        ]
    }

    #[test]
    fn the_indexes_follow_a_deal_through_its_life() {
        let deal = store_deal(1, Some(1), None, DealStatus::Created);
        assert_eq!(deal_ids_of(principal(1)), vec![deal.id]);
        assert_eq!(count_active_deals_for(principal(1)), 1);
        assert_eq!(deal_ids_owned_by(principal(1), 0, 10), vec![deal.id]);
        assert!(next_expired_batch(10, 1_000).is_empty());

        with_deal(deal.id, |d| {
            d.recipient = Some(principal(2));
            d.status = DealStatus::Funded;
        });
        assert_eq!(deal_ids_of(principal(2)), vec![deal.id]);
        assert_eq!(next_expired_batch(10, 199), Vec::<DealId>::new());
        assert_eq!(next_expired_batch(10, 200), vec![deal.id]);

        with_deal(deal.id, |d| d.status = DealStatus::Settled);
        assert_eq!(count_active_deals_for(principal(1)), 0);
        assert_eq!(count_deals_owned_by(principal(1)), 0);
        assert_eq!(deal_ids_owned_by(principal(2), 0, 10), vec![deal.id]);
        assert!(next_expired_batch(10, 1_000).is_empty());
        assert_eq!(reliability_counts(principal(1)), counts(1, 1));
        assert_eq!(reliability_counts(principal(2)), counts(1, 1));
        assert_eq!(deal_ids_of(principal(1)), vec![deal.id]);
    }

    #[test]
    fn an_unchanged_write_keeps_the_counts() {
        let deal = store_deal(1, Some(1), Some(2), DealStatus::Refunded);
        with_deal(deal.id, |d| d.updated_at_ns = Some(500));
        assert_eq!(reliability_counts(principal(1)), counts(1, 1));
    }

    #[test]
    fn a_removed_deal_leaves_no_index_entry() {
        let deal = store_deal(1, Some(1), Some(2), DealStatus::Created);
        remove_deal(deal.id);
        assert!(deal_ids_of(principal(1)).is_empty());
        assert!(deal_ids_of(principal(2)).is_empty());
        assert_eq!(count_active_deals_for(principal(1)), 0);
        assert_eq!(count_deals_owned_by(principal(1)), 0);
    }

    #[test]
    fn an_owner_page_starts_at_the_given_deal() {
        let ids: Vec<DealId> = (0..3)
            .map(|_| store_deal(1, Some(1), None, DealStatus::Created).id)
            .collect();
        assert_eq!(deal_ids_owned_by(principal(1), ids[1], 1), vec![ids[1]]);
        assert_eq!(
            deal_ids_owned_by(principal(1), ids[1], 10),
            ids[1..].to_vec()
        );
    }

    #[test]
    fn the_expiry_batches_take_the_due_deals_in_turn() {
        let ids: Vec<DealId> = [100, 200, 300]
            .into_iter()
            .map(|expires| {
                let deal = store_deal(1, Some(1), Some(2), DealStatus::Funded);
                with_deal(deal.id, |d| d.expires_at_ns = expires);
                deal.id
            })
            .collect();
        // The first two keep failing, so they stay in the queue.
        assert_eq!(next_expired_batch(1, 250), vec![ids[0]]);
        assert_eq!(next_expired_batch(1, 250), vec![ids[1]]);
        assert_eq!(next_expired_batch(1, 250), vec![ids[0]]);
        assert_eq!(next_expired_batch(5, 300), vec![ids[1], ids[2], ids[0]]);
    }

    #[test]
    fn a_dispute_is_listed_for_its_panel_and_its_parties() {
        let deal = store_deal(1, Some(1), Some(2), DealStatus::Disputed);
        let dispute = store_dispute(deal.id, &[7, 8]);
        for p in [1, 2, 7, 8] {
            assert_eq!(
                dispute_ids_of(principal(p)),
                vec![dispute.id],
                "principal {p}"
            );
        }
        with_dispute(dispute.id, |d| d.panel[1].principal = principal(9));
        assert!(dispute_ids_of(principal(8)).is_empty());
        assert_eq!(dispute_ids_of(principal(9)), vec![dispute.id]);
        assert_eq!(dispute_ids_of(principal(1)), vec![dispute.id]);
    }

    #[test]
    fn a_resolved_dispute_leaves_the_finalize_sweep() {
        let deal = store_deal(1, Some(1), Some(2), DealStatus::Disputed);
        let dispute = store_dispute(deal.id, &[7]);
        assert_eq!(next_dispute_batch(10, |_| true), vec![dispute.id]);
        with_dispute(dispute.id, |d| d.phase = DisputePhase::Resolved);
        assert!(next_dispute_batch(10, |_| true).is_empty());
    }

    #[test]
    fn a_withdrawal_recorded_after_the_deal_concluded_updates_the_counts() {
        let deal = store_deal(1, Some(1), Some(2), DealStatus::Disputed);
        let dispute = store_dispute(deal.id, &[7]);
        with_deal(deal.id, |d| {
            d.dispute = Some(dispute.id);
            d.status = DealStatus::ArbitratedRefunded;
        });
        assert_eq!(reliability_counts(principal(1)), counts(1, 1));
        assert_eq!(reliability_counts(principal(2)), counts(0, 1));

        with_dispute(dispute.id, |d| {
            d.outcome = Some(DisputeOutcome::Withdrawn {
                agreed: Vote::IncorrectlyConcluded,
            });
        });
        assert_eq!(reliability_counts(principal(1)), counts(1, 1));
        assert_eq!(reliability_counts(principal(2)), counts(1, 1));
    }

    #[test]
    fn rebuilt_indexes_match_the_live_ones() {
        store_deal(1, Some(1), None, DealStatus::Created);
        let funded = store_deal(1, Some(1), Some(2), DealStatus::Funded);
        store_deal(2, Some(3), Some(2), DealStatus::Settled);
        let rejected = store_deal(3, Some(3), Some(4), DealStatus::Created);
        with_deal(rejected.id, |d| {
            d.status = DealStatus::Rejected;
            d.updated_by = Some(principal(4));
        });
        let disputed = store_deal(1, Some(1), Some(4), DealStatus::Disputed);
        let dispute = store_dispute(disputed.id, &[7, 8]);
        with_dispute(dispute.id, |d| {
            d.outcome = Some(DisputeOutcome::Withdrawn {
                agreed: Vote::ConcludedCorrectly,
            });
            d.phase = DisputePhase::Resolved;
        });
        with_deal(disputed.id, |d| {
            d.dispute = Some(dispute.id);
            d.status = DealStatus::ArbitratedSettled;
        });
        store_dispute(funded.id, &[9]);

        let live = snapshot();
        rebuild_indexes();
        assert_eq!(snapshot(), live);
    }

    #[test]
    fn an_older_index_version_is_rebuilt_at_upgrade() {
        let deal = store_deal(1, Some(1), None, DealStatus::Created);
        DEALS_BY_PARTY.with(|i| i.borrow_mut().clear_new());
        set_index_version(0);
        ensure_indexes();
        assert_eq!(deal_ids_of(principal(1)), vec![deal.id]);
        assert_eq!(
            STORED_INDEX_VERSION.with(|v| *v.borrow().get()),
            super::INDEX_VERSION
        );
    }

    #[test]
    fn current_indexes_are_not_rebuilt_at_upgrade() {
        init_state();
        store_deal(1, Some(1), None, DealStatus::Created);
        DEALS_BY_PARTY.with(|i| i.borrow_mut().clear_new());
        ensure_indexes();
        assert!(deal_ids_of(principal(1)).is_empty());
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
            take_in_turn(&map(&[1, 2, 3]), None, 2, |_, _| true),
            vec![1, 2]
        );
    }

    #[test]
    fn starts_after_the_cursor_and_wraps_around() {
        assert_eq!(
            take_in_turn(&map(&[1, 2, 3, 4]), Some(2), 3, |_, _| true),
            vec![3, 4, 1]
        );
    }

    #[test]
    fn never_returns_a_key_twice() {
        assert_eq!(
            take_in_turn(&map(&[1, 2, 3]), Some(2), 10, |_, _| true),
            vec![3, 1, 2]
        );
    }

    #[test]
    fn skips_keys_that_are_not_due() {
        let mut m = map(&[1, 2, 3, 4]);
        m.insert(3, false);
        assert_eq!(take_in_turn(&m, Some(1), 10, |_, due| *due), vec![2, 4, 1]);
    }

    #[test]
    fn reaches_every_due_key_when_a_full_batch_keeps_failing() {
        // Keys 1..=3 stay due forever (their dispatch always fails); key 4
        // is due too. With a batch of 3, the second batch must reach it.
        let m = map(&[1, 2, 3, 4]);
        let first = take_in_turn(&m, None, 3, |_, _| true);
        assert_eq!(first, vec![1, 2, 3]);
        let second = take_in_turn(&m, first.last().copied(), 3, |_, _| true);
        assert!(second.contains(&4));
    }
}

//! Dispute service.
//!
//! Owns the full dispute lifecycle: opening, evidence submission,
//! voting, finalize, out-of-band withdrawal, queries, and the
//! auto-finalize sweep that ticks past the voting deadline.

use core::cmp::{Ordering, Reverse};

use candid::Principal;
use ic_cdk::api::canister_self;

use crate::{
    api::{
        deals::errors::EscrowError,
        disputes::{
            params::ListMyDisputesArgs,
            results::{DisputeView, PublicDisputeView},
        },
    },
    ledger::{self, send_deal_payout, send_deal_transfer, PayoutSize},
    memory::{
        dispute_ids_of, get_arbitrator, get_deal, get_dispute as load_dispute, insert_new_dispute,
        lock_deal, next_dispute_batch, with_arbitrator, with_arbitrators, with_deal, with_dispute,
        CONFIG,
    },
    types::{
        arbitrator::{ArbitratorProfile, ArbitratorStatus},
        deal::{Deal, DealFees, DealId, DealStatus, Signature},
        dispute::{
            Dispute, DisputeConfig, DisputeId, DisputeOutcome, DisputePhase, Evidence, PanelMember,
            Vote,
        },
        ledger_types::{Account, TransferLeg},
    },
    validation,
};

/// Computes the arbitration fee from `amount`:
/// `max(MIN_FEE, amount * FEE_BPS / 10_000)`.
///
/// Saturating arithmetic — overflow on huge amounts is clamped to
/// `u128::MAX` rather than panicking.
///
/// Used at `create_deal` time inside
/// `services::deals::compute_deal_fees` to build the per-deal
/// snapshot. Dispute-resolution paths read the snapshotted value
/// via [`arbitration_fee_from_snapshot`] instead of recomputing
/// from a live `DisputeConfig`.
#[must_use]
pub fn compute_arbitration_fee(amount: u128, cfg: &DisputeConfig) -> u128 {
    let bps_fee = amount.saturating_mul(u128::from(cfg.arbitration_fee_bps)) / 10_000;
    bps_fee.max(cfg.arbitration_min_fee)
}

/// Returns the full arbitration fee (the panel pool) recovered from
/// a deal's snapshotted [`DealFees`].
///
/// Both halves of the dispute reserve are deposited at consent /
/// fund / create-3b time so the subaccount holds the full panel
/// pool by the time the deal reaches `Funded`. This helper is the
/// single source of truth for the dispute service —
/// `open_dispute_async`'s headroom check and `open_locked`'s
/// `Dispute.arbitration_fee` persistence both call this so they
/// can never diverge. Reading from the snapshot (instead of
/// recomputing via `compute_arbitration_fee` against the live
/// `DisputeConfig`) is what makes RFC-002's "deal terms are a
/// contract at create time" promise enforceable: a controller-side
/// `update_config` between create and dispute open cannot rewrite
/// the dispute economics for in-flight deals.
#[must_use]
pub fn arbitration_fee_from_snapshot(fees: &DealFees) -> u128 {
    fees.dispute_reserve_per_party.saturating_mul(2)
}

/// Splits the part of the dispute reserve the panel was not paid.
///
/// The panel pool is the two parties' reserves, never the deal
/// amount. Whatever the panel does not take (most of it on a
/// withdrawal, rounding dust on a verdict) goes back to the parties in equal halves, so nothing is
/// stranded in the deal subaccount. The odd unit goes to the
/// prevailing party, whose payout already absorbs the panel's ledger
/// fees.
///
/// Returns `(prevailing_share, other_share)`.
#[must_use]
pub fn split_unused_reserve(arbitration_fee: u128, paid_to_panel: u128) -> (u128, u128) {
    let unused = arbitration_fee.saturating_sub(paid_to_panel);
    let other_share = unused / 2;
    (unused.saturating_sub(other_share), other_share)
}

/// Returns the ledger fees the panel payouts of `dispute_id` cost, each
/// as recorded when its transfer landed.
///
/// The ledger fee can change between two attempts of a resolution, so
/// the transfers an earlier attempt made are priced at the fee they
/// cost, not at `ledger_fee`. Pricing them at today's fee would leave
/// the prevailing payout larger than the subaccount (the retry never
/// closes) or smaller (a residue stays). The fee recorded for a
/// transfer whose reply was lost is the one of the attempt that landed
/// it, kept with the pending transfer ([`send_deal_payout`]). A payout
/// recorded without its fee, before `payout_ledger_fee` existed, is
/// priced at `ledger_fee`.
fn paid_panel_ledger_fees(dispute_id: DisputeId, ledger_fee: u128) -> Result<u128, EscrowError> {
    let dispute = load_dispute(dispute_id).ok_or(EscrowError::DisputeNotFound)?;
    Ok(dispute
        .panel
        .iter()
        .filter(|m| m.paid_at_ns.is_some())
        .map(|m| m.payout_ledger_fee.unwrap_or(ledger_fee))
        .fold(0, u128::saturating_add))
}

/// Returns the non-prevailing party's share of the unused reserve.
///
/// Runs before the prevailing payout and records its block on the
/// dispute, so a retried resolution skips it instead of paying it
/// twice. A share that does not cover the ledger fee stays in the
/// subaccount as dust.
async fn refund_unused_reserve(
    deal: &Deal,
    dispute_id: DisputeId,
    prevailing: Principal,
    other_share: u128,
    ledger_fee: u128,
) -> Result<(), EscrowError> {
    let already_refunded = load_dispute(dispute_id)
        .ok_or(EscrowError::DisputeNotFound)?
        .unused_reserve_refund_tx
        .is_some();
    let refund = other_share.saturating_sub(ledger_fee);
    if already_refunded || refund == 0 {
        return Ok(());
    }
    let other = if deal.payer == Some(prevailing) {
        deal.recipient.ok_or(EscrowError::NeitherPartySet)?
    } else {
        deal.payer.ok_or(EscrowError::PayerNotSet)?
    };
    let block_index = send_deal_transfer(
        deal.id,
        TransferLeg::UnusedReserveReturn,
        None,
        Account {
            owner: other,
            subaccount: None,
        },
        refund,
    )
    .await?;
    with_dispute(dispute_id, |d| {
        d.unused_reserve_refund_tx = Some(block_index);
    });
    Ok(())
}

/// Returns the eligible arbitrator pool for a dispute on `deal`, with
/// per-arbitrator selection weights:
/// - Active status only.
/// - Excludes `payer` and `recipient` of the disputed deal.
/// - Excludes arbitrators below `min_arbitrator_score` when set.
/// - Weight = `score.unwrap_or(0).max(1)` so unscored arbitrators get a non-zero base weight of 1
///   (otherwise newcomers could never bootstrap their score).
#[must_use]
pub fn eligible_arbitrators(deal: &Deal, cfg: &DisputeConfig) -> Vec<(Principal, u32)> {
    with_arbitrators(|map| {
        map.values()
            .filter(|a| matches!(a.status, ArbitratorStatus::Active))
            .filter(|a| Some(a.principal) != deal.payer && Some(a.principal) != deal.recipient)
            .filter(|a| match cfg.min_arbitrator_score {
                Some(min) => a.score.is_some_and(|s| s >= min),
                None => true,
            })
            .map(|a| {
                let weight = a.score.unwrap_or(0).max(1);
                (a.principal, weight)
            })
            .collect()
    })
}

/// Pure weighted-random-without-replacement selector.
///
/// Takes a precomputed `eligible` list of `(principal, weight)` pairs,
/// the desired `panel_size`, and a slice of random bytes from
/// `ledger::raw_rand`. Returns the selected panel in selection order.
///
/// The function is deterministic given the same `randomness` slice — that
/// makes the selection auditable and easily unit-testable. Each draw
/// consumes 8 bytes (`u64`) from `randomness`; if the slice is too short
/// the function falls back to deterministic chunk-rotation, which is
/// fine for v1 (we always pass 32 `raw_rand` bytes for `panel_size = 3`).
///
/// Returns fewer than `panel_size` principals only when the eligible
/// pool is smaller than `panel_size` — callers (e.g. `open_dispute`)
/// gate this case via `EscrowError::InsufficientArbitrators` *before*
/// calling the selector.
#[must_use]
pub fn select_panel(
    mut eligible: Vec<(Principal, u32)>,
    panel_size: u32,
    randomness: &[u8],
) -> Vec<Principal> {
    let panel_size = panel_size as usize;
    let mut selected = Vec::with_capacity(panel_size);
    let mut cursor = 0_usize;

    while selected.len() < panel_size && !eligible.is_empty() {
        let total_weight: u128 = eligible.iter().map(|(_, w)| u128::from(*w)).sum();
        if total_weight == 0 {
            break;
        }

        let pick = u128::from(next_u64(randomness, cursor)) % total_weight;
        cursor = cursor.wrapping_add(8);

        let mut acc: u128 = 0;
        let mut chosen_idx: usize = eligible.len() - 1;
        for (idx, (_, w)) in eligible.iter().enumerate() {
            acc += u128::from(*w);
            if pick < acc {
                chosen_idx = idx;
                break;
            }
        }

        let (principal, _) = eligible.swap_remove(chosen_idx);
        selected.push(principal);
    }

    selected
}

fn next_u64(bytes: &[u8], cursor: usize) -> u64 {
    if bytes.is_empty() {
        return 0;
    }
    let mut buf = [0_u8; 8];
    for (i, slot) in buf.iter_mut().enumerate() {
        *slot = bytes[(cursor + i) % bytes.len()];
    }
    u64::from_le_bytes(buf)
}

/// Reads `Config::dispute_config`.
#[must_use]
pub fn load_dispute_config() -> DisputeConfig {
    CONFIG.with(|c| c.borrow().dispute_config.clone())
}

/// Opens a new dispute on `deal_id`.
///
/// On success: creates a `Dispute` with phase `Evidence`, transitions
/// the deal `Funded → Disputed`, sets `Deal.dispute = Some(dispute_id)`,
/// and increments `disputes_assigned` for each panel arbitrator.
///
/// Idempotent: calling `open` on a deal that's already `Disputed`
/// returns the existing `DisputeView` — the original deadlines are
/// preserved, not reset.
pub async fn open(
    caller: Principal,
    deal_id: DealId,
    now_ns: u64,
) -> Result<DisputeView, EscrowError> {
    open_inner(caller, deal_id, now_ns, false).await
}

/// System-only entry point for the expiry sweep's auto-dispute
/// path. Identical to [`open`] except it bypasses the `Expired`
/// rejection — the sweep is the canonical post-expiry dispatcher
/// and may legally open a dispute when the tally after the deal's
/// expiry policy produces a `Mixed` outcome on an expired deal (one
/// effective signature `Yes`, the other `No`, once the policy has
/// filled in any `Empty` one). `caller` should be the party whose
/// effective signature is `No` so the dispute audit trail records
/// who triggered arbitration.
pub(crate) async fn open_post_expiry(
    caller: Principal,
    deal_id: DealId,
    now_ns: u64,
) -> Result<DisputeView, EscrowError> {
    open_inner(caller, deal_id, now_ns, true).await
}

async fn open_inner(
    caller: Principal,
    deal_id: DealId,
    now_ns: u64,
    allow_expired: bool,
) -> Result<DisputeView, EscrowError> {
    let deal = get_deal(deal_id).ok_or(EscrowError::NotFound)?;

    let already_done = validation::validate_can_open_dispute(&deal, caller, now_ns, allow_expired)?;
    if already_done {
        // Idempotent: deal is already Disputed; load and return the existing dispute.
        let existing_id = deal.dispute.ok_or(EscrowError::DisputeNotFound)?;
        let dispute = load_dispute(existing_id).ok_or(EscrowError::DisputeNotFound)?;
        return Ok(DisputeView::for_viewer(&dispute, caller));
    }

    let cfg = load_dispute_config();

    // Sync pre-checks first (fail fast before grabbing the lock).
    // The eligible-pool size is read here purely for the early
    // `InsufficientArbitrators` rejection; the actual selection runs
    // inside the lock against a re-read snapshot in case the pool
    // changes between this check and lock acquisition.
    //
    // Panel size: the deal's locked-in `panel_size` (set at create
    // time via `CreateDealArgs.panel_size`) takes precedence over
    // the canister-wide default. This keeps the dispute terms a
    // contract from create time — admin can't retroactively grow
    // or shrink panels for existing deals via `update_config`.
    //
    // Arbitration fee: read from the deal's fees snapshot via the
    // shared helper so the headroom check here and the persisted
    // `Dispute.arbitration_fee` in `open_locked` cannot diverge.
    // A mid-flight `update_config` to `arbitration_fee_bps` /
    // `arbitration_min_fee` does NOT change the economics of this
    // dispute.
    let fee = arbitration_fee_from_snapshot(&deal.fees);
    let eligible_preview = eligible_arbitrators(&deal, &cfg);
    let needed = deal.panel_size.unwrap_or(cfg.panel_size);
    let have = u32::try_from(eligible_preview.len()).unwrap_or(u32::MAX);
    if have < needed {
        return Err(EscrowError::InsufficientArbitrators { need: needed, have });
    }

    // Acquire the per-deal lock BEFORE any async work. Querying
    // `ledger::fee` is async; if it ran before the lock another
    // canister call (e.g. accept_deal, reclaim_deal) could change
    // the deal state in the gap, leaving us to transition a stale
    // snapshot to `Disputed`. Locking first serialises the entire
    // open-dispute flow against other deal mutations.
    let _lock = lock_deal(deal_id)?;
    open_with_lock(deal_id, caller, now_ns, cfg, fee, needed, allow_expired).await
}

async fn open_with_lock(
    deal_id: DealId,
    caller: Principal,
    now_ns: u64,
    cfg: DisputeConfig,
    fee: u128,
    needed: u32,
    allow_expired: bool,
) -> Result<DisputeView, EscrowError> {
    // Re-read deal under the lock so any state change since the
    // initial validation is observed. Re-validate the open-dispute
    // preconditions; abort if the deal is no longer `Funded`, has
    // expired, or has acquired a dispute attachment.
    let deal = get_deal(deal_id).ok_or(EscrowError::NotFound)?;
    let already_done = validation::validate_can_open_dispute(&deal, caller, now_ns, allow_expired)?;
    if already_done {
        let existing_id = deal.dispute.ok_or(EscrowError::DisputeNotFound)?;
        let dispute = load_dispute(existing_id).ok_or(EscrowError::DisputeNotFound)?;
        return Ok(DisputeView::for_viewer(&dispute, caller));
    }

    // Re-evaluate the eligible pool inside the lock so we don't open
    // a dispute against an arbitrator who self-deregistered between
    // the preview check and now.
    let eligible = eligible_arbitrators(&deal, &cfg);
    let have = u32::try_from(eligible.len()).unwrap_or(u32::MAX);
    if have < needed {
        return Err(EscrowError::InsufficientArbitrators { need: needed, have });
    }

    // Fee headroom: the deal must cover the arbitration fee, one
    // ICRC-1 fee per arbitrator transfer (worst case = full panel
    // takes their slice), and one ICRC-1 fee for the prevailing-party
    // transfer. If the amount can't cover all of that with at least
    // 1 unit left for the prevailing party, finalize would later
    // subtract it down to zero. Reject up front. `needed` here is
    // the deal's locked-in panel_size (or canister default fallback)
    // — using `cfg.panel_size` would over-/under-shoot the headroom
    // for deals with a per-deal override.
    let token_ledger = deal.asset.as_icrc()?;
    let ledger_fee = ledger::fee(token_ledger).await?;
    let total_required = fee
        .checked_add(u128::from(needed).saturating_mul(ledger_fee))
        .and_then(|v| v.checked_add(ledger_fee))
        .unwrap_or(u128::MAX);
    if deal.amount <= total_required {
        return Err(EscrowError::AmountTooSmallForArbitration {
            min: total_required.saturating_add(1),
        });
    }

    open_locked(deal, caller, now_ns, cfg, eligible, needed).await
}

async fn open_locked(
    deal: Deal,
    caller: Principal,
    now_ns: u64,
    cfg: DisputeConfig,
    eligible: Vec<(Principal, u32)>,
    panel_size: u32,
) -> Result<DisputeView, EscrowError> {
    let (random_bytes,): (Vec<u8>,) = ledger::raw_rand().await?;
    let panel_principals = select_panel(eligible, panel_size, &random_bytes);

    if panel_principals.len() < panel_size as usize {
        // Should be unreachable — we checked the pool size before raw_rand —
        // but guard the contract explicitly rather than emit a malformed
        // dispute record.
        return Err(EscrowError::InsufficientArbitrators {
            need: panel_size,
            have: u32::try_from(panel_principals.len()).unwrap_or(u32::MAX),
        });
    }

    let panel: Vec<PanelMember> = panel_principals
        .iter()
        .map(|p| PanelMember {
            principal: *p,
            vote: None,
            paid_at_ns: None,
            payout_tx: None,
            payout_ledger_fee: None,
        })
        .collect();

    // Persist the snapshotted dispute fee on the `Dispute` record
    // so downstream finalize / withdraw paths can keep reading
    // `dispute.arbitration_fee` without having to re-derive from
    // the deal's snapshot every time. Same helper as the headroom
    // check above so the values cannot diverge.
    let arbitration_fee = arbitration_fee_from_snapshot(&deal.fees);
    let evidence_deadline_ns = now_ns.saturating_add(cfg.evidence_window_ns);
    let voting_deadline_ns = evidence_deadline_ns.saturating_add(cfg.voting_window_ns);

    let dispute = insert_new_dispute(|dispute_id| Dispute {
        id: dispute_id,
        deal_id: deal.id,
        opened_by: caller,
        opened_at_ns: now_ns,
        phase: DisputePhase::Evidence,
        evidence_deadline_ns,
        voting_deadline_ns,
        panel: panel.clone(),
        evidence: vec![],
        arbitration_fee,
        outcome: None,
        payer_withdraw_proposal: None,
        recipient_withdraw_proposal: None,
        unused_reserve_refund_tx: None,
        replaced_arbitrators: vec![],
    });

    // Wire the dispute back to the deal + transition to Disputed.
    with_deal(deal.id, |d| {
        d.status = DealStatus::Disputed;
        d.dispute = Some(dispute.id);
        d.awaiting_arbitrators_since_ns = None;
        d.updated_at_ns = Some(now_ns);
        d.updated_by = Some(caller);
        // Opening a dispute is conceptually a "No" vote: the
        // opener disagrees that the deal completed correctly.
        // If the opener's signature is still `Empty` (they never
        // explicitly signed), record it as `No` for audit-trail
        // consistency. The auto-Mixed dispatch from the expiry
        // sweep already sets the dissenter's `No` before this
        // (it's the trigger), so this branch is a no-op for that
        // path. Direct manual `open_dispute` callers benefit:
        // their open-dispute action implies a `No` and the deal
        // record now reflects it.
        if d.payer == Some(caller) && matches!(d.payer_signature, Signature::Empty) {
            d.payer_signature = Signature::No;
        }
        if d.recipient == Some(caller) && matches!(d.recipient_signature, Signature::Empty) {
            d.recipient_signature = Signature::No;
        }
    });

    // Bump `disputes_assigned` for each panel member. The assigned counter
    // tracks all panel selections, including seats later replaced and
    // Withdrawn disputes:
    // it's the only score-related counter that fires before resolution.
    for member in &panel {
        with_arbitrator(member.principal, |a| {
            a.disputes_assigned = a.disputes_assigned.saturating_add(1);
        });
    }

    Ok(DisputeView::for_viewer(&dispute, caller))
}

/// Casts an arbitrator's vote on a dispute.
///
/// Caller must be on the dispute's `panel` (else
/// `NotAssignedArbitrator`) and currently `Active` in the arbitrator
/// registry (else `ArbitratorNotActive`).
///
/// **Phase rules** — voting opens at `evidence_deadline_ns` and
/// closes at `voting_deadline_ns`:
///
/// - Phase `Evidence`, deadline not yet reached → `InvalidDisputePhase` (vote arrived before voting
///   opens).
/// - Phase `Evidence`, deadline reached → lazy-advance to `Voting`, then record the vote (this is
///   the canonical entry path).
/// - Phase `Voting`, deadline not yet reached → record the vote.
/// - Phase `Voting`, deadline reached → `InvalidDisputePhase` (vote arrived after voting closes;
///   finalize takes over in step 7).
/// - Phase `Resolved` → `InvalidDisputePhase`.
///
/// **Idempotency / overwrite** — only the *eventual majority* counter
/// is incremented at finalize time, which lets us treat votes as
/// latest-wins: an arbitrator can change their vote any time during
/// the open voting window. Recording the same vote twice is a no-op
/// success.
pub fn cast_vote(
    caller: Principal,
    dispute_id: DisputeId,
    vote: Vote,
    now_ns: u64,
) -> Result<DisputeView, EscrowError> {
    let dispute = load_dispute(dispute_id).ok_or(EscrowError::DisputeNotFound)?;

    // Caller must be on the panel.
    if !dispute.panel.iter().any(|m| m.principal == caller) {
        return Err(EscrowError::NotAssignedArbitrator);
    }

    // Arbitrator must be Active. Suspended / Deregistered arbitrators
    // can't vote — their non-vote then counts as Abstain at finalize.
    let profile = get_arbitrator(caller).ok_or(EscrowError::ArbitratorNotActive)?;
    if !matches!(profile.status, ArbitratorStatus::Active) {
        return Err(EscrowError::ArbitratorNotActive);
    }

    // Phase / deadline gates.
    if matches!(dispute.phase, DisputePhase::Resolved) {
        return Err(EscrowError::InvalidDisputePhase {
            expected: "Voting".to_owned(),
            actual: "Resolved".to_owned(),
        });
    }
    if now_ns < dispute.evidence_deadline_ns {
        // Voting hasn't opened yet.
        return Err(EscrowError::InvalidDisputePhase {
            expected: "Voting".to_owned(),
            actual: "Evidence (voting not yet open)".to_owned(),
        });
    }
    if now_ns >= dispute.voting_deadline_ns {
        // Voting has closed; finalize takes over (step 7).
        return Err(EscrowError::InvalidDisputePhase {
            expected: "Voting (within deadline)".to_owned(),
            actual: "Voting (deadline passed)".to_owned(),
        });
    }
    if dispute.outcome.is_some() {
        // A resolution has already been recorded (e.g. `withdraw_dispute`
        // matched both party proposals during the Evidence phase). The
        // deadline check above protects most cases since voting opens
        // at the evidence deadline, but a Withdrawn outcome can be set
        // mid-Evidence-phase before voting ever opens — guard against
        // it explicitly here for symmetry with `submit_evidence`.
        return Err(EscrowError::InvalidDisputePhase {
            expected: "Voting (no outcome set)".to_owned(),
            actual: "Resolution in progress".to_owned(),
        });
    }

    let updated = with_dispute(dispute_id, move |d| {
        // Lazy-advance phase.
        if !matches!(d.phase, DisputePhase::Voting) {
            d.phase = DisputePhase::Voting;
        }
        if let Some(member) = d.panel.iter_mut().find(|m| m.principal == caller) {
            member.vote = Some(vote);
        }
        d.clone()
    })
    .ok_or(EscrowError::DisputeNotFound)?;

    Ok(DisputeView::for_viewer(&updated, caller))
}

// ---------------------------------------------------------------------------
// Finalization
// ---------------------------------------------------------------------------

/// Pure tally function — applies the quorum + tie rules to a panel
/// snapshot and returns the resulting `DisputeOutcome`.
///
/// - Non-voted panel members are counted as `Abstain` at finalize time (deregistered / suspended /
///   silent arbitrators contribute no non-abstain vote).
/// - Quorum = `floor(panel_size / 2) + 1` non-abstain votes.
/// - If quorum is met: majority by greater of `cc` / `ic`. Ties resolve to `NoQuorum`.
/// - Below quorum or on a tie: `NoQuorum`, which ends the round without a decision: [`finalize`]
///   then starts a new one ([`start_new_round`]).
#[must_use]
pub fn tally_votes(panel: &[PanelMember], panel_size: u32) -> DisputeOutcome {
    let mut cc: u32 = 0;
    let mut ic: u32 = 0;
    let mut explicit_abstain: u32 = 0;
    let mut not_voted: u32 = 0;

    for member in panel {
        match &member.vote {
            Some(Vote::ConcludedCorrectly) => cc = cc.saturating_add(1),
            Some(Vote::IncorrectlyConcluded) => ic = ic.saturating_add(1),
            Some(Vote::Abstain) => explicit_abstain = explicit_abstain.saturating_add(1),
            None => not_voted = not_voted.saturating_add(1),
        }
    }

    let abstain = explicit_abstain.saturating_add(not_voted);
    let non_abstain = cc.saturating_add(ic);
    let quorum_required = (panel_size / 2).saturating_add(1);

    if non_abstain < quorum_required {
        return DisputeOutcome::NoQuorum { cc, ic, abstain };
    }
    match cc.cmp(&ic) {
        Ordering::Greater => DisputeOutcome::Settled { cc, ic, abstain },
        Ordering::Less => DisputeOutcome::Refunded { cc, ic, abstain },
        // Tie: no majority → NoQuorum fallthrough. NOT a tiebreaker —
        // an asymmetric tiebreak rule (e.g. "disputer loses on tie")
        // would chill legitimate disputes.
        Ordering::Equal => DisputeOutcome::NoQuorum { cc, ic, abstain },
    }
}

/// Returns whether a `DisputeOutcome` corresponds to a panel that
/// reached a binding majority (i.e. arbitrators who voted with the
/// majority should have their `disputes_with_majority` counter
/// incremented at finalize time).
#[must_use]
fn outcome_majority_vote(outcome: &DisputeOutcome) -> Option<Vote> {
    match outcome {
        DisputeOutcome::Settled { .. } => Some(Vote::ConcludedCorrectly),
        DisputeOutcome::Refunded { .. } => Some(Vote::IncorrectlyConcluded),
        DisputeOutcome::NoQuorum { .. } | DisputeOutcome::Withdrawn { .. } => None,
    }
}

/// Maps a `DisputeOutcome` to the resulting `DealStatus`.
///
/// Both arbitrated outcomes (`Settled` / `Refunded`) and
/// the out-of-band `Withdrawn` outcome funnel into the
/// `ArbitratedSettled` / `ArbitratedRefunded` deal-status pair —
/// callers can distinguish the resolution mechanism via `Dispute.outcome`.
fn outcome_to_deal_status(outcome: &DisputeOutcome) -> DealStatus {
    match outcome {
        DisputeOutcome::Settled { .. } => DealStatus::ArbitratedSettled,
        DisputeOutcome::Refunded { .. } => DealStatus::ArbitratedRefunded,
        // No majority decides nothing: the deal stays in dispute.
        DisputeOutcome::NoQuorum { .. } => DealStatus::Disputed,
        DisputeOutcome::Withdrawn { agreed } => match agreed {
            Vote::ConcludedCorrectly => DealStatus::ArbitratedSettled,
            Vote::IncorrectlyConcluded | Vote::Abstain => DealStatus::ArbitratedRefunded,
        },
    }
}

/// Finalises a dispute past its `voting_deadline_ns`.
///
/// Anyone (non-anonymous) can call. Idempotent — replays after a
/// successful finalize return the resolved view; partial replays
/// (e.g. some arbitrator transfers succeeded, others traped) skip
/// the already-paid panel members via `paid_at_ns`.
///
/// Sequence:
///
/// 1. Load + auth-free dispute / deal lookups.
/// 2. Phase gate: must be past `voting_deadline_ns` (else `InvalidDisputePhase`). `Resolved`
///    returns the existing view. A withdrawal the parties agreed on whose payouts failed is
///    finished instead, whatever the deadline: its recorded outcome refuses every vote.
/// 3. Tally votes (`tally_votes`). Without a majority the round ends here: [`start_new_round`]
///    replaces the arbitrators who did not vote and opens a new voting window. No funds move and
///    the dispute stays open, however many rounds it takes.
/// 4. Per-arbitrator fan-out: for each non-abstain voter that hasn't been paid yet, transfer
///    `fee_per_arbitrator` from the escrow subaccount; record `paid_at_ns`, `payout_tx` and the
///    `payout_ledger_fee` the transfer cost. That fee is the one read for the attempt that landed
///    the transfer ([`send_deal_payout`]): a retry whose resend the ledger answers with `Duplicate`
///    after a fee change records the fee of the first attempt, not the new one. The prevailing
///    payout deducts these recorded fees ([`paid_panel_ledger_fees`]), so a retry after the ledger
///    fee changed still closes.
/// 5. Reserve and prevailing party transfers: the reserve the panel was not paid is split between
///    the parties ([`split_unused_reserve`]); the other party's half goes out first and is recorded
///    on the dispute, then `prevailing_payout` (full amount plus its half, minus ledger fees) goes
///    to recipient (`Settled`) or payer (`Refunded`). It never asks for more than the subaccount
///    holds less its own ledger fee ([`PayoutSize::AtMostBalance`]), so a recorded fee that is
///    wrong cannot leave the dispute unable to close.
/// 6. Mark deal as `ArbitratedSettled` / `ArbitratedRefunded`.
/// 7. Mark dispute as `Resolved` with the outcome.
/// 8. Update arbitrator score counters, only now that every payout succeeded: bump `disputes_voted`
///    for non-abstain voters; bump `disputes_with_majority` for those whose vote matched the
///    outcome. Arbitrators replaced in an earlier round only have `disputes_assigned` (bumped when
///    they were drawn); they don't touch `voted` / `with_majority`.
///
/// Only a party of the deal or an arbitrator on the panel may call it
/// (`NotAuthorised` otherwise), the same callers `get_dispute` answers:
/// the reply carries the parties, the evidence and, once resolved, the
/// votes. Nobody else needs to: the housekeeping sweep finalizes every
/// dispute past its deadline on its own. The view is built for
/// `caller`: when the round ends without a majority the dispute is
/// still open and its votes stay hidden from them.
pub async fn finalize(
    caller: Principal,
    dispute_id: DisputeId,
    now_ns: u64,
) -> Result<DisputeView, EscrowError> {
    let dispute = load_dispute(dispute_id).ok_or(EscrowError::DisputeNotFound)?;
    let deal = get_deal(dispute.deal_id).ok_or(EscrowError::NotFound)?;
    authorize_dispute_view(&dispute, &deal, caller)?;
    finalize_inner(dispute_id, now_ns)
        .await
        .map(|dispute| DisputeView::for_viewer(&dispute, caller))
}

async fn finalize_inner(dispute_id: DisputeId, now_ns: u64) -> Result<Dispute, EscrowError> {
    let dispute = load_dispute(dispute_id).ok_or(EscrowError::DisputeNotFound)?;
    let deal = get_deal(dispute.deal_id).ok_or(EscrowError::NotFound)?;

    // Idempotent: already resolved → just return it.
    if matches!(dispute.phase, DisputePhase::Resolved) {
        return Ok(dispute);
    }

    // The parties agreed and the payouts failed: finish them. A tally
    // here would open new rounds in which nobody can vote.
    if let Some(DisputeOutcome::Withdrawn { agreed }) = dispute.outcome.clone() {
        let _lock = lock_deal(deal.id)?;
        return withdraw_finalize_locked(deal, dispute, agreed, now_ns).await;
    }

    if now_ns < dispute.voting_deadline_ns {
        return Err(EscrowError::InvalidDisputePhase {
            expected: "Voting (deadline passed)".to_owned(),
            actual: format!("{:?} (voting still open)", dispute.phase),
        });
    }

    // Per-deal lock — finalize is async + multiple-step ledger calls.
    let _lock = lock_deal(deal.id)?;
    finalize_locked(dispute, deal, now_ns).await
}

#[expect(clippy::too_many_lines)]
async fn finalize_locked(
    dispute: Dispute,
    deal: Deal,
    now_ns: u64,
) -> Result<Dispute, EscrowError> {
    let outcome = tally_votes(
        &dispute.panel,
        u32::try_from(dispute.panel.len()).unwrap_or(0),
    );
    if matches!(outcome, DisputeOutcome::NoQuorum { .. }) {
        return start_new_round(&dispute, &deal, now_ns).await;
    }
    let majority = outcome_majority_vote(&outcome);

    // Compute the per-arbitrator slice. (`Withdrawn` has its own
    // reduced-fee path in `withdraw_finalize_locked`; the tally-derived
    // outcomes here never produce `Withdrawn`.)
    let non_abstain_count = dispute.panel.iter().filter(|m| has_binding_vote(m)).count();

    let fee_per_arbitrator = if non_abstain_count > 0 {
        dispute.arbitration_fee / (non_abstain_count as u128)
    } else {
        0
    };

    // The fee this attempt's transfers cost. The prevailing party
    // absorbs the panel's ledger fees, but a panel transfer an earlier
    // attempt made cost the fee of that attempt, recorded on its seat.
    let token_ledger = deal.asset.as_icrc()?;
    let ledger_fee = ledger::fee(token_ledger).await?;

    // 4: per-arbitrator fan-out.
    if fee_per_arbitrator > 0 {
        let dispute_id = dispute.id;

        // We can't borrow `dispute.panel` across an await — clone the slice
        // so we can iterate. Per-member state mutations go through
        // `with_dispute` so storage stays the source of truth on retry.
        let panel_snapshot: Vec<PanelMember> = dispute.panel.clone();
        for member in panel_snapshot {
            // Skip already-paid (replay safety).
            if member.paid_at_ns.is_some() {
                continue;
            }
            // Pay only non-abstain voters.
            if !has_binding_vote(&member) {
                continue;
            }
            let arb_account = Account {
                owner: member.principal,
                subaccount: None,
            };
            let paid = send_deal_payout(
                deal.id,
                TransferLeg::ArbitratorFee,
                arb_account,
                fee_per_arbitrator,
                PayoutSize::Exact,
            )
            .await?;
            with_dispute(dispute_id, |d| {
                if let Some(m) = d.panel.iter_mut().find(|m| m.principal == member.principal) {
                    m.paid_at_ns = Some(now_ns);
                    m.payout_tx = Some(paid.block_index);
                    m.payout_ledger_fee = Some(paid.ledger_fee);
                }
            });
        }
    }

    // 5: prevailing party payout. The panel is paid out of the
    // reserves, so the prevailing party gets the full amount plus
    // its half of whatever reserve the panel did not take, minus the
    // ledger fees of the panel transfers and of its own transfer.
    let total_arbitrator_outflow = (non_abstain_count as u128).saturating_mul(fee_per_arbitrator);
    let total_ledger_fees = paid_panel_ledger_fees(dispute.id, ledger_fee)?;
    let (prevailing_reserve_share, other_reserve_share) =
        split_unused_reserve(dispute.arbitration_fee, total_arbitrator_outflow);
    let prevailing_payout = deal
        .amount
        .saturating_add(prevailing_reserve_share)
        .saturating_sub(total_ledger_fees)
        // Subtract one more ledger fee for the prevailing-party transfer itself.
        .saturating_sub(ledger_fee);

    // If there's nothing left to pay, the dispute is structurally broken —
    // surface it loudly rather than emit a malformed deal record.
    if prevailing_payout == 0 {
        return Err(EscrowError::AmountTooSmallForArbitration {
            min: deal.amount.saturating_add(1),
        });
    }

    let prevailing_principal = match outcome {
        DisputeOutcome::Settled { .. } => deal.recipient.ok_or(EscrowError::ValidationError(
            "Settled outcome but no recipient bound".to_owned(),
        ))?,
        DisputeOutcome::Refunded { .. } => deal.payer.ok_or(EscrowError::PayerNotSet)?,
        DisputeOutcome::NoQuorum { .. } => {
            return Err(EscrowError::InvalidDisputePhase {
                expected: "Voting (a majority)".to_owned(),
                actual: "Voting (no majority)".to_owned(),
            });
        }
        DisputeOutcome::Withdrawn { .. } => {
            return Err(EscrowError::ValidationError(
                "finalize cannot resolve a Withdrawn dispute (use withdraw_dispute)".to_owned(),
            ));
        }
    };
    refund_unused_reserve(
        &deal,
        dispute.id,
        prevailing_principal,
        other_reserve_share,
        ledger_fee,
    )
    .await?;

    let prevailing_account = Account {
        owner: prevailing_principal,
        subaccount: None,
    };
    let prevailing_block_index = send_deal_payout(
        deal.id,
        TransferLeg::DisputePayout,
        prevailing_account,
        prevailing_payout,
        PayoutSize::AtMostBalance,
    )
    .await?
    .block_index;

    // 6 + 7: status flip on deal + dispute. Done in a single
    // with_dispute / with_deal pair to keep storage consistent.
    let canister = canister_self();
    let new_deal_status = outcome_to_deal_status(&outcome);
    with_deal(deal.id, |d| {
        d.status = new_deal_status.clone();
        d.updated_at_ns = Some(now_ns);
        d.updated_by = Some(canister);
        match new_deal_status {
            DealStatus::ArbitratedSettled => {
                d.settled_at_ns = Some(now_ns);
                d.payout_tx = Some(prevailing_block_index);
            }
            DealStatus::ArbitratedRefunded => {
                d.refunded_at_ns = Some(now_ns);
                d.refund_tx = Some(prevailing_block_index);
            }
            _ => {}
        }
    });
    let resolved = with_dispute(dispute.id, |d| {
        d.phase = DisputePhase::Resolved;
        d.outcome = Some(outcome.clone());
        d.clone()
    })
    .ok_or(EscrowError::DisputeNotFound)?;

    // Only once every payout went through: a failed attempt returns
    // earlier, and once `Resolved` a retry stops at the idempotency
    // check, so each dispute counts exactly once in the scores that
    // weigh the panel draw.
    apply_score_updates(&dispute.panel, majority.as_ref());

    Ok(resolved)
}

/// Whether `member` cast a vote that counts toward a majority.
fn has_binding_vote(member: &PanelMember) -> bool {
    matches!(
        member.vote,
        Some(Vote::ConcludedCorrectly | Vote::IncorrectlyConcluded)
    )
}

/// Seats `newcomers` on the panel, in order, in place of the members
/// without a binding vote (silent or abstaining). Members who voted
/// keep their seat and their vote. Returns the arbitrators who left
/// the panel. Seats left over when there are fewer newcomers than
/// silent members keep their arbitrator, who can still vote in the
/// new round.
fn refill_silent_seats(panel: &mut [PanelMember], newcomers: &[Principal]) -> Vec<Principal> {
    let mut replaced = Vec::with_capacity(newcomers.len());
    let silent_seats = panel.iter_mut().filter(|m| !has_binding_vote(m));
    for (seat, newcomer) in silent_seats.zip(newcomers) {
        replaced.push(seat.principal);
        *seat = PanelMember {
            principal: *newcomer,
            vote: None,
            paid_at_ns: None,
            payout_tx: None,
            payout_ledger_fee: None,
        };
    }
    replaced
}

/// Starts a new voting round on a dispute whose round ended without a
/// majority.
///
/// Arbitrators must vote: each one who did not (or abstained) is
/// replaced by an arbitrator drawn at random, as at `open_dispute`,
/// from the eligible pool minus everyone who has sat on this panel.
/// The votes already cast stay. The new round lasts one voting window.
/// When the pool has nobody left to draw, the silent arbitrators keep
/// their seat for the new round; the dispute stays open until a
/// majority decides it, and never falls back to an outcome no one
/// voted for.
async fn start_new_round(
    dispute: &Dispute,
    deal: &Deal,
    now_ns: u64,
) -> Result<Dispute, EscrowError> {
    let cfg = load_dispute_config();
    let silent = dispute
        .panel
        .iter()
        .filter(|m| !has_binding_vote(m))
        .count();
    let has_sat = |p: &Principal| {
        dispute.panel.iter().any(|m| m.principal == *p) || dispute.replaced_arbitrators.contains(p)
    };
    let pool: Vec<(Principal, u32)> = eligible_arbitrators(deal, &cfg)
        .into_iter()
        .filter(|(p, _)| !has_sat(p))
        .collect();

    let newcomers = if silent == 0 || pool.is_empty() {
        Vec::new()
    } else {
        let (random_bytes,): (Vec<u8>,) = ledger::raw_rand().await?;
        select_panel(
            pool,
            u32::try_from(silent).unwrap_or(u32::MAX),
            &random_bytes,
        )
    };

    let voting_deadline_ns = now_ns.saturating_add(cfg.voting_window_ns);
    let updated = with_dispute(dispute.id, |d| {
        let replaced = refill_silent_seats(&mut d.panel, &newcomers);
        d.replaced_arbitrators.extend(replaced);
        d.phase = DisputePhase::Voting;
        d.voting_deadline_ns = voting_deadline_ns;
        d.clone()
    })
    .ok_or(EscrowError::DisputeNotFound)?;

    for newcomer in &newcomers {
        with_arbitrator(*newcomer, |a| {
            a.disputes_assigned = a.disputes_assigned.saturating_add(1);
        });
    }

    Ok(updated)
}

/// Applies score-counter updates after finalize. The rule table:
///
/// | Outcome class                | Voter type            | `voted` | `with_majority` |
/// | ---------------------------- | --------------------- | ------- | --------------- |
/// | Majority outcome (CC or IC)  | non-abstain w/ majority | +1      | +1              |
/// | Majority outcome (CC or IC)  | non-abstain vs majority | +1      | +0              |
/// | Majority outcome (CC or IC)  | abstain / not voted   | +0      | +0              |
/// | `Withdrawn`                  | any                   | +0      | +0              |
///
/// `disputes_assigned` is bumped at `open_dispute` time; this function
/// only updates the post-finalize counters.
fn apply_score_updates(panel: &[PanelMember], majority: Option<&Vote>) {
    let Some(majority_vote) = majority else {
        // Withdrawn: no signal, no updates.
        return;
    };
    for member in panel {
        if !has_binding_vote(member) {
            continue;
        }
        let voted_with_majority = member.vote.as_ref() == Some(majority_vote);
        with_arbitrator(member.principal, |a| {
            a.disputes_voted = a.disputes_voted.saturating_add(1);
            if voted_with_majority {
                a.disputes_with_majority = a.disputes_with_majority.saturating_add(1);
            }
            a.score = ArbitratorProfile::compute_score(a.disputes_voted, a.disputes_with_majority);
        });
    }
}

/// Submits or retracts a party's out-of-band withdrawal proposal.
///
/// Caller must be `payer` or `recipient` of the parent deal. Allowed
/// during the `Evidence` phase only — once voting opens, arbitrators
/// have begun receiving signal and out-of-band withdrawal would waste
/// that work.
///
/// `proposal: Some(ConcludedCorrectly | IncorrectlyConcluded)` records
/// the caller's proposed outcome (latest-wins overwrite). `None`
/// retracts. `Some(Abstain)` is rejected (Abstain is a vote concept,
/// not an out-of-band agreement).
///
/// **Resolution fires** when both party fields are `Some` and equal.
/// On match: dispute moves to `Resolved` with
/// `DisputeOutcome::Withdrawn { agreed }`, deal moves to
/// `ArbitratedSettled` / `ArbitratedRefunded` per the agreed outcome,
/// and arbitrators receive a reduced fee
/// (`DisputeConfig::withdraw_fee_pct` of `arbitration_fee`, default
/// 25%). The reduced-fee fan-out is replay-safe — it reuses the
/// per-`PanelMember.paid_at_ns` mechanism from finalize.
///
/// Disagreement is silent (both proposals stay recorded; no
/// resolution fires). Either party can call again to change or retract.
pub async fn withdraw(
    caller: Principal,
    dispute_id: DisputeId,
    proposal: Option<Vote>,
    now_ns: u64,
) -> Result<DisputeView, EscrowError> {
    if matches!(proposal, Some(Vote::Abstain)) {
        return Err(EscrowError::ValidationError(
            "Abstain is not a valid out-of-band proposal".to_owned(),
        ));
    }

    let dispute = load_dispute(dispute_id).ok_or(EscrowError::DisputeNotFound)?;
    let deal = get_deal(dispute.deal_id).ok_or(EscrowError::NotFound)?;

    // Caller must be payer or recipient (not a panel member).
    let caller_is_payer = deal.payer == Some(caller);
    let caller_is_recipient = deal.recipient == Some(caller);
    if !caller_is_payer && !caller_is_recipient {
        return Err(EscrowError::NotAuthorised);
    }

    // Phase + deadline gate. The stored `phase` is lazily advanced
    // (it only flips to `Voting` on the first `cast_vote`), so a
    // dispute with no votes can sit in `Evidence` indefinitely past
    // both deadlines. We must reject withdrawals based on the *real*
    // time-based phase, not just the stored phase, otherwise withdrawal
    // would race with `finalize` after the voting deadline has passed.
    if matches!(dispute.phase, DisputePhase::Resolved) {
        return Err(EscrowError::InvalidDisputePhase {
            expected: "Evidence (within deadline)".to_owned(),
            actual: "Resolved".to_owned(),
        });
    }
    // A previous attempt already recorded an agreement but its
    // payouts failed. Retry exactly that agreement: the proposals can
    // no longer change who prevails, or a retry could refund one side
    // as the losing party and then pay it again as the winner. It runs
    // before the phase and deadline gates below: the agreement was made
    // in time, and it blocks the votes, so nothing else could close the
    // dispute.
    if let Some(DisputeOutcome::Withdrawn { agreed }) = dispute.outcome.clone() {
        let _lock = lock_deal(deal.id)?;
        return withdraw_finalize_locked(deal, dispute, agreed, now_ns)
            .await
            .map(|resolved| DisputeView::for_viewer(&resolved, caller));
    }

    if !matches!(dispute.phase, DisputePhase::Evidence) {
        return Err(EscrowError::InvalidDisputePhase {
            expected: "Evidence (within deadline)".to_owned(),
            actual: format!("{:?}", dispute.phase),
        });
    }
    if now_ns >= dispute.evidence_deadline_ns {
        return Err(EscrowError::InvalidDisputePhase {
            expected: "Evidence (within deadline)".to_owned(),
            actual: "Evidence (deadline passed)".to_owned(),
        });
    }

    // Update the proposal record. Idempotent (same value twice = no-op).
    let proposal_for_storage = proposal.clone();
    let snapshot = with_dispute(dispute_id, move |d| {
        if caller_is_payer {
            d.payer_withdraw_proposal = proposal_for_storage;
        } else {
            d.recipient_withdraw_proposal = proposal_for_storage;
        }
        d.clone()
    })
    .ok_or(EscrowError::DisputeNotFound)?;

    // Resolution check: do both proposals match?
    let agreed = match (
        snapshot.payer_withdraw_proposal.clone(),
        snapshot.recipient_withdraw_proposal.clone(),
    ) {
        (Some(p), Some(r)) if p == r => Some(p),
        _ => None,
    };

    if let Some(agreed_outcome) = agreed {
        // Mark the resolution intent SYNC, before any await. Sets
        // `outcome = Some(Withdrawn { agreed })` on the dispute so
        // concurrent `submit_evidence` / `cast_vote` calls (both
        // gated on `outcome.is_none()`) reject — without this, those
        // sync calls could interleave between awaits inside
        // `withdraw_finalize_locked` and pollute the resolved dispute
        // with new evidence or votes.
        //
        // Retries of a failed payout take the early return above, so
        // this records the first agreement; `get_or_insert` keeps it
        // that way defensively.
        let outcome_for_storage = DisputeOutcome::Withdrawn {
            agreed: agreed_outcome.clone(),
        };
        let snapshot = with_dispute(dispute_id, move |d| {
            d.outcome.get_or_insert(outcome_for_storage);
            d.clone()
        })
        .ok_or(EscrowError::DisputeNotFound)?;

        let _lock = lock_deal(deal.id)?;
        return withdraw_finalize_locked(deal, snapshot, agreed_outcome, now_ns)
            .await
            .map(|resolved| DisputeView::for_viewer(&resolved, caller));
    }

    Ok(DisputeView::for_viewer(&snapshot, caller))
}

async fn withdraw_finalize_locked(
    deal: Deal,
    dispute: Dispute,
    agreed: Vote,
    now_ns: u64,
) -> Result<Dispute, EscrowError> {
    // Reduced fee: `arbitration_fee * withdraw_fee_pct / 100`.
    // `withdraw_fee_pct` comes from the deal's snapshot (captured
    // at `create_deal` time), NOT the live `DisputeConfig` — a
    // mid-flight `update_config` cannot retroactively change the
    // reduced-fee percentage for an in-flight dispute. The `.min(100)`
    // is defence-in-depth against a hypothetical bad snapshot.
    let pct = u128::from(deal.fees.withdraw_fee_pct.min(100));
    let total_arbitrator_pool = dispute.arbitration_fee.saturating_mul(pct) / 100;

    // All panel members receive an equal share of the reduced pool
    // (regardless of vote — they were all assigned the work; the
    // reduced fee compensates for their time before the parties made
    // peace). Only `disputes_assigned` moves (no `voted` /
    // `with_majority` change): `outcome_majority_vote`
    // returns None for Withdrawn, so `apply_score_updates` is a no-op.
    let panel_count = u128::try_from(dispute.panel.len()).unwrap_or(0);
    let fee_per_arbitrator = total_arbitrator_pool.checked_div(panel_count).unwrap_or(0);
    let token_ledger = deal.asset.as_icrc()?;
    let ledger_fee = ledger::fee(token_ledger).await?;

    if fee_per_arbitrator > 0 {
        let dispute_id = dispute.id;
        let panel_snapshot: Vec<PanelMember> = dispute.panel.clone();
        for member in panel_snapshot {
            if member.paid_at_ns.is_some() {
                continue;
            }
            let arb_account = Account {
                owner: member.principal,
                subaccount: None,
            };
            let paid = send_deal_payout(
                deal.id,
                TransferLeg::ArbitratorFee,
                arb_account,
                fee_per_arbitrator,
                PayoutSize::Exact,
            )
            .await?;
            with_dispute(dispute_id, |d| {
                if let Some(m) = d.panel.iter_mut().find(|m| m.principal == member.principal) {
                    m.paid_at_ns = Some(now_ns);
                    m.payout_tx = Some(paid.block_index);
                    m.payout_ledger_fee = Some(paid.ledger_fee);
                }
            });
        }
    }

    // Prevailing party payout: amount minus reduced-arbitrator outflow
    // minus their ledger fees minus the prevailing transfer's own fee.
    let total_arbitrator_outflow = panel_count.saturating_mul(fee_per_arbitrator);
    let total_arbitrator_ledger_fees = paid_panel_ledger_fees(dispute.id, ledger_fee)?;
    let (prevailing_reserve_share, other_reserve_share) =
        split_unused_reserve(dispute.arbitration_fee, total_arbitrator_outflow);
    let prevailing_payout = deal
        .amount
        .saturating_add(prevailing_reserve_share)
        .saturating_sub(total_arbitrator_ledger_fees)
        .saturating_sub(ledger_fee);

    if prevailing_payout == 0 {
        return Err(EscrowError::AmountTooSmallForArbitration {
            min: deal.amount.saturating_add(1),
        });
    }

    let outcome = DisputeOutcome::Withdrawn {
        agreed: agreed.clone(),
    };
    let new_deal_status = outcome_to_deal_status(&outcome);

    let prevailing_principal = match new_deal_status {
        DealStatus::ArbitratedSettled => deal.recipient.ok_or(EscrowError::ValidationError(
            "Withdrawn::Settled but no recipient bound".to_owned(),
        ))?,
        DealStatus::ArbitratedRefunded => deal.payer.ok_or(EscrowError::PayerNotSet)?,
        _ => {
            return Err(EscrowError::ValidationError(
                "withdraw outcome maps to unexpected deal status".to_owned(),
            ));
        }
    };
    refund_unused_reserve(
        &deal,
        dispute.id,
        prevailing_principal,
        other_reserve_share,
        ledger_fee,
    )
    .await?;

    let prevailing_account = Account {
        owner: prevailing_principal,
        subaccount: None,
    };
    let prevailing_block_index = send_deal_payout(
        deal.id,
        TransferLeg::DisputePayout,
        prevailing_account,
        prevailing_payout,
        PayoutSize::AtMostBalance,
    )
    .await?
    .block_index;

    let canister = canister_self();
    let new_status = new_deal_status.clone();
    with_deal(deal.id, |d| {
        d.status = new_status.clone();
        d.updated_at_ns = Some(now_ns);
        d.updated_by = Some(canister);
        match new_status {
            DealStatus::ArbitratedSettled => {
                d.settled_at_ns = Some(now_ns);
                d.payout_tx = Some(prevailing_block_index);
            }
            DealStatus::ArbitratedRefunded => {
                d.refunded_at_ns = Some(now_ns);
                d.refund_tx = Some(prevailing_block_index);
            }
            _ => {}
        }
    });
    let resolved = with_dispute(dispute.id, |d| {
        d.phase = DisputePhase::Resolved;
        d.outcome = Some(DisputeOutcome::Withdrawn { agreed });
        d.clone()
    })
    .ok_or(EscrowError::DisputeNotFound)?;

    Ok(resolved)
}

/// Returns up to `limit` IDs of open disputes whose `voting_deadline_ns`
/// has passed, or whose parties already agreed on a withdrawal that is
/// still to be paid, taking them in turn (see [`next_dispute_batch`]).
/// Used by the auto-finalize sweep. Changes no dispute; it only moves
/// the sweep's cursor.
#[must_use]
pub fn due_for_finalization(limit: u32, now_ns: u64) -> Vec<DisputeId> {
    next_dispute_batch(limit, |d| {
        !matches!(d.phase, DisputePhase::Resolved)
            && (d.outcome.is_some() || d.voting_deadline_ns <= now_ns)
    })
}

/// Auto-finalizes up to `limit` disputes whose voting deadline has
/// passed. Returns the IDs it resolved or moved to a new voting round.
///
/// The sweep scans `due_for_finalization` for eligible disputes and
/// then calls `finalize_inner(dispute_id, now_ns)` per ID, which
/// acquires the per-deal lock internally — the sweep itself does
/// not take a lock; serialisation against concurrent
/// `finalize_dispute` / `withdraw_dispute` calls is delegated to
/// the lock acquired inside `finalize_inner`. Errors per-dispute are
/// swallowed so a single failed dispute (e.g. ledger temporarily
/// unreachable) doesn't block the sweep — failed disputes are
/// retried on a later cycle. Each cycle starts after the last dispute
/// of the previous one, so disputes that keep failing cannot hold back
/// the others.
pub async fn auto_finalize_due(limit: u32, now_ns: u64) -> Vec<DisputeId> {
    let due = due_for_finalization(limit, now_ns);
    let mut processed = Vec::new();

    for dispute_id in due {
        // `finalize_inner` itself acquires the per-deal lock; we call it and
        // swallow the per-dispute error so a single failed dispute (e.g.
        // ledger is temporarily unreachable) doesn't block the sweep —
        // it gets retried on the next cycle.
        if finalize_inner(dispute_id, now_ns).await.is_ok() {
            processed.push(dispute_id);
        }
    }

    processed
}

/// Submits a piece of evidence on a dispute.
///
/// Allowed during the `Evidence` phase only. Caller must be a party of
/// the parent deal or an arbitrator on the panel. Length / shape
/// invariants enforced by `validation::validate_evidence`.
///
/// Idempotent contract: each successful call appends a new `Evidence`
/// entry with the current `now_ns` timestamp. Replays are *not*
/// suppressed (each submission is a distinct event) — callers should
/// throttle on the FE if they want client-side deduplication.
pub fn submit_evidence(
    caller: Principal,
    dispute_id: DisputeId,
    note: Option<String>,
    artefact_url: Option<String>,
    artefact_sha256: Option<Vec<u8>>,
    now_ns: u64,
) -> Result<DisputeView, EscrowError> {
    validation::validate_evidence(
        note.as_deref(),
        artefact_url.as_deref(),
        artefact_sha256.as_deref(),
    )?;

    let dispute = load_dispute(dispute_id).ok_or(EscrowError::DisputeNotFound)?;
    let deal = get_deal(dispute.deal_id).ok_or(EscrowError::NotFound)?;

    // Same auth as `get_dispute`: party of parent deal OR arbitrator on panel.
    authorize_dispute_view(&dispute, &deal, caller)?;

    if !matches!(dispute.phase, DisputePhase::Evidence) {
        return Err(EscrowError::InvalidDisputePhase {
            expected: "Evidence".to_owned(),
            actual: format!("{:?}", dispute.phase),
        });
    }
    if dispute.evidence_deadline_ns <= now_ns {
        // Past the evidence deadline — phase still says `Evidence` (lazy
        // advance happens at vote / finalize time), but new submissions
        // are no longer accepted.
        return Err(EscrowError::InvalidDisputePhase {
            expected: "Evidence (within deadline)".to_owned(),
            actual: "Evidence (deadline passed)".to_owned(),
        });
    }
    if dispute.outcome.is_some() {
        // A resolution has already been recorded (e.g. `withdraw_dispute`
        // matched both party proposals and set the outcome before
        // running its async payouts). Reject new evidence even though
        // the stored `phase` is still `Evidence` — the canister has
        // committed to a final outcome and new submissions would
        // pollute the resolved record.
        return Err(EscrowError::InvalidDisputePhase {
            expected: "Evidence (no outcome set)".to_owned(),
            actual: "Resolution in progress".to_owned(),
        });
    }
    validation::validate_evidence_count(&dispute, caller)?;

    let entry = Evidence {
        submitter: caller,
        submitted_at_ns: now_ns,
        note,
        artefact_url,
        artefact_sha256,
    };

    let updated = with_dispute(dispute_id, |d| {
        d.evidence.push(entry.clone());
        d.clone()
    })
    .ok_or(EscrowError::DisputeNotFound)?;

    Ok(DisputeView::for_viewer(&updated, caller))
}

// ---------------------------------------------------------------------------
// Queries
// ---------------------------------------------------------------------------

/// Returns the full dispute view. Caller must be a party of the parent
/// deal or an arbitrator on the panel.
pub fn get(caller: Principal, dispute_id: DisputeId) -> Result<DisputeView, EscrowError> {
    let dispute = load_dispute(dispute_id).ok_or(EscrowError::DisputeNotFound)?;
    let deal = get_deal(dispute.deal_id).ok_or(EscrowError::NotFound)?;
    authorize_dispute_view(&dispute, &deal, caller)?;
    Ok(DisputeView::for_viewer(&dispute, caller))
}

/// Returns the reduced public dispute view. Any non-anonymous caller
/// may query — there is no participant authorization on this endpoint
/// (it deliberately omits party / panel principals + evidence URLs).
pub fn get_public(dispute_id: DisputeId) -> Result<PublicDisputeView, EscrowError> {
    let dispute = load_dispute(dispute_id).ok_or(EscrowError::DisputeNotFound)?;
    Ok(PublicDisputeView::from(&dispute))
}

/// Lists disputes the caller is involved with (party of the parent deal
/// or arbitrator on the panel), reverse-chronological by `opened_at_ns`.
#[must_use]
pub fn list_for_caller(caller: Principal, args: &ListMyDisputesArgs) -> Vec<DisputeView> {
    // On wasm32 (32-bit usize), `offset > u32::MAX` overflows the
    // try_from. Saturate to `usize::MAX` so an oversized offset
    // yields an empty page; previous `unwrap_or(0)` silently reset
    // to page 0 — wrong-shaped result.
    let offset = args
        .offset
        .map_or(0_usize, |o| usize::try_from(o).unwrap_or(usize::MAX));
    let limit = args
        .limit
        .map_or(50_usize, |l| usize::try_from(l.min(100)).unwrap_or(100));

    let mut matched: Vec<DisputeView> = dispute_ids_of(caller)
        .into_iter()
        .filter_map(load_dispute)
        .filter(|d| match &args.phase {
            Some(p) => &d.phase == p,
            None => true,
        })
        .map(|d| DisputeView::for_viewer(&d, caller))
        .collect();
    matched.sort_by_key(|d| Reverse(d.opened_at_ns));
    matched.into_iter().skip(offset).take(limit).collect()
}

fn authorize_dispute_view(
    dispute: &Dispute,
    deal: &Deal,
    caller: Principal,
) -> Result<(), EscrowError> {
    let on_panel = dispute.panel.iter().any(|m| m.principal == caller);
    let party = deal.payer == Some(caller) || deal.recipient == Some(caller);
    if on_panel || party {
        Ok(())
    } else {
        Err(EscrowError::NotAuthorised)
    }
}

#[cfg(test)]
mod tests {
    use candid::Principal;

    use super::{
        arbitration_fee_from_snapshot, compute_arbitration_fee, eligible_arbitrators, get,
        get_public, list_for_caller, load_dispute_config, select_panel, split_unused_reserve,
    };
    use crate::{
        api::{deals::errors::EscrowError, disputes::params::ListMyDisputesArgs},
        memory::{
            get_arbitrator, insert_new_deal, insert_new_dispute, upsert_arbitrator,
            with_arbitrator, with_dispute,
        },
        subaccounts::derive_deal_subaccount,
        types::{
            arbitrator::{ArbitratorProfile, ArbitratorStatus},
            asset::Asset,
            deal::{Consent, Deal, DealFees, DealStatus, ExpiryPolicy, Signature, TokenSnapshot},
            dispute::{Dispute, DisputeConfig, DisputePhase, PanelMember},
        },
    };

    fn principal(id: u8) -> Principal {
        Principal::from_slice(&[id])
    }

    fn make_arbitrator(id: u8, score: Option<u32>, status: ArbitratorStatus) -> Principal {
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

    fn make_deal(payer: Principal, recipient: Principal, status: DealStatus) -> Deal {
        insert_new_deal(|deal_id| Deal {
            id: deal_id,
            payer: Some(payer),
            recipient: Some(recipient),
            asset: Asset::Icrc(principal(99)),
            token: TokenSnapshot::default(),
            amount: 1_000_000,
            created_at_ns: 100,
            created_by: payer,
            updated_at_ns: None,
            updated_by: None,
            expires_at_ns: 10_000,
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
    }

    // --- compute_arbitration_fee ---

    #[test]
    fn fee_uses_bps_when_above_min() {
        let cfg = DisputeConfig {
            arbitration_fee_bps: 500,
            arbitration_min_fee: 0,
            ..DisputeConfig::default()
        };
        assert_eq!(compute_arbitration_fee(1_000_000, &cfg), 50_000);
    }

    #[test]
    fn arbitration_fee_from_snapshot_doubles_per_party_reserve() {
        // The shared helper used by `open_dispute_async` and
        // `open_locked` simply doubles the snapshotted per-party
        // reserve. `2 * dispute_reserve_per_party` is the full panel
        // pool by RFC-002 construction.
        let fees = DealFees {
            escrow_fee: 20_000,
            dispute_reserve_per_party: 30_000,
            withdraw_fee_pct: 25,
            ledger_fee_at_create: 10_000,
            creation_fee: 20_000,
        };
        assert_eq!(arbitration_fee_from_snapshot(&fees), 60_000);
    }

    #[test]
    fn split_unused_reserve_returns_everything_when_panel_is_unpaid() {
        assert_eq!(
            split_unused_reserve(50_000_000, 0),
            (25_000_000, 25_000_000)
        );
    }

    #[test]
    fn split_unused_reserve_leaves_nothing_when_panel_takes_the_pool() {
        assert_eq!(split_unused_reserve(60_000, 60_000), (0, 0));
    }

    #[test]
    fn split_unused_reserve_gives_the_odd_unit_to_the_prevailing_party() {
        // Three voters on a pool of 50_000_000 are paid 16_666_666 each.
        assert_eq!(split_unused_reserve(50_000_000, 49_999_998), (1, 1));
        assert_eq!(split_unused_reserve(50_000_001, 49_999_998), (2, 1));
    }

    #[test]
    fn split_unused_reserve_never_exceeds_the_reserve() {
        assert_eq!(split_unused_reserve(10, 20), (0, 0));
        let (prevailing, other) = split_unused_reserve(12_345, 2_000);
        assert_eq!(prevailing + other, 10_345);
    }

    #[test]
    fn arbitration_fee_helper_pins_value_against_live_config_drift() {
        // A deal whose fees were snapshotted at create time survives
        // a subsequent `update_config` that would otherwise change
        // the dispute economics. This is the property that keeps
        // RFC-002's "deal terms are a contract at create time"
        // promise enforceable: as long as the dispute service reads
        // the helper (which both `open_dispute_async` and
        // `open_locked` do), they cannot drift back to the live
        // config and silently rewrite the panel pool for in-flight
        // deals.
        let snapshot = DealFees {
            escrow_fee: 20_000,
            // Captured at create time when DC was 60_000 → DC/2 = 30_000.
            dispute_reserve_per_party: 30_000,
            withdraw_fee_pct: 25,
            ledger_fee_at_create: 10_000,
            creation_fee: 20_000,
        };
        // Admin bumps the fee policy AFTER the deal was created.
        let live_cfg_after_update = DisputeConfig {
            arbitration_fee_bps: 10_000,
            arbitration_min_fee: 0,
            ..DisputeConfig::default()
        };

        let from_snapshot = arbitration_fee_from_snapshot(&snapshot);
        let from_live_cfg = compute_arbitration_fee(1_000_000, &live_cfg_after_update);

        // The snapshot pins 60_000. A live recompute against the
        // post-update config would have charged 1_000_000 (100% bps).
        // Since the dispute service reads via the helper, the live
        // recompute is never observed.
        assert_eq!(from_snapshot, 60_000);
        assert_eq!(from_live_cfg, 1_000_000);
        assert_ne!(from_snapshot, from_live_cfg);
    }

    #[test]
    fn fee_uses_min_when_bps_falls_below() {
        let cfg = DisputeConfig {
            arbitration_fee_bps: 100,
            arbitration_min_fee: 10_000,
            ..DisputeConfig::default()
        };
        // 1_000 * 100 / 10_000 = 10. min_fee floor wins.
        assert_eq!(compute_arbitration_fee(1_000, &cfg), 10_000);
    }

    #[test]
    fn fee_saturates_on_huge_amounts() {
        let cfg = DisputeConfig {
            arbitration_fee_bps: 10_000,
            arbitration_min_fee: 0,
            ..DisputeConfig::default()
        };
        let fee = compute_arbitration_fee(u128::MAX, &cfg);
        // FEE_BPS=10000 => effectively 100% of amount, so huge inputs cap at u128::MAX/10000*10000
        // The point is that we don't panic on overflow.
        assert!(fee > 0);
    }

    // --- select_panel (pure) ---

    #[test]
    fn select_returns_empty_when_eligible_empty() {
        let panel = select_panel(vec![], 3, &[1, 2, 3, 4]);
        assert!(panel.is_empty());
    }

    #[test]
    fn select_returns_all_when_pool_smaller_than_panel() {
        let eligible = vec![(principal(1), 1), (principal(2), 1)];
        let panel = select_panel(eligible, 3, &[0_u8; 32]);
        assert_eq!(panel.len(), 2, "selector returns what's available");
    }

    #[test]
    fn select_returns_panel_size_when_pool_large_enough() {
        let eligible: Vec<_> = (1_u8..=10_u8).map(|i| (principal(i), 1)).collect();
        let panel = select_panel(
            eligible,
            3,
            &[7, 13, 21, 42, 99, 100, 250, 1, 2, 3, 4, 5, 6, 7, 8, 9],
        );
        assert_eq!(panel.len(), 3);
    }

    #[test]
    fn select_no_duplicates() {
        let eligible: Vec<_> = (1_u8..=10_u8).map(|i| (principal(i), 5)).collect();
        let panel = select_panel(eligible, 5, &[1; 64]);
        let mut sorted = panel.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), panel.len(), "no duplicates: {panel:?}");
    }

    #[test]
    fn select_is_deterministic_for_same_randomness() {
        let pool: Vec<_> = (1_u8..=10_u8).map(|i| (principal(i), 1)).collect();
        let bytes = [42_u8; 32];
        let a = select_panel(pool.clone(), 3, &bytes);
        let b = select_panel(pool, 3, &bytes);
        assert_eq!(a, b);
    }

    #[test]
    fn select_weighted_favours_higher_weights() {
        // Run many iterations with different seeds; the high-weight arbitrator
        // should be selected more often than the low-weight one.
        let high = principal(1);
        let low = principal(2);
        let mut high_count = 0;
        let mut low_count = 0;
        for seed in 0_u8..=200_u8 {
            let bytes = [seed; 16];
            let panel = select_panel(vec![(high, 100), (low, 1)], 1, &bytes);
            if panel == [high] {
                high_count += 1;
            } else if panel == [low] {
                low_count += 1;
            }
        }
        assert!(
            high_count > low_count * 5,
            "high={high_count}, low={low_count}"
        );
    }

    // --- eligible_arbitrators ---

    #[test]
    fn eligible_excludes_payer_and_recipient() {
        let payer = principal(80);
        let recipient = principal(81);
        // Register the parties as arbitrators (something a malicious actor would try).
        make_arbitrator(80, None, ArbitratorStatus::Active);
        make_arbitrator(81, None, ArbitratorStatus::Active);
        // Plus a few unrelated arbitrators.
        for i in 82_u8..=85_u8 {
            make_arbitrator(i, None, ArbitratorStatus::Active);
        }
        let deal = make_deal(payer, recipient, DealStatus::Funded);
        let cfg = DisputeConfig::default();
        let eligible = eligible_arbitrators(&deal, &cfg);
        assert!(!eligible.iter().any(|(p, _)| *p == payer));
        assert!(!eligible.iter().any(|(p, _)| *p == recipient));
        assert!(eligible.len() >= 4);
    }

    #[test]
    fn eligible_excludes_inactive_arbitrators() {
        let payer = principal(90);
        let recipient = principal(91);
        let active = make_arbitrator(92, None, ArbitratorStatus::Active);
        let suspended = make_arbitrator(93, None, ArbitratorStatus::Suspended);
        let deregistered = make_arbitrator(94, None, ArbitratorStatus::Deregistered);
        let deal = make_deal(payer, recipient, DealStatus::Funded);
        let cfg = DisputeConfig::default();
        let eligible = eligible_arbitrators(&deal, &cfg);
        assert!(eligible.iter().any(|(p, _)| *p == active));
        assert!(!eligible.iter().any(|(p, _)| *p == suspended));
        assert!(!eligible.iter().any(|(p, _)| *p == deregistered));
    }

    #[test]
    fn eligible_filters_by_min_score() {
        let payer = principal(100);
        let recipient = principal(101);
        let high = make_arbitrator(102, Some(80), ArbitratorStatus::Active);
        let low = make_arbitrator(103, Some(20), ArbitratorStatus::Active);
        let unscored = make_arbitrator(104, None, ArbitratorStatus::Active);
        let deal = make_deal(payer, recipient, DealStatus::Funded);
        let cfg = DisputeConfig {
            min_arbitrator_score: Some(50),
            ..DisputeConfig::default()
        };
        let eligible = eligible_arbitrators(&deal, &cfg);
        assert!(eligible.iter().any(|(p, _)| *p == high));
        assert!(!eligible.iter().any(|(p, _)| *p == low));
        assert!(
            !eligible.iter().any(|(p, _)| *p == unscored),
            "unscored excluded when min_score is Some",
        );
    }

    #[test]
    fn eligible_includes_unscored_when_no_min_score() {
        let payer = principal(110);
        let recipient = principal(111);
        let unscored = make_arbitrator(112, None, ArbitratorStatus::Active);
        let deal = make_deal(payer, recipient, DealStatus::Funded);
        let cfg = DisputeConfig {
            min_arbitrator_score: None,
            ..DisputeConfig::default()
        };
        let eligible = eligible_arbitrators(&deal, &cfg);
        let entry = eligible.iter().find(|(p, _)| *p == unscored);
        assert!(entry.is_some());
        assert_eq!(entry.unwrap().1, 1, "unscored gets base weight = 1");
    }

    // --- queries (sync) ---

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
        // Caller is irrelevant for public — no auth check.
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
        let mine = list_for_caller(payer, &ListMyDisputesArgs::default());
        assert!(mine.iter().any(|d| d.deal_id == deal.id));
        let theirs = list_for_caller(other, &ListMyDisputesArgs::default());
        assert!(!theirs.iter().any(|d| d.deal_id == deal.id));
    }

    // --- load_dispute_config ---

    #[test]
    fn load_dispute_config_reads_canister_default() {
        let cfg = load_dispute_config();
        assert_eq!(cfg.panel_size, DisputeConfig::default().panel_size);
    }

    // --- submit_evidence ---

    use super::{cast_vote, submit_evidence};
    use crate::{
        memory::with_deal,
        types::{
            deal::Deal as DealRef,
            dispute::{Dispute as DisputeRef, Evidence},
        },
    };

    fn make_disputed_deal_with_dispute(
        payer: Principal,
        recipient: Principal,
        arbitrators: Vec<Principal>,
        phase: DisputePhase,
        evidence_deadline_ns: u64,
    ) -> (DealRef, DisputeRef) {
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

    #[test]
    fn submit_evidence_appends_for_party() {
        let payer = principal(190);
        let recipient = principal(191);
        let (_, dispute) = make_disputed_deal_with_dispute(
            payer,
            recipient,
            vec![],
            DisputePhase::Evidence,
            10_000,
        );
        let view =
            submit_evidence(payer, dispute.id, Some("hi".to_owned()), None, None, 200).unwrap();
        assert_eq!(view.evidence.len(), 1);
        assert_eq!(view.evidence[0].submitter, payer);
        assert_eq!(view.evidence[0].submitted_at_ns, 200);
    }

    #[test]
    fn submit_evidence_appends_for_panel_member() {
        let payer = principal(195);
        let recipient = principal(196);
        let arbitrator = principal(197);
        let (_, dispute) = make_disputed_deal_with_dispute(
            payer,
            recipient,
            vec![arbitrator],
            DisputePhase::Evidence,
            10_000,
        );
        let view = submit_evidence(
            arbitrator,
            dispute.id,
            Some("from arb".to_owned()),
            None,
            None,
            200,
        )
        .unwrap();
        assert_eq!(view.evidence.len(), 1);
    }

    #[test]
    fn submit_evidence_replays_append() {
        let payer = principal(200);
        let recipient = principal(201);
        let (_, dispute) = make_disputed_deal_with_dispute(
            payer,
            recipient,
            vec![],
            DisputePhase::Evidence,
            10_000,
        );
        for i in 0_u64..3 {
            submit_evidence(
                payer,
                dispute.id,
                Some(format!("entry {i}")),
                None,
                None,
                200 + i,
            )
            .unwrap();
        }
        let view = get(payer, dispute.id).unwrap();
        assert_eq!(view.evidence.len(), 3);
        assert_eq!(view.evidence[0].submitted_at_ns, 200);
        assert_eq!(view.evidence[2].submitted_at_ns, 202);
    }

    #[test]
    fn submit_evidence_rejects_unrelated_caller() {
        let payer = principal(210);
        let recipient = principal(211);
        let stranger = principal(212);
        let (_, dispute) = make_disputed_deal_with_dispute(
            payer,
            recipient,
            vec![],
            DisputePhase::Evidence,
            10_000,
        );
        let err = submit_evidence(stranger, dispute.id, Some("no".to_owned()), None, None, 200)
            .unwrap_err();
        assert_eq!(err, EscrowError::NotAuthorised);
    }

    #[test]
    fn submit_evidence_rejects_after_phase_advance() {
        let payer = principal(220);
        let recipient = principal(221);
        let (_, dispute) =
            make_disputed_deal_with_dispute(payer, recipient, vec![], DisputePhase::Voting, 10_000);
        let err = submit_evidence(payer, dispute.id, Some("late".to_owned()), None, None, 200)
            .unwrap_err();
        match err {
            EscrowError::InvalidDisputePhase { expected, actual } => {
                assert_eq!(expected, "Evidence");
                assert!(actual.contains("Voting"), "actual: {actual}");
            }
            other => panic!("wrong error: {other:?}"),
        }
    }

    #[test]
    fn submit_evidence_rejects_after_deadline() {
        let payer = principal(230);
        let recipient = principal(231);
        let (_, dispute) = make_disputed_deal_with_dispute(
            payer,
            recipient,
            vec![],
            DisputePhase::Evidence,
            500, // deadline at 500
        );
        // now_ns = 600 → past the deadline.
        let err = submit_evidence(payer, dispute.id, Some("late".to_owned()), None, None, 600)
            .unwrap_err();
        match err {
            EscrowError::InvalidDisputePhase { expected, actual } => {
                assert!(expected.contains("Evidence"));
                assert!(actual.contains("deadline passed"), "actual: {actual}");
            }
            other => panic!("wrong error: {other:?}"),
        }
    }

    #[test]
    fn submit_evidence_rejects_empty_payload() {
        let payer = principal(240);
        let recipient = principal(241);
        let (_, dispute) = make_disputed_deal_with_dispute(
            payer,
            recipient,
            vec![],
            DisputePhase::Evidence,
            10_000,
        );
        let err = submit_evidence(payer, dispute.id, None, None, None, 200).unwrap_err();
        assert!(matches!(err, EscrowError::ValidationError(_)));
    }

    #[test]
    fn submit_evidence_rejects_oversized_note() {
        let payer = principal(250);
        let recipient = principal(251);
        let (_, dispute) = make_disputed_deal_with_dispute(
            payer,
            recipient,
            vec![],
            DisputePhase::Evidence,
            10_000,
        );
        let huge = "x".repeat(5000);
        let err = submit_evidence(payer, dispute.id, Some(huge), None, None, 200).unwrap_err();
        assert!(matches!(err, EscrowError::EvidenceTooLarge { .. }));
    }

    #[test]
    fn submit_evidence_requires_paired_url_hash() {
        let payer = principal(13);
        let recipient = principal(14);
        let (_, dispute) = make_disputed_deal_with_dispute(
            payer,
            recipient,
            vec![],
            DisputePhase::Evidence,
            10_000,
        );
        // URL without hash → ValidationError.
        let err = submit_evidence(
            payer,
            dispute.id,
            None,
            Some("https://example.com".to_owned()),
            None,
            200,
        )
        .unwrap_err();
        assert!(matches!(err, EscrowError::ValidationError(_)));
        // Hash without URL → ValidationError.
        let err =
            submit_evidence(payer, dispute.id, None, None, Some(vec![0_u8; 32]), 200).unwrap_err();
        assert!(matches!(err, EscrowError::ValidationError(_)));
    }

    #[test]
    fn submit_evidence_rejects_short_hash() {
        let payer = principal(60);
        let recipient = principal(61);
        let (_, dispute) = make_disputed_deal_with_dispute(
            payer,
            recipient,
            vec![],
            DisputePhase::Evidence,
            10_000,
        );
        let err = submit_evidence(
            payer,
            dispute.id,
            None,
            Some("https://example.com".to_owned()),
            Some(vec![0_u8; 16]),
            200,
        )
        .unwrap_err();
        match err {
            EscrowError::ValidationError(msg) => {
                assert!(msg.contains("32 bytes"), "msg: {msg}");
            }
            other => panic!("wrong error: {other:?}"),
        }
    }

    #[test]
    fn submit_evidence_returns_dispute_not_found() {
        let err = submit_evidence(principal(1), 999_999, Some("x".to_owned()), None, None, 200)
            .unwrap_err();
        assert_eq!(err, EscrowError::DisputeNotFound);
    }

    // --- supporting types referenced by the helper ---
    fn _imports_used_by_helper(_e: Evidence) {}

    // --- cast_vote ---

    fn make_dispute_with_panel(
        payer_id: u8,
        recipient_id: u8,
        arbitrator_ids: &[u8],
        phase: DisputePhase,
        evidence_deadline_ns: u64,
        voting_deadline_ns: u64,
    ) -> (Principal, Vec<Principal>, super::DisputeId) {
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

    #[test]
    fn cast_vote_records_panel_vote() {
        let (_, arbs, dispute_id) =
            make_dispute_with_panel(10, 11, &[20, 21, 22], DisputePhase::Voting, 100, 1_000);
        let view = cast_vote(arbs[0], dispute_id, super::Vote::ConcludedCorrectly, 200).unwrap();
        let member = view.panel.iter().find(|m| m.principal == arbs[0]).unwrap();
        assert_eq!(member.vote, Some(super::Vote::ConcludedCorrectly));
    }

    #[test]
    fn cast_vote_lazy_advances_phase() {
        let (_, arbs, dispute_id) =
            make_dispute_with_panel(30, 31, &[32, 33, 34], DisputePhase::Evidence, 100, 1_000);
        // now_ns = 200 → past evidence deadline → lazy-advance should set Voting.
        let view = cast_vote(arbs[0], dispute_id, super::Vote::IncorrectlyConcluded, 200).unwrap();
        assert_eq!(view.phase, DisputePhase::Voting);
    }

    #[test]
    fn cast_vote_latest_wins_overwrite() {
        let (_, arbs, dispute_id) =
            make_dispute_with_panel(40, 41, &[42, 43, 44], DisputePhase::Voting, 100, 1_000);
        cast_vote(arbs[0], dispute_id, super::Vote::ConcludedCorrectly, 200).unwrap();
        let view2 = cast_vote(arbs[0], dispute_id, super::Vote::IncorrectlyConcluded, 300).unwrap();
        let member = view2.panel.iter().find(|m| m.principal == arbs[0]).unwrap();
        assert_eq!(member.vote, Some(super::Vote::IncorrectlyConcluded));
    }

    #[test]
    fn votes_stay_hidden_from_everyone_but_their_author_while_open() {
        let (payer, arbs, dispute_id) =
            make_dispute_with_panel(45, 46, &[47, 48, 49], DisputePhase::Voting, 100, 1_000);
        let first = cast_vote(arbs[0], dispute_id, super::Vote::ConcludedCorrectly, 200).unwrap();
        let second =
            cast_vote(arbs[1], dispute_id, super::Vote::IncorrectlyConcluded, 300).unwrap();

        let votes = |view: &super::DisputeView| -> Vec<Option<super::Vote>> {
            view.panel.iter().map(|m| m.vote.clone()).collect()
        };
        assert_eq!(
            votes(&first),
            vec![Some(super::Vote::ConcludedCorrectly), None, None]
        );
        assert_eq!(
            votes(&second),
            vec![None, Some(super::Vote::IncorrectlyConcluded), None]
        );
        assert_eq!(
            votes(&get(arbs[2], dispute_id).unwrap()),
            vec![None, None, None]
        );
        assert_eq!(
            votes(&get(payer, dispute_id).unwrap()),
            vec![None, None, None]
        );

        let args = ListMyDisputesArgs {
            offset: None,
            limit: None,
            phase: None,
        };
        let listed = list_for_caller(payer, &args);
        let mine = listed.iter().find(|d| d.id == dispute_id).unwrap();
        assert_eq!(votes(mine), vec![None, None, None]);
        let listed = list_for_caller(arbs[0], &args);
        let mine = listed.iter().find(|d| d.id == dispute_id).unwrap();
        assert_eq!(
            votes(mine),
            vec![Some(super::Vote::ConcludedCorrectly), None, None]
        );
    }

    #[test]
    fn cast_vote_rejects_non_panel_caller() {
        let (_, _, dispute_id) =
            make_dispute_with_panel(50, 51, &[52, 53, 54], DisputePhase::Voting, 100, 1_000);
        let stranger = make_arbitrator(99, None, ArbitratorStatus::Active);
        let err =
            cast_vote(stranger, dispute_id, super::Vote::ConcludedCorrectly, 200).unwrap_err();
        assert_eq!(err, EscrowError::NotAssignedArbitrator);
    }

    #[test]
    fn cast_vote_rejects_suspended_arbitrator() {
        let (_, arbs, dispute_id) =
            make_dispute_with_panel(60, 61, &[62, 63, 64], DisputePhase::Voting, 100, 1_000);
        with_arbitrator(arbs[0], |a| a.status = ArbitratorStatus::Suspended);
        let err = cast_vote(arbs[0], dispute_id, super::Vote::ConcludedCorrectly, 200).unwrap_err();
        assert_eq!(err, EscrowError::ArbitratorNotActive);
    }

    #[test]
    fn cast_vote_rejects_before_voting_opens() {
        let (_, arbs, dispute_id) =
            make_dispute_with_panel(70, 71, &[72, 73, 74], DisputePhase::Evidence, 1_000, 5_000);
        // now_ns = 500 → still inside Evidence window.
        let err = cast_vote(arbs[0], dispute_id, super::Vote::ConcludedCorrectly, 500).unwrap_err();
        match err {
            EscrowError::InvalidDisputePhase { expected, actual } => {
                assert_eq!(expected, "Voting");
                assert!(actual.contains("not yet open"), "actual: {actual}");
            }
            other => panic!("wrong error: {other:?}"),
        }
    }

    #[test]
    fn cast_vote_rejects_after_voting_closes() {
        let (_, arbs, dispute_id) =
            make_dispute_with_panel(80, 81, &[82, 83, 84], DisputePhase::Voting, 100, 1_000);
        let err =
            cast_vote(arbs[0], dispute_id, super::Vote::ConcludedCorrectly, 1_500).unwrap_err();
        match err {
            EscrowError::InvalidDisputePhase { expected, actual } => {
                assert!(expected.contains("Voting"));
                assert!(actual.contains("deadline passed"), "actual: {actual}");
            }
            other => panic!("wrong error: {other:?}"),
        }
    }

    #[test]
    fn cast_vote_rejects_resolved_dispute() {
        let (_, arbs, dispute_id) =
            make_dispute_with_panel(90, 91, &[92, 93, 94], DisputePhase::Resolved, 100, 1_000);
        let err = cast_vote(arbs[0], dispute_id, super::Vote::ConcludedCorrectly, 200).unwrap_err();
        match err {
            EscrowError::InvalidDisputePhase { expected, actual } => {
                assert_eq!(expected, "Voting");
                assert_eq!(actual, "Resolved");
            }
            other => panic!("wrong error: {other:?}"),
        }
    }

    #[test]
    fn cast_vote_returns_dispute_not_found_for_unknown_id() {
        let arb = make_arbitrator(199, None, ArbitratorStatus::Active);
        let err = cast_vote(arb, 999_999, super::Vote::Abstain, 200).unwrap_err();
        assert_eq!(err, EscrowError::DisputeNotFound);
    }

    // --- paid_panel_ledger_fees ---

    #[test]
    fn paid_panel_ledger_fees_prices_each_payout_at_the_fee_it_cost() {
        let (_, arbs, dispute_id) =
            make_dispute_with_panel(50, 51, &[52, 53, 54, 55], DisputePhase::Voting, 100, 1_000);
        with_dispute(dispute_id, |d| {
            for m in &mut d.panel {
                if m.principal == arbs[0] {
                    m.paid_at_ns = Some(1);
                    m.payout_ledger_fee = Some(10_000);
                } else if m.principal == arbs[1] {
                    m.paid_at_ns = Some(2);
                    m.payout_ledger_fee = Some(5_000);
                } else if m.principal == arbs[2] {
                    // Paid before the fee was recorded.
                    m.paid_at_ns = Some(3);
                }
            }
        });

        // The unpaid seat costs nothing; the unrecorded one is priced at
        // the current fee.
        assert_eq!(
            super::paid_panel_ledger_fees(dispute_id, 7_000),
            Ok(10_000 + 5_000 + 7_000)
        );
    }

    // --- tally_votes (quorum + tie semantics) ---

    use super::tally_votes;
    use crate::types::dispute::DisputeOutcome;

    fn pm(vote: Option<super::Vote>) -> PanelMember {
        PanelMember {
            principal: principal(0),
            vote,
            paid_at_ns: None,
            payout_tx: None,
            payout_ledger_fee: None,
        }
    }

    fn seat(id: u8, vote: Option<super::Vote>) -> PanelMember {
        PanelMember {
            principal: principal(id),
            ..pm(vote)
        }
    }

    #[test]
    fn new_round_replaces_only_the_arbitrators_without_a_vote() {
        let mut panel = vec![
            seat(1, Some(super::Vote::ConcludedCorrectly)),
            seat(2, None),
            seat(3, Some(super::Vote::Abstain)),
        ];
        let replaced = super::refill_silent_seats(&mut panel, &[principal(7), principal(8)]);

        assert_eq!(replaced, vec![principal(2), principal(3)]);
        let seats: Vec<(Principal, Option<super::Vote>)> = panel
            .iter()
            .map(|m| (m.principal, m.vote.clone()))
            .collect();
        assert_eq!(
            seats,
            vec![
                (principal(1), Some(super::Vote::ConcludedCorrectly)),
                (principal(7), None),
                (principal(8), None),
            ]
        );
    }

    #[test]
    fn new_round_keeps_silent_arbitrators_when_nobody_can_replace_them() {
        let mut panel = vec![
            seat(1, Some(super::Vote::ConcludedCorrectly)),
            seat(2, Some(super::Vote::IncorrectlyConcluded)),
            seat(3, None),
            seat(4, None),
            seat(5, None),
        ];
        let replaced = super::refill_silent_seats(&mut panel, &[principal(9)]);

        assert_eq!(replaced, vec![principal(3)]);
        let principals: Vec<Principal> = panel.iter().map(|m| m.principal).collect();
        assert_eq!(
            principals,
            vec![
                principal(1),
                principal(2),
                principal(9),
                principal(4),
                principal(5)
            ]
        );
        assert!(super::refill_silent_seats(&mut panel, &[]).is_empty());
    }

    #[test]
    fn no_majority_keeps_the_deal_in_dispute() {
        let outcome = DisputeOutcome::NoQuorum {
            cc: 1,
            ic: 1,
            abstain: 1,
        };
        assert_eq!(
            super::outcome_to_deal_status(&outcome),
            DealStatus::Disputed
        );
    }

    #[test]
    fn tally_two_cc_one_ic_settles() {
        let panel = vec![
            pm(Some(super::Vote::ConcludedCorrectly)),
            pm(Some(super::Vote::ConcludedCorrectly)),
            pm(Some(super::Vote::IncorrectlyConcluded)),
        ];
        match tally_votes(&panel, 3) {
            DisputeOutcome::Settled { cc, ic, abstain } => {
                assert_eq!((cc, ic, abstain), (2, 1, 0));
            }
            other => panic!("wrong outcome: {other:?}"),
        }
    }

    #[test]
    fn tally_two_cc_one_abstain_settles_with_quorum() {
        let panel = vec![
            pm(Some(super::Vote::ConcludedCorrectly)),
            pm(Some(super::Vote::ConcludedCorrectly)),
            pm(Some(super::Vote::Abstain)),
        ];
        match tally_votes(&panel, 3) {
            DisputeOutcome::Settled { cc, ic, abstain } => {
                assert_eq!((cc, ic, abstain), (2, 0, 1));
            }
            other => panic!("wrong outcome: {other:?}"),
        }
    }

    #[test]
    fn tally_two_ic_refunds() {
        let panel = vec![
            pm(Some(super::Vote::IncorrectlyConcluded)),
            pm(Some(super::Vote::IncorrectlyConcluded)),
            pm(Some(super::Vote::Abstain)),
        ];
        match tally_votes(&panel, 3) {
            DisputeOutcome::Refunded { cc, ic, abstain } => {
                assert_eq!((cc, ic, abstain), (0, 2, 1));
            }
            other => panic!("wrong outcome: {other:?}"),
        }
    }

    #[test]
    fn tally_one_cc_one_ic_one_abstain_no_quorum() {
        let panel = vec![
            pm(Some(super::Vote::ConcludedCorrectly)),
            pm(Some(super::Vote::IncorrectlyConcluded)),
            pm(Some(super::Vote::Abstain)),
        ];
        match tally_votes(&panel, 3) {
            DisputeOutcome::NoQuorum { cc, ic, abstain } => {
                assert_eq!((cc, ic, abstain), (1, 1, 1));
            }
            other => panic!("wrong outcome: {other:?}"),
        }
    }

    #[test]
    fn tally_one_cc_two_abstain_no_quorum() {
        let panel = vec![
            pm(Some(super::Vote::ConcludedCorrectly)),
            pm(Some(super::Vote::Abstain)),
            pm(Some(super::Vote::Abstain)),
        ];
        match tally_votes(&panel, 3) {
            DisputeOutcome::NoQuorum { cc, ic, abstain } => {
                assert_eq!((cc, ic, abstain), (1, 0, 2));
            }
            other => panic!("wrong outcome: {other:?}"),
        }
    }

    #[test]
    fn tally_three_abstain_no_quorum() {
        let panel = vec![
            pm(Some(super::Vote::Abstain)),
            pm(Some(super::Vote::Abstain)),
            pm(Some(super::Vote::Abstain)),
        ];
        match tally_votes(&panel, 3) {
            DisputeOutcome::NoQuorum { cc, ic, abstain } => {
                assert_eq!((cc, ic, abstain), (0, 0, 3));
            }
            other => panic!("wrong outcome: {other:?}"),
        }
    }

    #[test]
    fn tally_non_voted_treated_as_abstain() {
        // A non-vote (vote = None) from a deregistered or
        // suspended arbitrator counts as Abstain at finalize time.
        let panel = vec![
            pm(Some(super::Vote::ConcludedCorrectly)),
            pm(Some(super::Vote::ConcludedCorrectly)),
            pm(None),
        ];
        match tally_votes(&panel, 3) {
            DisputeOutcome::Settled { cc, ic, abstain } => {
                // The None counts toward `abstain` rolled up.
                assert_eq!((cc, ic, abstain), (2, 0, 1));
            }
            other => panic!("wrong outcome: {other:?}"),
        }
    }

    #[test]
    fn tally_panel_5_two_two_one_no_quorum() {
        // Panel of 5: quorum = 3 non-abstain. 2-2-1 with one abstain
        // → tie → NoQuorum.
        let panel = vec![
            pm(Some(super::Vote::ConcludedCorrectly)),
            pm(Some(super::Vote::ConcludedCorrectly)),
            pm(Some(super::Vote::IncorrectlyConcluded)),
            pm(Some(super::Vote::IncorrectlyConcluded)),
            pm(Some(super::Vote::Abstain)),
        ];
        match tally_votes(&panel, 5) {
            DisputeOutcome::NoQuorum { cc, ic, abstain } => {
                assert_eq!((cc, ic, abstain), (2, 2, 1));
            }
            other => panic!("wrong outcome: {other:?}"),
        }
    }

    // Note: `withdraw` is async (calls `ledger::fee` + `ledger::transfer`
    // when both proposals match). The error-only paths (Abstain rejected,
    // DisputeNotFound, NotAuthorised, InvalidDisputePhase) are covered by
    // the pocket-ic integration tests in `tests/it/disputes_withdraw.rs`.
    // No unit tests here to avoid pulling in a futures executor as a
    // dev-dependency just for two synchronous-equivalent error paths.

    #[test]
    fn tally_panel_5_three_two_settles() {
        let panel = vec![
            pm(Some(super::Vote::ConcludedCorrectly)),
            pm(Some(super::Vote::ConcludedCorrectly)),
            pm(Some(super::Vote::ConcludedCorrectly)),
            pm(Some(super::Vote::IncorrectlyConcluded)),
            pm(Some(super::Vote::IncorrectlyConcluded)),
        ];
        match tally_votes(&panel, 5) {
            DisputeOutcome::Settled { cc, ic, abstain } => {
                assert_eq!((cc, ic, abstain), (3, 2, 0));
            }
            other => panic!("wrong outcome: {other:?}"),
        }
    }

    // --- assigned counter sanity (single-arbitrator case) ---

    #[test]
    fn arbitrator_assigned_counter_helper() {
        // We don't test `open()` directly here (async + raw_rand not available
        // in unit tests). Instead, confirm the helper math used by `open_locked`
        // when bumping `disputes_assigned` after panel commit.
        let arb = make_arbitrator(180, None, ArbitratorStatus::Active);
        with_arbitrator(arb, |a| {
            a.disputes_assigned = a.disputes_assigned.saturating_add(1);
        });
        let loaded = get_arbitrator(arb).unwrap();
        assert_eq!(loaded.disputes_assigned, 1);
    }
}

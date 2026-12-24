use candid::Principal;

use crate::{
    api::deals::errors::EscrowError,
    memory,
    types::{
        deal::{Consent, Deal, DealFees, DealStatus, ExpiryPolicy, Signature},
        dispute::{Dispute, DisputeConfig, PANEL_SIZE_CEILING},
        ledger_types::TransferLeg,
        state::Config,
    },
};

const MAX_TITLE_LEN: u32 = 200;
const MAX_NOTE_LEN: u32 = 1000;
/// Open deals any principal may have, whatever its history. The
/// reliability service lowers it for principals without a score yet.
pub const MAX_ACTIVE_DEALS_PER_PRINCIPAL: u32 = 50;

/// ~500 years in nanoseconds — the practical u64 ceiling.
const MAX_EXPIRY_WINDOW_NS: u64 = 500 * 365 * 24 * 60 * 60 * 1_000_000_000;

/// Refuses a new deal when `caller` already has `max` open (non-terminal)
/// deals that it created. `max` comes from `services::reliability::validate`.
pub fn validate_caller_deal_limit(caller: Principal, max: u32) -> Result<(), EscrowError> {
    if memory::count_active_deals_for(caller) >= max {
        return Err(EscrowError::TooManyActiveDeals { max });
    }
    Ok(())
}

pub fn validate_create(amount: u128, expires_at_ns: u64, now_ns: u64) -> Result<(), EscrowError> {
    if amount == 0 {
        return Err(EscrowError::InvalidAmount);
    }
    if expires_at_ns <= now_ns {
        return Err(EscrowError::InvalidExpiry);
    }
    if expires_at_ns.saturating_sub(now_ns) > MAX_EXPIRY_WINDOW_NS {
        return Err(EscrowError::ExpiryTooFar);
    }
    Ok(())
}

/// Returns the strict floor `amount` must exceed to be viable across
/// every terminal path: happy-path settle/refund AND a dispute opened
/// with the deal's locked panel size.
///
/// Formula: `floor = max(happy, dispute)` where
/// - `happy = escrow_fee + ledger_fee` (settle/refund pays one outgoing ledger fee and retains
///   `escrow_fee` in the subaccount).
/// - `dispute = 2 * dispute_reserve_per_party + (panel_size + 1) * ledger_fee` (panel fan-out is
///   one ledger fee per arbitrator plus one for the prevailing-party transfer; matches the existing
///   `open_dispute` headroom check in `services::disputes`).
///
/// `amount > floor` is required — a deal at exactly the floor would
/// leave zero remainder for the recipient or the prevailing party.
#[must_use]
pub fn compute_min_viable_amount(fees: &DealFees, ledger_fee: u128, panel_size: u32) -> u128 {
    let happy = compute_min_viable_tip_amount(fees, ledger_fee);
    let dispute = fees
        .dispute_reserve_per_party
        .saturating_mul(2)
        .saturating_add(ledger_fee.saturating_mul(u128::from(panel_size).saturating_add(1)));
    happy.max(dispute)
}

/// Rejects a `create_deal` whose `amount` is at or below the computed
/// floor. Returns `EscrowError::AmountBelowMinimum { min }` carrying
/// the **smallest acceptable amount** (i.e. `floor + 1`), matching the
/// convention of `AmountTooSmallForArbitration` so callers can retry
/// with the reported value directly.
pub fn validate_min_amount(
    amount: u128,
    fees: &DealFees,
    ledger_fee: u128,
    panel_size: u32,
) -> Result<(), EscrowError> {
    reject_at_or_below_floor(
        amount,
        compute_min_viable_amount(fees, ledger_fee, panel_size),
    )
}

/// Returns the strict floor for a tip. A tip can never be disputed,
/// so only the happy path counts: the claim or the expiry refund pays
/// one outgoing ledger fee and keeps `escrow_fee` in the subaccount.
#[must_use]
pub fn compute_min_viable_tip_amount(fees: &DealFees, ledger_fee: u128) -> u128 {
    fees.escrow_fee.saturating_add(ledger_fee)
}

/// Same contract as [`validate_min_amount`], for a tip.
pub fn validate_min_tip_amount(
    amount: u128,
    fees: &DealFees,
    ledger_fee: u128,
) -> Result<(), EscrowError> {
    reject_at_or_below_floor(amount, compute_min_viable_tip_amount(fees, ledger_fee))
}

fn reject_at_or_below_floor(amount: u128, floor: u128) -> Result<(), EscrowError> {
    if amount <= floor {
        return Err(EscrowError::AmountBelowMinimum {
            min: floor.saturating_add(1),
        });
    }
    Ok(())
}

/// Refuses a deal on an ICRC ledger the controller has not listed in
/// `Config.allowed_ledgers`. Runs before the canister calls the ledger,
/// so an unknown ledger is never called.
pub fn validate_allowed_ledger(
    allowed_ledgers: &[Principal],
    ledger: Principal,
) -> Result<(), EscrowError> {
    if allowed_ledgers.contains(&ledger) {
        Ok(())
    } else {
        Err(EscrowError::UnsupportedAsset)
    }
}

/// Max byte length of an evidence note.
pub const MAX_EVIDENCE_NOTE_LEN: u32 = 4096;
/// Max byte length of an evidence artefact URL.
pub const MAX_EVIDENCE_URL_LEN: u32 = 2048;
/// Max pieces of evidence one principal may submit on one dispute. With
/// at most `PANEL_SIZE_CEILING` arbitrators plus the two parties, each
/// piece at its size limits, a dispute's evidence stays near 1 MB.
pub const MAX_EVIDENCE_PER_SUBMITTER: u32 = 10;
/// SHA-256 length in bytes — invariant for evidence artefact hashes.
pub const SHA256_LEN: usize = 32;

/// Maximum allowed evidence/voting window. `validate_dispute_config`
/// rejects values above this limit so admin can't accidentally make
/// a dispute unclosable by setting a year-long window.
const MAX_DISPUTE_WINDOW_NS: u64 = 30 * 24 * 60 * 60 * 1_000_000_000;

/// Validates a `DisputeConfig` against the invariants documented on
/// the type's fields. Called from `update_config` before persisting
/// a controller-supplied config so the dispute machinery can rely on
/// the invariants at runtime.
///
/// Invariants enforced:
/// - `panel_size >= 3` and `panel_size % 2 == 1` (odd-only — the tally rules assume no tie is
///   possible without an abstention).
/// - `evidence_window_ns > 0` and `voting_window_ns > 0` (zero windows make deadlines pass
///   instantly, leaving no time for submissions / votes).
/// - Both windows `<= MAX_DISPUTE_WINDOW_NS` (~30 days; protects against admin foot-guns).
/// - `arbitration_fee_bps <= 10_000` (100% — anything higher would take more than the disputed
///   amount in fees).
/// - `withdraw_fee_pct <= 100` (percentage; values above 100 would pay arbitrators more than the
///   full arbitration fee).
pub fn validate_dispute_config(cfg: &DisputeConfig) -> Result<(), EscrowError> {
    if cfg.panel_size < 3 {
        return Err(EscrowError::ValidationError(format!(
            "panel_size must be >= 3, got {}",
            cfg.panel_size,
        )));
    }
    if cfg.panel_size.is_multiple_of(2) {
        return Err(EscrowError::ValidationError(format!(
            "panel_size must be odd (no tie possible without abstention), got {}",
            cfg.panel_size,
        )));
    }
    if cfg.min_panel_size < 3 {
        return Err(EscrowError::ValidationError(format!(
            "min_panel_size must be >= 3, got {}",
            cfg.min_panel_size,
        )));
    }
    if cfg.min_panel_size.is_multiple_of(2) {
        return Err(EscrowError::ValidationError(format!(
            "min_panel_size must be odd, got {}",
            cfg.min_panel_size,
        )));
    }
    if cfg.max_panel_size < cfg.min_panel_size {
        return Err(EscrowError::ValidationError(format!(
            "max_panel_size ({}) must be >= min_panel_size ({})",
            cfg.max_panel_size, cfg.min_panel_size,
        )));
    }
    if cfg.max_panel_size.is_multiple_of(2) {
        return Err(EscrowError::ValidationError(format!(
            "max_panel_size must be odd, got {}",
            cfg.max_panel_size,
        )));
    }
    if cfg.max_panel_size > PANEL_SIZE_CEILING {
        return Err(EscrowError::ValidationError(format!(
            "max_panel_size must be <= {PANEL_SIZE_CEILING}, got {}",
            cfg.max_panel_size,
        )));
    }
    if cfg.panel_size < cfg.min_panel_size || cfg.panel_size > cfg.max_panel_size {
        return Err(EscrowError::ValidationError(format!(
            "panel_size ({}) must be within [min_panel_size ({}), max_panel_size ({})]",
            cfg.panel_size, cfg.min_panel_size, cfg.max_panel_size,
        )));
    }
    if cfg.evidence_window_ns == 0 {
        return Err(EscrowError::ValidationError(
            "evidence_window_ns must be > 0".to_owned(),
        ));
    }
    if cfg.voting_window_ns == 0 {
        return Err(EscrowError::ValidationError(
            "voting_window_ns must be > 0".to_owned(),
        ));
    }
    if cfg.evidence_window_ns > MAX_DISPUTE_WINDOW_NS {
        return Err(EscrowError::ValidationError(format!(
            "evidence_window_ns must be <= {MAX_DISPUTE_WINDOW_NS} (~30 days), got {}",
            cfg.evidence_window_ns,
        )));
    }
    if cfg.voting_window_ns > MAX_DISPUTE_WINDOW_NS {
        return Err(EscrowError::ValidationError(format!(
            "voting_window_ns must be <= {MAX_DISPUTE_WINDOW_NS} (~30 days), got {}",
            cfg.voting_window_ns,
        )));
    }
    if cfg.arbitration_fee_bps > 10_000 {
        return Err(EscrowError::ValidationError(format!(
            "arbitration_fee_bps must be <= 10_000 (100%), got {}",
            cfg.arbitration_fee_bps,
        )));
    }
    if cfg.withdraw_fee_pct > 100 {
        return Err(EscrowError::ValidationError(format!(
            "withdraw_fee_pct must be <= 100, got {}",
            cfg.withdraw_fee_pct,
        )));
    }
    Ok(())
}

/// Validates a top-level [`Config`]. Delegates to
/// [`validate_dispute_config`] for the nested struct.
pub fn validate_config(cfg: &Config) -> Result<(), EscrowError> {
    validate_dispute_config(&cfg.dispute_config)?;
    validate_allowed_ledgers(cfg)
}

/// Most ledgers `Config.allowed_ledgers` may list. `Config` is the one
/// piece of state `pre_upgrade` still serialises, so it must stay
/// bounded: an upgrade's cost may not grow with what a controller adds.
pub const MAX_ALLOWED_LEDGERS: usize = 100;

/// Refuses a ledger listed twice in `Config.allowed_ledgers`, so
/// removing it once really removes it, and a list longer than
/// [`MAX_ALLOWED_LEDGERS`].
fn validate_allowed_ledgers(cfg: &Config) -> Result<(), EscrowError> {
    validate_allowed_ledger_count(cfg.allowed_ledgers.len())?;
    for (i, ledger) in cfg.allowed_ledgers.iter().enumerate() {
        if cfg.allowed_ledgers[..i].contains(ledger) {
            return Err(EscrowError::ValidationError(format!(
                "ledger {ledger} is listed twice in allowed_ledgers",
            )));
        }
    }
    Ok(())
}

/// Refuses an allowed-ledger list of `count` entries when it is longer
/// than [`MAX_ALLOWED_LEDGERS`].
pub fn validate_allowed_ledger_count(count: usize) -> Result<(), EscrowError> {
    if count > MAX_ALLOWED_LEDGERS {
        return Err(EscrowError::ValidationError(format!(
            "allowed_ledgers may list at most {MAX_ALLOWED_LEDGERS} ledgers, got {count}",
        )));
    }
    Ok(())
}

/// Validates a deal creator's per-deal `panel_size` choice against
/// the active `DisputeConfig` bounds.
///
/// `None` is always valid — it means "use whatever
/// `DisputeConfig.panel_size` is current at `open_dispute` time".
///
/// `Some(n)` requires `n` to be:
/// - Odd (no tie possible without an abstention; tally rules require this).
/// - Within `[cfg.min_panel_size, cfg.max_panel_size]`.
///
/// Out-of-range / even values return
/// `EscrowError::PanelSizeOutOfRange { min, max, got }` carrying the
/// active range AND the offending value so the caller can render the
/// rejection (and surface logs) without correlating with the request
/// payload. Both kinds of violation use the same variant — clients
/// can distinguish them by checking whether `got` is in `[min, max]`
/// (even-in-range) or outside (out-of-range).
pub fn validate_panel_size_choice(
    panel_size: Option<u32>,
    cfg: &DisputeConfig,
) -> Result<(), EscrowError> {
    let Some(n) = panel_size else {
        return Ok(());
    };
    let in_range = n >= cfg.min_panel_size && n <= cfg.max_panel_size;
    if !in_range || n.is_multiple_of(2) {
        return Err(EscrowError::PanelSizeOutOfRange {
            min: cfg.min_panel_size,
            max: cfg.max_panel_size,
            got: n,
        });
    }
    Ok(())
}

/// Validates that `principal` is a legal target for arbitrator
/// registration. Rejects:
/// - The anonymous principal — degenerate; cannot vote anyway.
/// - The canister's own principal — would create circular self-arbitration risks if the canister
///   ever became its own caller via timer-driven flows.
pub fn validate_arbitrator_principal(
    principal: Principal,
    canister_id: Principal,
) -> Result<(), EscrowError> {
    if principal == Principal::anonymous() {
        return Err(EscrowError::AnonymousParty);
    }
    if principal == canister_id {
        return Err(EscrowError::ValidationError(
            "cannot register the canister's own principal as an arbitrator".to_owned(),
        ));
    }
    Ok(())
}

pub fn validate_metadata(title: Option<&str>, note: Option<&str>) -> Result<(), EscrowError> {
    if let Some(t) = title {
        if t.len() > MAX_TITLE_LEN as usize {
            return Err(EscrowError::MetadataTooLong {
                field: "title".to_owned(),
                max: MAX_TITLE_LEN,
            });
        }
    }
    if let Some(n) = note {
        if n.len() > MAX_NOTE_LEN as usize {
            return Err(EscrowError::MetadataTooLong {
                field: "note".to_owned(),
                max: MAX_NOTE_LEN,
            });
        }
    }
    Ok(())
}

/// Resolves payer/recipient and their initial consent from the caller and
/// supplied args.
///
/// Rules:
/// - `payer` and `recipient` may both be `None`; in that case the caller defaults to payer and the
///   recipient remains unset.
/// - The caller must be one of the resolved parties.
/// - The caller's consent is `Accepted`; the counterparty's is `Pending`.
pub fn resolve_parties(
    caller: Principal,
    payer: Option<Principal>,
    recipient: Option<Principal>,
) -> Result<(Option<Principal>, Option<Principal>, Consent, Consent), EscrowError> {
    if payer.is_some_and(|p| p == Principal::anonymous())
        || recipient.is_some_and(|r| r == Principal::anonymous())
    {
        return Err(EscrowError::AnonymousParty);
    }

    let (payer, recipient) = match (payer, recipient) {
        (None, None) => (Some(caller), None),
        (None, Some(r)) if r == caller => (None, Some(caller)),
        (None, Some(r)) => (Some(caller), Some(r)),
        (Some(p), None) if p == caller => (Some(caller), None),
        (Some(p), None) => (Some(p), Some(caller)),
        (Some(p), Some(r)) => (Some(p), Some(r)),
    };

    if let (Some(p), Some(r)) = (payer, recipient) {
        if p == r {
            return Err(EscrowError::SelfDeal);
        }
    }

    let caller_is_payer = payer == Some(caller);
    let caller_is_recipient = recipient == Some(caller);

    if !caller_is_payer && !caller_is_recipient {
        return Err(EscrowError::NotAuthorised);
    }

    let payer_consent = if caller_is_payer {
        Consent::Accepted
    } else {
        Consent::Pending
    };
    let recipient_consent = if caller_is_recipient {
        Consent::Accepted
    } else {
        Consent::Pending
    };

    Ok((payer, recipient, payer_consent, recipient_consent))
}

/// Returns `true` if the deal is already settled and the caller is one of
/// its parties (idempotent success).
/// Returns `Err` if acceptance is not allowed.
///
/// Acceptance requires:
/// - Deal is `Funded` and not expired.
/// - If a recipient is bound, the caller must match.
/// - For open deals (no bound recipient), a valid claim code is required, and the caller must be
///   the claimer of any claim already in flight ([`pending_tip_claimer`]).
pub fn validate_can_accept(
    deal: &Deal,
    caller: Principal,
    now_ns: u64,
    claim_code: Option<&str>,
) -> Result<bool, EscrowError> {
    match deal.status {
        // The answer is the full deal, so only its parties get it. A tip's
        // claimer is its recipient by now.
        DealStatus::Settled if deal.payer == Some(caller) || deal.recipient == Some(caller) => {
            return Ok(true)
        }
        DealStatus::Settled => return Err(EscrowError::RecipientMismatch),
        DealStatus::Funded => {}
        _ => {
            return Err(EscrowError::InvalidState {
                expected: "Funded".to_owned(),
                actual: format!("{:?}", deal.status),
            })
        }
    }

    if deal.expires_at_ns <= now_ns {
        return Err(EscrowError::Expired);
    }

    if let Some(bound) = deal.recipient {
        if bound != caller {
            return Err(EscrowError::RecipientMismatch);
        }
    } else {
        let expected = deal
            .claim_code
            .as_ref()
            .ok_or(EscrowError::ValidationError(
                "Deal has no claim code".to_owned(),
            ))?;
        let provided = claim_code.ok_or(EscrowError::MissingClaimCode)?;
        if provided != expected.as_str() {
            return Err(EscrowError::InvalidClaimCode);
        }
        // The payout recorded for an earlier claimer may have landed,
        // so the tip stays theirs until its outcome is known.
        if pending_tip_claimer(deal).is_some_and(|claimer| claimer != caller) {
            return Err(EscrowError::RecipientMismatch);
        }
    }

    Ok(false)
}

/// The claimer of a tip whose payout was sent but whose outcome is not
/// stored yet, or `None`.
///
/// A tip's claimer becomes its recipient only in the write that stores
/// the landed payout, so a payout that fails leaves the tip unclaimed
/// and claimable again through the tip path. While the outcome is
/// unknown, the `SettlementPayout` record that
/// `ledger::send_deal_transfer` keeps on the deal is the claim in
/// flight: it may have landed, so only that claimer may claim, and
/// finishing the tip (a retry, `reclaim_deal`, the expiry sweep) means
/// resending that payout to them.
#[must_use]
pub fn pending_tip_claimer(deal: &Deal) -> Option<Principal> {
    if deal.recipient.is_some() {
        return None;
    }
    deal.pending_transfer
        .as_ref()
        .filter(|pending| pending.leg == TransferLeg::SettlementPayout)
        .map(|pending| pending.to.owner)
}

/// Who may read a deal's claim preview (`get_claimable_deal`): its
/// creator and its parties, or anyone holding the deal's claim code,
/// which travels in the share link. Without it the preview would show
/// the amount, title and note of every deal to anyone, deal ids being
/// sequential.
pub fn validate_can_preview_claim(
    deal: &Deal,
    caller: Principal,
    claim_code: Option<&str>,
) -> Result<(), EscrowError> {
    if deal.created_by == caller || deal.payer == Some(caller) || deal.recipient == Some(caller) {
        return Ok(());
    }
    let provided = claim_code.ok_or(EscrowError::MissingClaimCode)?;
    match deal.claim_code.as_deref() {
        Some(expected) if expected == provided => Ok(()),
        _ => Err(EscrowError::InvalidClaimCode),
    }
}

/// Returns `true` if the deal is already refunded (idempotent success).
/// Returns `Err` if reclaim is not allowed.
pub fn validate_can_reclaim(
    deal: &Deal,
    caller: Principal,
    now_ns: u64,
) -> Result<bool, EscrowError> {
    match deal.payer {
        Some(p) if p != caller => return Err(EscrowError::NotAuthorised),
        None => return Err(EscrowError::PayerNotSet),
        Some(_) => {}
    }
    match deal.status {
        DealStatus::Refunded => return Ok(true),
        DealStatus::Funded => {}
        _ => {
            return Err(EscrowError::InvalidState {
                expected: "Funded".to_owned(),
                actual: format!("{:?}", deal.status),
            })
        }
    }

    if deal.expires_at_ns > now_ns {
        return Err(EscrowError::NotExpired);
    }

    Ok(false)
}

/// Validates that `caller` (a party) can cancel the deal. Returns
/// `Ok(true)` when it is already `Cancelled`: the deal is not cancelled
/// again, but the service still returns any deposit left in its
/// subaccount to the creator.
pub fn validate_can_cancel(deal: &Deal, caller: Principal) -> Result<bool, EscrowError> {
    let caller_is_party = deal.payer == Some(caller) || deal.recipient == Some(caller);
    if !caller_is_party {
        return Err(EscrowError::NotAuthorised);
    }
    match deal.status {
        DealStatus::Created => Ok(false),
        DealStatus::Cancelled => Ok(true),
        _ => Err(EscrowError::InvalidState {
            expected: "Created".to_owned(),
            actual: format!("{:?}", deal.status),
        }),
    }
}

/// Validates that the caller can consent to a deal.
///
/// Consent is allowed in `Created` or `Funded` states (a counterparty may
/// consent after the other party has already funded).
///
/// A first consent on an expired `Created` deal is rejected with
/// `Expired`: it would fund a deal that is already past its deadline,
/// where neither party can sign or open a dispute any more and the
/// expiry sweep would settle it at once on the default-YES rule. A
/// repeated consent from a party that already consented stays an
/// idempotent success.
///
/// Returns the caller's role: `true` if payer, `false` if recipient.
pub fn validate_can_consent(
    deal: &Deal,
    caller: Principal,
    now_ns: u64,
) -> Result<bool, EscrowError> {
    match deal.status {
        DealStatus::Created | DealStatus::Funded => {}
        _ => {
            return Err(EscrowError::InvalidState {
                expected: "Created or Funded".to_owned(),
                actual: format!("{:?}", deal.status),
            })
        }
    }

    let is_payer = resolve_caller_role(deal, caller)?;
    let caller_consent = if is_payer {
        &deal.payer_consent
    } else {
        &deal.recipient_consent
    };
    let first_consent = !matches!(caller_consent, Consent::Accepted);
    if deal.status == DealStatus::Created && first_consent && deal.expires_at_ns <= now_ns {
        return Err(EscrowError::Expired);
    }

    Ok(is_payer)
}

/// Validates that the caller can reject a deal.
///
/// Rejection is only allowed in the `Created` state — once funds are in
/// escrow, the deal must be settled or refunded, not rejected.
///
/// Returns the caller's role: `true` if payer, `false` if recipient.
pub fn validate_can_reject(deal: &Deal, caller: Principal) -> Result<bool, EscrowError> {
    match deal.status {
        DealStatus::Created => {}
        DealStatus::Rejected => {
            return Err(EscrowError::AlreadyFinalised);
        }
        _ => {
            return Err(EscrowError::InvalidState {
                expected: "Created".to_owned(),
                actual: format!("{:?}", deal.status),
            })
        }
    }

    resolve_caller_role(deal, caller)
}

/// Refuses a new piece of evidence from `caller` once they have
/// submitted [`MAX_EVIDENCE_PER_SUBMITTER`] on this dispute.
pub fn validate_evidence_count(dispute: &Dispute, caller: Principal) -> Result<(), EscrowError> {
    let submitted = dispute
        .evidence
        .iter()
        .filter(|e| e.submitter == caller)
        .count();
    if submitted >= MAX_EVIDENCE_PER_SUBMITTER as usize {
        return Err(EscrowError::TooMuchEvidence {
            max: MAX_EVIDENCE_PER_SUBMITTER,
        });
    }
    Ok(())
}

/// Validates a single evidence submission at the canister boundary:
/// at least one of `note` / `(artefact_url + artefact_sha256)` present;
/// URL and hash paired; size + length caps.
pub fn validate_evidence(
    note: Option<&str>,
    artefact_url: Option<&str>,
    artefact_sha256: Option<&[u8]>,
) -> Result<(), EscrowError> {
    if note.is_none() && artefact_url.is_none() && artefact_sha256.is_none() {
        return Err(EscrowError::ValidationError(
            "evidence must contain at least a note or an artefact".to_owned(),
        ));
    }

    if artefact_url.is_some() != artefact_sha256.is_some() {
        return Err(EscrowError::ValidationError(
            "artefact_url and artefact_sha256 must be supplied together".to_owned(),
        ));
    }

    if let Some(n) = note {
        if n.len() > MAX_EVIDENCE_NOTE_LEN as usize {
            return Err(EscrowError::EvidenceTooLarge {
                max: MAX_EVIDENCE_NOTE_LEN,
            });
        }
    }

    if let Some(url) = artefact_url {
        if url.len() > MAX_EVIDENCE_URL_LEN as usize {
            // Use the typed `EvidenceTooLarge` variant so callers can
            // pattern-match all evidence size violations uniformly
            // (note overflow uses the same variant). The `max` field
            // tells the caller WHICH limit was breached without having
            // to parse a free-form message.
            return Err(EscrowError::EvidenceTooLarge {
                max: MAX_EVIDENCE_URL_LEN,
            });
        }
    }

    if let Some(hash) = artefact_sha256 {
        if hash.len() != SHA256_LEN {
            return Err(EscrowError::ValidationError(format!(
                "artefact_sha256 must be exactly {SHA256_LEN} bytes",
            )));
        }
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// Dispute validators
// ---------------------------------------------------------------------------

/// Returns `true` if the deal already has an open dispute (idempotent
/// success — the caller short-circuits and returns the existing dispute
/// view). Returns `Err` if opening a dispute is not allowed.
///
/// `open_dispute` is allowed when:
/// - The deal exists in `Funded` state.
/// - Both `payer` and `recipient` are bound — tip flows (open recipient) are not disputable, since
///   there's no bound counterparty in canister state.
/// - The caller is `payer` or `recipient` — either bound party can open a dispute (symmetric).
/// - The deal has not yet expired *unless* `allow_expired` is true.
/// - No dispute is already attached to the deal.
///
/// `allow_expired` is `false` for direct callers (the public
/// `open_dispute` endpoint) and `true` for the system-driven post-
/// expiry auto-dispute path used by `services::expiry` when the
/// tally after the deal's expiry policy (`apply_expiry_policy`)
/// produces a `Mixed` outcome on an expired deal. Direct callers
/// cannot bypass this: only the
/// `pub(crate) disputes::open_post_expiry` entry point passes
/// `true`, and it's only reachable from the expiry sweep.
pub fn validate_can_open_dispute(
    deal: &Deal,
    caller: Principal,
    now_ns: u64,
    allow_expired: bool,
) -> Result<bool, EscrowError> {
    if deal.recipient.is_none() || deal.payer.is_none() {
        return Err(EscrowError::DisputeRequiresBoundRecipient);
    }

    // Caller authorization — payer or recipient only.
    let caller_is_party = deal.payer == Some(caller) || deal.recipient == Some(caller);
    if !caller_is_party {
        return Err(EscrowError::NotAuthorised);
    }

    match deal.status {
        // Idempotent success — short-circuit at the service layer.
        DealStatus::Disputed => return Ok(true),
        DealStatus::Funded => {}
        _ => {
            return Err(EscrowError::InvalidState {
                expected: "Funded".to_owned(),
                actual: format!("{:?}", deal.status),
            })
        }
    }

    if deal.dispute.is_some() {
        return Err(EscrowError::DisputeAlreadyExists);
    }
    validate_no_pending_payout(deal)?;

    // Expiry-at-open check: direct callers can't open a dispute
    // after expiry. The expiry sweep, applying the deal's expiry
    // policy, is the canonical post-expiry dispatcher, and letting
    // a direct caller race it would let one party override what
    // the policy decides. The sweep itself bypasses this check via
    // `allow_expired = true` for the `Mixed` tally case (one
    // effective signature `Yes`, the other `No`, once the policy
    // has filled in any `Empty` one).
    if !allow_expired && deal.expires_at_ns <= now_ns {
        return Err(EscrowError::Expired);
    }

    Ok(false)
}

fn resolve_caller_role(deal: &Deal, caller: Principal) -> Result<bool, EscrowError> {
    if deal.payer == Some(caller) {
        Ok(true)
    } else if deal.recipient == Some(caller) {
        Ok(false)
    } else {
        Err(EscrowError::NotAuthorised)
    }
}

// ---------------------------------------------------------------------------
// Signature validators
// ---------------------------------------------------------------------------

/// Validates that the caller can record a settlement signature on a
/// `Funded` bound deal.
///
/// Returns the caller's role: `true` if payer, `false` if recipient.
///
/// Allowed when:
/// - The deal exists in `Funded` state. Other statuses (`Created`, `Settled`, `Aborted`,
///   `Disputed`, …) are rejected with `InvalidState` — settlement signatures are a `Funded`-state
///   operation.
/// - Both `payer` and `recipient` are bound. Tip flows (open recipient) reject with
///   `DisputeRequiresBoundRecipient` — same shape as `validate_can_open_dispute`, since both
///   features are bound-deal-only.
/// - The caller is `payer` or `recipient` of the deal.
/// - The deal has not yet expired. After expiry, the expiry sweep (`services::expiry`, applying the
///   deal's expiry policy) takes over and direct signing is no longer accepted; the caller gets
///   `Expired` to make the transition explicit.
///
/// Re-signing while still `Funded` is allowed (latest-wins). Once the
/// signature flips the tally to a terminal state (`Settled`,
/// `Aborted`, `Disputed`), the deal status moves out of `Funded` and
/// the next call hits the `InvalidState` branch.
pub fn validate_can_sign(deal: &Deal, caller: Principal, now_ns: u64) -> Result<bool, EscrowError> {
    if deal.recipient.is_none() || deal.payer.is_none() {
        return Err(EscrowError::DisputeRequiresBoundRecipient);
    }

    match deal.status {
        DealStatus::Funded => {}
        _ => {
            return Err(EscrowError::InvalidState {
                expected: "Funded".to_owned(),
                actual: format!("{:?}", deal.status),
            })
        }
    }

    if deal.expires_at_ns <= now_ns {
        return Err(EscrowError::Expired);
    }
    validate_no_pending_payout(deal)?;

    resolve_caller_role(deal, caller)
}

/// The outcome a deal's payout is under way to, or `None`.
///
/// A payout is under way from the moment its first transfer is sent
/// without an answer the escrow can rely on: it may have landed, so the
/// outcome can no longer change. Once that transfer is known to have
/// landed, `pending_payout` holds the outcome until the second one does.
#[must_use]
pub fn payout_under_way(deal: &Deal) -> Option<DealStatus> {
    if let Some(pending) = &deal.pending_payout {
        return Some(pending.target_status.clone());
    }
    match deal.pending_transfer.as_ref()?.leg {
        TransferLeg::SettlementPayout => Some(DealStatus::Settled),
        TransferLeg::RefundPayout if deal.recipient.is_some() => Some(DealStatus::Aborted),
        TransferLeg::RefundPayout => Some(DealStatus::Refunded),
        _ => None,
    }
}

/// Refuses an action that could change the outcome of a deal whose
/// payout is under way. Such a deal can only finish that payout
/// (`services::deals::finish_pending_payout`, or the same `cancel_deal` /
/// `reject_deal` for a `Created` deal).
pub fn validate_no_pending_payout(deal: &Deal) -> Result<(), EscrowError> {
    match payout_under_way(deal) {
        None => Ok(()),
        Some(target) => Err(EscrowError::InvalidState {
            expected: "no payout in progress".to_owned(),
            actual: format!("payout to {target:?} in progress"),
        }),
    }
}

/// Whether what is left in `deal`'s subaccount belongs to the operator,
/// so `admin_collect_escrow_fees` may move it to the treasury.
///
/// Only the terminal states reached after funding without arbitration
/// qualify: their payout leaves the `escrow_fee` behind on purpose, and
/// the status only changes once every transfer of that payout has
/// landed. An arbitrated deal (`ArbitratedSettled`, `ArbitratedRefunded`)
/// is left out: its payout charges no escrow fee, so what remains is
/// the parties' reserve dust, not operator revenue. `Cancelled` and
/// `Rejected` are left out because the operator takes no fee before
/// funding. `Disputed` and every open state still hold the parties'
/// money. A recorded `pending_payout` is refused too, although no
/// terminal deal carries one today, since it means a party is still
/// owed a transfer. So is a recorded `pending_transfer`: its outcome
/// is judged from the subaccount balance, which the collection would
/// change (`ledger::recorded_transfer_landed`).
#[must_use]
pub fn is_fee_collectable(deal: &Deal) -> bool {
    let concluded = match deal.status {
        DealStatus::Settled | DealStatus::Refunded | DealStatus::Aborted => true,
        DealStatus::Created
        | DealStatus::Funded
        | DealStatus::Disputed
        | DealStatus::ArbitratedSettled
        | DealStatus::ArbitratedRefunded
        | DealStatus::Cancelled
        | DealStatus::Rejected => false,
    };
    concluded && deal.pending_payout.is_none() && deal.pending_transfer.is_none()
}

/// Outcome of tallying a deal's `(payer_signature, recipient_signature)` pair.
///
/// Drives the dispatch in `services::deals::sign` and the expiry
/// path in `services::expiry` (after `apply_expiry_policy`).
/// `Pending` is the only non-terminal branch: it leaves the deal in
/// `Funded`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignatureTally {
    /// Both parties signed `Yes` → settle (release to recipient).
    BothYes,
    /// Both parties signed `No` → abort (refund to payer).
    BothNo,
    /// One `Yes` one `No` → dispute (auto-open arbitration).
    Mixed,
    /// At least one signature is still `Empty` → no decision yet.
    Pending,
}

/// Pure tally function — given the two signatures, returns what
/// should happen. Used directly by `services::deals::sign` and via
/// the [`apply_expiry_policy`] adapter by `services::expiry`.
#[must_use]
pub fn tally_signatures(payer: &Signature, recipient: &Signature) -> SignatureTally {
    use Signature::{Empty, No, Yes};
    match (payer, recipient) {
        (Yes, Yes) => SignatureTally::BothYes,
        (No, No) => SignatureTally::BothNo,
        (Yes, No) | (No, Yes) => SignatureTally::Mixed,
        (Empty, _) | (_, Empty) => SignatureTally::Pending,
    }
}

/// Returns the `(payer_sig, recipient_sig)` pair the expiry sweep
/// tallies on a two-party deal. A signature a party gave stands; only an
/// `Empty` one is filled in, as the deal's [`ExpiryPolicy`] says:
///
/// - `ReleaseToRecipient`: `Empty` counts as `Yes` (silence releases).
/// - `RefundToPayer`: `Empty` counts as `No` (silence never releases).
/// - `OpenDispute`: `Empty` counts as the opposite of the other signature, so one answer against
///   silence is a mixed tally and opens a dispute. Silence on both sides opens one too: it is
///   tallied as the payer saying `No` and the recipient `Yes`, which also makes the payer the
///   dispute's opener of record.
///
/// The result never leaves an `Empty`, so the tally is never `Pending`.
#[must_use]
pub fn apply_expiry_policy(
    policy: ExpiryPolicy,
    payer: &Signature,
    recipient: &Signature,
) -> (Signature, Signature) {
    use Signature::{Empty, No, Yes};
    let opposite = |s: &Signature| match s {
        Yes => No,
        No | Empty => Yes,
    };
    match (policy, payer, recipient) {
        (_, Yes | No, Yes | No) => (payer.clone(), recipient.clone()),
        (ExpiryPolicy::ReleaseToRecipient, _, _) => (
            if *payer == Empty { Yes } else { payer.clone() },
            if *recipient == Empty {
                Yes
            } else {
                recipient.clone()
            },
        ),
        (ExpiryPolicy::RefundToPayer, _, _) => (
            if *payer == Empty { No } else { payer.clone() },
            if *recipient == Empty {
                No
            } else {
                recipient.clone()
            },
        ),
        (ExpiryPolicy::OpenDispute, Empty, Empty) => (No, Yes),
        (ExpiryPolicy::OpenDispute, Empty, other) => (opposite(other), other.clone()),
        (ExpiryPolicy::OpenDispute, other, _) => (other.clone(), opposite(other)),
    }
}

/// Refuses an expiry policy on a tip: a tip carries no signatures, so
/// only `None` (the default) is accepted when there is no bound
/// recipient.
pub fn validate_expiry_policy_choice(
    policy: Option<ExpiryPolicy>,
    has_recipient: bool,
) -> Result<(), EscrowError> {
    if policy.is_some() && !has_recipient {
        return Err(EscrowError::ValidationError(
            "expiry_policy applies only to deals with a bound recipient".to_owned(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use candid::Principal;

    use super::{
        pending_tip_claimer, resolve_parties, validate_caller_deal_limit, validate_can_accept,
        validate_can_cancel, validate_can_consent, validate_can_preview_claim,
        validate_can_reclaim, validate_can_reject, validate_create, validate_metadata,
        MAX_ACTIVE_DEALS_PER_PRINCIPAL, MAX_EXPIRY_WINDOW_NS,
    };
    use crate::{
        api::deals::errors::EscrowError,
        memory::{insert_new_deal, with_deal, with_deals},
        subaccounts::derive_deal_subaccount,
        types::{
            asset::Asset,
            deal::{
                Consent, Deal, DealMetadata, DealStatus, ExpiryPolicy, PendingPayout, Signature,
                TokenSnapshot,
            },
            ledger_types::{Account, PendingTransfer, TransferLeg},
        },
    };

    fn test_principal(id: u8) -> Principal {
        Principal::from_slice(&[id])
    }

    fn make_deal(
        status: DealStatus,
        payer: Option<Principal>,
        recipient: Option<Principal>,
    ) -> Deal {
        Deal {
            id: 1,
            payer,
            recipient,
            asset: Asset::Icrc(test_principal(99)),
            token: TokenSnapshot::default(),
            amount: 1000,
            created_at_ns: 100,
            created_by: payer.or(recipient).unwrap_or(test_principal(1)),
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
            claim_code: Some("test-code-abc".to_owned()),
            payer_consent: if payer.is_some() {
                Consent::Accepted
            } else {
                Consent::Pending
            },
            recipient_consent: if recipient.is_some() {
                Consent::Accepted
            } else {
                Consent::Pending
            },
            metadata: Some(DealMetadata {
                title: None,
                note: None,
            }),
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
        }
    }

    // --- resolve_parties ---

    #[test]
    fn resolve_defaults_caller_to_payer() {
        let caller = test_principal(1);
        let (payer, recipient, pc, rc) = resolve_parties(caller, None, None).unwrap();
        assert_eq!(payer, Some(caller));
        assert_eq!(recipient, None);
        assert_eq!(pc, Consent::Accepted);
        assert_eq!(rc, Consent::Pending);
    }

    #[test]
    fn resolve_caller_is_payer_with_recipient() {
        let caller = test_principal(1);
        let recip = test_principal(2);
        let (payer, recipient, pc, rc) = resolve_parties(caller, None, Some(recip)).unwrap();
        assert_eq!(payer, Some(caller));
        assert_eq!(recipient, Some(recip));
        assert_eq!(pc, Consent::Accepted);
        assert_eq!(rc, Consent::Pending);
    }

    #[test]
    fn resolve_caller_is_recipient_invoice() {
        let caller = test_principal(2);
        let pay = test_principal(1);
        let (payer, recipient, pc, rc) = resolve_parties(caller, Some(pay), None).unwrap();
        assert_eq!(payer, Some(pay));
        assert_eq!(recipient, Some(caller));
        assert_eq!(pc, Consent::Pending);
        assert_eq!(rc, Consent::Accepted);
    }

    #[test]
    fn resolve_caller_is_explicit_recipient() {
        let caller = test_principal(2);
        let (payer, recipient, pc, rc) = resolve_parties(caller, None, Some(caller)).unwrap();
        assert_eq!(payer, None);
        assert_eq!(recipient, Some(caller));
        assert_eq!(pc, Consent::Pending);
        assert_eq!(rc, Consent::Accepted);
    }

    #[test]
    fn resolve_rejects_unrelated_caller() {
        let caller = test_principal(3);
        let result = resolve_parties(caller, Some(test_principal(1)), Some(test_principal(2)));
        assert!(matches!(result, Err(EscrowError::NotAuthorised)));
    }

    // --- create ---

    #[test]
    fn create_rejects_zero_amount() {
        assert!(validate_create(0, 200, 100).is_err());
    }

    #[test]
    fn create_rejects_past_expiry() {
        assert!(validate_create(100, 50, 100).is_err());
    }

    #[test]
    fn create_accepts_valid_input() {
        assert!(validate_create(100, 200, 100).is_ok());
    }

    // (No `validate_can_fund` tests — `fund_deal` was removed in
    // the commit-at-first-action restructure; funding now happens
    // inside `create_deal` and `consent_deal`.)

    // --- accept ---

    #[test]
    fn accept_ok_when_funded_and_not_expired_with_bound_recipient() {
        let payer = test_principal(1);
        let recip = test_principal(2);
        let deal = make_deal(DealStatus::Funded, Some(payer), Some(recip));
        assert!(!validate_can_accept(&deal, recip, 150, None).unwrap());
    }

    #[test]
    fn accept_ok_for_open_deal_with_valid_claim_code() {
        let payer = test_principal(1);
        let claimer = test_principal(2);
        let deal = make_deal(DealStatus::Funded, Some(payer), None);
        assert!(!validate_can_accept(&deal, claimer, 150, Some("test-code-abc")).unwrap());
    }

    #[test]
    fn accept_rejects_open_deal_without_claim_code() {
        let payer = test_principal(1);
        let claimer = test_principal(2);
        let deal = make_deal(DealStatus::Funded, Some(payer), None);
        assert!(matches!(
            validate_can_accept(&deal, claimer, 150, None),
            Err(EscrowError::MissingClaimCode)
        ));
    }

    #[test]
    fn claim_preview_answers_the_parties_without_a_code() {
        let deal = make_deal(DealStatus::Funded, None, None);
        assert!(validate_can_preview_claim(&deal, deal.created_by, None).is_ok());
    }

    #[test]
    fn claim_preview_needs_the_right_code_from_anyone_else() {
        let deal = make_deal(DealStatus::Funded, None, None);
        let stranger = test_principal(77);
        assert_eq!(
            validate_can_preview_claim(&deal, stranger, None),
            Err(EscrowError::MissingClaimCode)
        );
        assert_eq!(
            validate_can_preview_claim(&deal, stranger, Some("wrong")),
            Err(EscrowError::InvalidClaimCode)
        );
        assert!(validate_can_preview_claim(&deal, stranger, Some("test-code-abc")).is_ok());
    }

    #[test]
    fn accept_rejects_open_deal_with_wrong_claim_code() {
        let payer = test_principal(1);
        let claimer = test_principal(2);
        let deal = make_deal(DealStatus::Funded, Some(payer), None);
        assert!(matches!(
            validate_can_accept(&deal, claimer, 150, Some("wrong-code")),
            Err(EscrowError::InvalidClaimCode)
        ));
    }

    /// A tip whose payout to `claimer` was sent and not answered.
    fn tip_with_claim_in_flight(claimer: Principal, leg: TransferLeg) -> Deal {
        let mut deal = make_deal(DealStatus::Funded, Some(test_principal(1)), None);
        deal.pending_transfer = Some(PendingTransfer {
            leg,
            from: None,
            to: Account {
                owner: claimer,
                subaccount: None,
            },
            amount: 900,
            created_at_time: 150,
            deal_balance_before: 1000,
            ledger_fee: None,
        });
        deal
    }

    #[test]
    fn a_tip_payout_in_flight_names_its_claimer() {
        let claimer = test_principal(2);
        let deal = tip_with_claim_in_flight(claimer, TransferLeg::SettlementPayout);
        assert_eq!(pending_tip_claimer(&deal), Some(claimer));
    }

    #[test]
    fn only_a_settlement_payout_of_an_unbound_tip_is_a_claim_in_flight() {
        let claimer = test_principal(2);
        let refund = tip_with_claim_in_flight(claimer, TransferLeg::RefundPayout);
        assert_eq!(pending_tip_claimer(&refund), None);

        let mut bound = tip_with_claim_in_flight(claimer, TransferLeg::SettlementPayout);
        bound.recipient = Some(claimer);
        assert_eq!(pending_tip_claimer(&bound), None);

        let idle = make_deal(DealStatus::Funded, Some(test_principal(1)), None);
        assert_eq!(pending_tip_claimer(&idle), None);
    }

    #[test]
    fn accept_lets_the_claimer_retry_a_tip_whose_payout_is_in_flight() {
        let claimer = test_principal(2);
        let deal = tip_with_claim_in_flight(claimer, TransferLeg::SettlementPayout);
        assert_eq!(
            validate_can_accept(&deal, claimer, 150, Some("test-code-abc")),
            Ok(false)
        );
    }

    #[test]
    fn accept_refuses_another_claimer_while_a_tip_payout_is_in_flight() {
        let claimer = test_principal(2);
        let other = test_principal(3);
        let deal = tip_with_claim_in_flight(claimer, TransferLeg::SettlementPayout);
        assert_eq!(
            validate_can_accept(&deal, other, 150, Some("test-code-abc")),
            Err(EscrowError::RecipientMismatch)
        );
        // Without the code a stranger learns nothing about the claim.
        assert_eq!(
            validate_can_accept(&deal, other, 150, Some("wrong-code")),
            Err(EscrowError::InvalidClaimCode)
        );
    }

    #[test]
    fn accept_rejects_expired() {
        let payer = test_principal(1);
        let recip = test_principal(2);
        let deal = make_deal(DealStatus::Funded, Some(payer), Some(recip));
        assert!(validate_can_accept(&deal, recip, 300, None).is_err());
    }

    #[test]
    fn accept_rejects_wrong_recipient() {
        let payer = test_principal(1);
        let recip = test_principal(2);
        let other = test_principal(3);
        let deal = make_deal(DealStatus::Funded, Some(payer), Some(recip));
        assert!(matches!(
            validate_can_accept(&deal, other, 150, None),
            Err(EscrowError::RecipientMismatch)
        ));
    }

    #[test]
    fn accept_idempotent_when_settled() {
        let payer = test_principal(1);
        let deal = make_deal(DealStatus::Settled, Some(payer), None);
        assert!(validate_can_accept(&deal, payer, 150, None).unwrap());
    }

    #[test]
    fn accept_refuses_a_stranger_on_a_settled_deal() {
        let deal = make_deal(
            DealStatus::Settled,
            Some(test_principal(1)),
            Some(test_principal(2)),
        );
        assert!(validate_can_accept(&deal, test_principal(2), 150, None).unwrap());
        assert!(matches!(
            validate_can_accept(&deal, test_principal(3), 150, None),
            Err(EscrowError::RecipientMismatch)
        ));
    }

    #[test]
    fn accept_rejects_created_deal() {
        let payer = test_principal(1);
        let deal = make_deal(DealStatus::Created, Some(payer), None);
        assert!(matches!(
            validate_can_accept(&deal, payer, 150, None),
            Err(EscrowError::InvalidState { .. })
        ));
    }

    // --- reclaim ---

    #[test]
    fn reclaim_ok_when_funded_and_expired() {
        let payer = test_principal(1);
        let deal = make_deal(DealStatus::Funded, Some(payer), None);
        assert!(!validate_can_reclaim(&deal, payer, 300).unwrap());
    }

    #[test]
    fn reclaim_rejects_before_expiry() {
        let payer = test_principal(1);
        let deal = make_deal(DealStatus::Funded, Some(payer), None);
        assert!(matches!(
            validate_can_reclaim(&deal, payer, 150),
            Err(EscrowError::NotExpired)
        ));
    }

    #[test]
    fn reclaim_rejects_non_payer() {
        let payer = test_principal(1);
        let other = test_principal(2);
        let deal = make_deal(DealStatus::Funded, Some(payer), None);
        assert!(validate_can_reclaim(&deal, other, 300).is_err());
    }

    #[test]
    fn reclaim_idempotent_when_refunded() {
        let payer = test_principal(1);
        let deal = make_deal(DealStatus::Refunded, Some(payer), None);
        assert!(validate_can_reclaim(&deal, payer, 300).unwrap());
    }

    #[test]
    fn reclaim_rejects_settled_deal() {
        let payer = test_principal(1);
        let deal = make_deal(DealStatus::Settled, Some(payer), None);
        assert!(matches!(
            validate_can_reclaim(&deal, payer, 300),
            Err(EscrowError::InvalidState { .. })
        ));
    }

    // --- cancel ---

    #[test]
    fn cancel_ok_when_created() {
        let payer = test_principal(1);
        let deal = make_deal(DealStatus::Created, Some(payer), None);
        assert!(!validate_can_cancel(&deal, payer).unwrap());
    }

    #[test]
    fn cancel_rejects_funded() {
        let payer = test_principal(1);
        let deal = make_deal(DealStatus::Funded, Some(payer), None);
        assert!(validate_can_cancel(&deal, payer).is_err());
    }

    #[test]
    fn cancel_on_a_cancelled_deal_lets_either_party_retry_the_refund() {
        let payer = test_principal(1);
        let recipient = test_principal(2);
        let deal = make_deal(DealStatus::Cancelled, Some(payer), Some(recipient));
        assert_eq!(validate_can_cancel(&deal, payer), Ok(true));
        assert_eq!(validate_can_cancel(&deal, recipient), Ok(true));
    }

    #[test]
    fn cancel_on_a_cancelled_deal_refuses_a_stranger() {
        let payer = test_principal(1);
        let deal = make_deal(DealStatus::Cancelled, Some(payer), Some(test_principal(2)));
        assert_eq!(
            validate_can_cancel(&deal, test_principal(3)),
            Err(EscrowError::NotAuthorised)
        );
    }

    #[test]
    fn cancel_rejects_a_rejected_deal() {
        let payer = test_principal(1);
        let deal = make_deal(DealStatus::Rejected, Some(payer), None);
        assert!(matches!(
            validate_can_cancel(&deal, payer),
            Err(EscrowError::InvalidState { .. })
        ));
    }

    // --- consent ---

    #[test]
    fn consent_ok_for_payer() {
        let payer = test_principal(1);
        let deal = make_deal(DealStatus::Created, Some(payer), None);
        let is_payer = validate_can_consent(&deal, payer, 100).unwrap();
        assert!(is_payer);
    }

    #[test]
    fn consent_ok_for_recipient() {
        let payer = test_principal(1);
        let recip = test_principal(2);
        let deal = make_deal(DealStatus::Created, Some(payer), Some(recip));
        let is_payer = validate_can_consent(&deal, recip, 100).unwrap();
        assert!(!is_payer);
    }

    #[test]
    fn consent_rejects_stranger() {
        let payer = test_principal(1);
        let stranger = test_principal(3);
        let deal = make_deal(DealStatus::Created, Some(payer), None);
        assert!(matches!(
            validate_can_consent(&deal, stranger, 100),
            Err(EscrowError::NotAuthorised)
        ));
    }

    #[test]
    fn consent_rejects_settled_deal() {
        let payer = test_principal(1);
        let deal = make_deal(DealStatus::Settled, Some(payer), None);
        assert!(matches!(
            validate_can_consent(&deal, payer, 100),
            Err(EscrowError::InvalidState { .. })
        ));
    }

    #[test]
    fn consent_rejects_first_consent_on_expired_created_deal() {
        let payer = test_principal(1);
        let recip = test_principal(2);
        let mut deal = make_deal(DealStatus::Created, Some(payer), Some(recip));
        deal.payer_consent = Consent::Accepted;
        deal.recipient_consent = Consent::Pending;
        assert!(matches!(
            validate_can_consent(&deal, recip, 200),
            Err(EscrowError::Expired)
        ));
        assert!(validate_can_consent(&deal, recip, 199).is_ok());
    }

    #[test]
    fn consent_stays_idempotent_for_consented_party_after_expiry() {
        let payer = test_principal(1);
        let recip = test_principal(2);
        let mut deal = make_deal(DealStatus::Created, Some(payer), Some(recip));
        deal.payer_consent = Consent::Accepted;
        assert!(validate_can_consent(&deal, payer, 500).unwrap());
    }

    #[test]
    fn consent_on_funded_deal_ignores_expiry() {
        let payer = test_principal(1);
        let recip = test_principal(2);
        let mut deal = make_deal(DealStatus::Funded, Some(payer), Some(recip));
        deal.payer_consent = Consent::Accepted;
        deal.recipient_consent = Consent::Accepted;
        assert!(!validate_can_consent(&deal, recip, 500).unwrap());
    }

    // --- reject ---

    #[test]
    fn reject_ok_for_created_deal() {
        let payer = test_principal(1);
        let recip = test_principal(2);
        let deal = make_deal(DealStatus::Created, Some(payer), Some(recip));
        let is_payer = validate_can_reject(&deal, recip).unwrap();
        assert!(!is_payer);
    }

    #[test]
    fn reject_not_allowed_on_funded_deal() {
        let payer = test_principal(1);
        let recip = test_principal(2);
        let deal = make_deal(DealStatus::Funded, Some(payer), Some(recip));
        assert!(matches!(
            validate_can_reject(&deal, recip),
            Err(EscrowError::InvalidState { .. })
        ));
    }

    #[test]
    fn reject_idempotent_returns_already_finalised() {
        let payer = test_principal(1);
        let recip = test_principal(2);
        let deal = make_deal(DealStatus::Rejected, Some(payer), Some(recip));
        assert!(matches!(
            validate_can_reject(&deal, recip),
            Err(EscrowError::AlreadyFinalised)
        ));
    }

    #[test]
    fn reject_rejects_stranger() {
        let payer = test_principal(1);
        let stranger = test_principal(3);
        let deal = make_deal(DealStatus::Created, Some(payer), None);
        assert!(matches!(
            validate_can_reject(&deal, stranger),
            Err(EscrowError::NotAuthorised)
        ));
    }

    // --- self-deal ---

    #[test]
    fn resolve_rejects_self_deal() {
        let caller = test_principal(1);
        let result = resolve_parties(caller, Some(caller), Some(caller));
        assert!(matches!(result, Err(EscrowError::SelfDeal)));
    }

    // --- anonymous party ---

    #[test]
    fn resolve_rejects_anonymous_payer() {
        let caller = test_principal(1);
        let result = resolve_parties(caller, Some(Principal::anonymous()), None);
        assert!(matches!(result, Err(EscrowError::AnonymousParty)));
    }

    #[test]
    fn resolve_rejects_anonymous_recipient() {
        let caller = test_principal(1);
        let result = resolve_parties(caller, None, Some(Principal::anonymous()));
        assert!(matches!(result, Err(EscrowError::AnonymousParty)));
    }

    // --- metadata limits ---

    #[test]
    fn metadata_accepts_valid_input() {
        assert!(validate_metadata(Some("Short title"), Some("A note")).is_ok());
    }

    #[test]
    fn metadata_accepts_none() {
        assert!(validate_metadata(None, None).is_ok());
    }

    #[test]
    fn metadata_rejects_long_title() {
        let long_title = "x".repeat(201);
        assert!(matches!(
            validate_metadata(Some(&long_title), None),
            Err(EscrowError::MetadataTooLong { field, max }) if field == "title" && max == 200
        ));
    }

    #[test]
    fn metadata_rejects_long_note() {
        let long_note = "x".repeat(1001);
        assert!(matches!(
            validate_metadata(None, Some(&long_note)),
            Err(EscrowError::MetadataTooLong { field, max }) if field == "note" && max == 1000
        ));
    }

    // --- expiry window ---

    #[test]
    fn create_rejects_expiry_too_far() {
        let now = 100;
        let too_far = now + MAX_EXPIRY_WINDOW_NS + 1;
        assert!(matches!(
            validate_create(100, too_far, now),
            Err(EscrowError::ExpiryTooFar)
        ));
    }

    #[test]
    fn create_accepts_expiry_at_max_window() {
        let now = 100;
        let at_limit = now + MAX_EXPIRY_WINDOW_NS;
        assert!(validate_create(100, at_limit, now).is_ok());
    }

    // --- active deal cap ---

    fn store_active_deal(creator: Principal) {
        insert_new_deal(|deal_id| Deal {
            id: deal_id,
            payer: Some(creator),
            recipient: None,
            asset: Asset::Icrc(test_principal(99)),
            token: TokenSnapshot::default(),
            amount: 1000,
            created_at_ns: 100,
            created_by: creator,
            updated_at_ns: None,
            updated_by: None,
            expires_at_ns: 200,
            status: DealStatus::Created,
            escrow_subaccount: derive_deal_subaccount(deal_id),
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
    }

    #[test]
    fn deal_limit_allows_under_cap() {
        let creator = test_principal(200);
        store_active_deal(creator);
        assert!(validate_caller_deal_limit(creator, MAX_ACTIVE_DEALS_PER_PRINCIPAL).is_ok());
    }

    #[test]
    fn deal_limit_rejects_at_cap() {
        let creator = test_principal(201);
        for _ in 0..MAX_ACTIVE_DEALS_PER_PRINCIPAL {
            store_active_deal(creator);
        }
        assert!(matches!(
            validate_caller_deal_limit(creator, MAX_ACTIVE_DEALS_PER_PRINCIPAL),
            Err(EscrowError::TooManyActiveDeals { max }) if max == MAX_ACTIVE_DEALS_PER_PRINCIPAL
        ));
    }

    #[test]
    fn deal_limit_does_not_count_terminal_deals() {
        let creator = test_principal(202);
        for _ in 0..MAX_ACTIVE_DEALS_PER_PRINCIPAL {
            store_active_deal(creator);
        }
        assert!(validate_caller_deal_limit(creator, MAX_ACTIVE_DEALS_PER_PRINCIPAL).is_err());

        let first_id = with_deals(|deals| {
            deals
                .values()
                .find(|d| d.created_by == creator && d.status == DealStatus::Created)
                .unwrap()
                .id
        });
        with_deal(first_id, |d| d.status = DealStatus::Cancelled);
        assert!(validate_caller_deal_limit(creator, MAX_ACTIVE_DEALS_PER_PRINCIPAL).is_ok());
    }

    #[test]
    fn deal_limit_applies_the_given_max() {
        let creator = test_principal(203);
        for _ in 0..2 {
            store_active_deal(creator);
        }
        assert!(validate_caller_deal_limit(creator, 3).is_ok());
        assert!(matches!(
            validate_caller_deal_limit(creator, 2),
            Err(EscrowError::TooManyActiveDeals { max: 2 })
        ));
    }

    // --- validate_dispute_config ---

    use super::{validate_dispute_config, MAX_DISPUTE_WINDOW_NS};
    use crate::types::dispute::{DisputeConfig, PANEL_SIZE_CEILING};

    fn validation_err_msg(cfg: &DisputeConfig) -> String {
        match validate_dispute_config(cfg).unwrap_err() {
            EscrowError::ValidationError(msg) => msg,
            other => panic!("expected ValidationError, got: {other:?}"),
        }
    }

    #[test]
    fn dispute_config_default_is_valid() {
        assert!(validate_dispute_config(&DisputeConfig::default()).is_ok());
    }

    #[test]
    fn dispute_config_rejects_panel_size_below_3() {
        for size in [0_u32, 1, 2] {
            let cfg = DisputeConfig {
                panel_size: size,
                ..DisputeConfig::default()
            };
            let msg = validation_err_msg(&cfg);
            assert!(
                msg.contains("panel_size") && msg.contains(">= 3"),
                "size={size}, msg={msg}",
            );
        }
    }

    #[test]
    fn dispute_config_rejects_even_panel_size() {
        // panel_size = 4 passes the >= 3 check but fails the odd check.
        let cfg = DisputeConfig {
            panel_size: 4,
            ..DisputeConfig::default()
        };
        let msg = validation_err_msg(&cfg);
        assert!(msg.contains("odd"), "msg={msg}");
    }

    #[test]
    fn dispute_config_accepts_odd_panel_sizes() {
        // For each test value, bump max_panel_size so the
        // panel_size <= max_panel_size invariant doesn't reject the
        // higher cases. The Q6 revisit added the bounds-check.
        for size in [3_u32, 5, 7, 9, PANEL_SIZE_CEILING] {
            let cfg = DisputeConfig {
                panel_size: size,
                min_panel_size: 3,
                max_panel_size: size,
                ..DisputeConfig::default()
            };
            assert!(validate_dispute_config(&cfg).is_ok(), "size={size}");
        }
    }

    #[test]
    fn dispute_config_rejects_zero_windows() {
        let cfg = DisputeConfig {
            evidence_window_ns: 0,
            ..DisputeConfig::default()
        };
        let msg = validation_err_msg(&cfg);
        assert!(msg.contains("evidence_window_ns"), "msg={msg}");

        let cfg = DisputeConfig {
            voting_window_ns: 0,
            ..DisputeConfig::default()
        };
        let msg = validation_err_msg(&cfg);
        assert!(msg.contains("voting_window_ns"), "msg={msg}");
    }

    #[test]
    fn dispute_config_rejects_oversized_windows() {
        let bad = MAX_DISPUTE_WINDOW_NS + 1;
        let cfg = DisputeConfig {
            evidence_window_ns: bad,
            ..DisputeConfig::default()
        };
        let msg = validation_err_msg(&cfg);
        assert!(msg.contains("evidence_window_ns"), "msg={msg}");
        // Error includes the offending value so controller-side
        // debugging doesn't have to guess what was sent.
        assert!(
            msg.contains(&bad.to_string()),
            "expected offending value in msg: {msg}",
        );

        let cfg = DisputeConfig {
            voting_window_ns: bad,
            ..DisputeConfig::default()
        };
        let msg = validation_err_msg(&cfg);
        assert!(msg.contains("voting_window_ns"), "msg={msg}");
        assert!(
            msg.contains(&bad.to_string()),
            "expected offending value in msg: {msg}",
        );
    }

    #[test]
    fn dispute_config_rejects_fee_bps_above_100_pct() {
        let cfg = DisputeConfig {
            arbitration_fee_bps: 10_001,
            ..DisputeConfig::default()
        };
        let msg = validation_err_msg(&cfg);
        assert!(msg.contains("arbitration_fee_bps"), "msg={msg}");
    }

    #[test]
    fn dispute_config_rejects_withdraw_fee_pct_above_100() {
        let cfg = DisputeConfig {
            withdraw_fee_pct: 101,
            ..DisputeConfig::default()
        };
        let msg = validation_err_msg(&cfg);
        assert!(msg.contains("withdraw_fee_pct"), "msg={msg}");
    }

    #[test]
    fn dispute_config_accepts_withdraw_fee_pct_at_boundaries() {
        for pct in [0_u32, 50, 100] {
            let cfg = DisputeConfig {
                withdraw_fee_pct: pct,
                ..DisputeConfig::default()
            };
            assert!(validate_dispute_config(&cfg).is_ok(), "pct={pct}");
        }
    }

    // --- min/max panel_size bounds ---

    #[test]
    fn dispute_config_rejects_min_panel_size_below_3() {
        let cfg = DisputeConfig {
            min_panel_size: 1,
            ..DisputeConfig::default()
        };
        let msg = validation_err_msg(&cfg);
        assert!(msg.contains("min_panel_size"), "msg={msg}");
    }

    #[test]
    fn dispute_config_rejects_even_min_panel_size() {
        let cfg = DisputeConfig {
            min_panel_size: 4,
            // Bump max + default panel_size so the only failing
            // invariant is even-min, not the relative-order one.
            max_panel_size: 11,
            panel_size: 5,
            ..DisputeConfig::default()
        };
        let msg = validation_err_msg(&cfg);
        assert!(
            msg.contains("min_panel_size") && msg.contains("odd"),
            "msg={msg}"
        );
    }

    #[test]
    fn dispute_config_rejects_max_below_min() {
        let cfg = DisputeConfig {
            min_panel_size: 7,
            max_panel_size: 5,
            panel_size: 7,
            ..DisputeConfig::default()
        };
        let msg = validation_err_msg(&cfg);
        assert!(
            msg.contains("max_panel_size") && msg.contains("min_panel_size"),
            "msg={msg}",
        );
    }

    #[test]
    fn dispute_config_rejects_max_panel_size_above_the_ceiling() {
        let cfg = DisputeConfig {
            max_panel_size: PANEL_SIZE_CEILING + 2,
            ..DisputeConfig::default()
        };
        let msg = validation_err_msg(&cfg);
        assert!(
            msg.contains("max_panel_size") && msg.contains(&PANEL_SIZE_CEILING.to_string()),
            "msg={msg}"
        );
    }

    #[test]
    fn dispute_config_rejects_even_max_panel_size() {
        let cfg = DisputeConfig {
            max_panel_size: 10,
            ..DisputeConfig::default()
        };
        let msg = validation_err_msg(&cfg);
        assert!(
            msg.contains("max_panel_size") && msg.contains("odd"),
            "msg={msg}"
        );
    }

    #[test]
    fn dispute_config_rejects_default_panel_size_outside_bounds() {
        // panel_size = 13, but max_panel_size = 11 (default).
        let cfg = DisputeConfig {
            panel_size: 13,
            ..DisputeConfig::default()
        };
        let msg = validation_err_msg(&cfg);
        assert!(msg.contains("must be within"), "msg={msg}");
    }

    // --- validate_panel_size_choice ---

    use super::validate_panel_size_choice;

    #[test]
    fn panel_size_choice_none_is_always_valid() {
        let cfg = DisputeConfig::default();
        assert!(validate_panel_size_choice(None, &cfg).is_ok());
    }

    #[test]
    fn panel_size_choice_accepts_within_bounds_and_odd() {
        let cfg = DisputeConfig::default();
        for n in [3_u32, 5, 7, 9, 11] {
            assert!(validate_panel_size_choice(Some(n), &cfg).is_ok(), "n={n}");
        }
    }

    #[test]
    fn panel_size_choice_rejects_below_min() {
        let cfg = DisputeConfig {
            min_panel_size: 5,
            ..DisputeConfig::default()
        };
        match validate_panel_size_choice(Some(3), &cfg).unwrap_err() {
            EscrowError::PanelSizeOutOfRange { min, max, got } => {
                assert_eq!(min, 5);
                assert_eq!(max, 11);
                assert_eq!(got, 3);
            }
            other => panic!("wrong error: {other:?}"),
        }
    }

    #[test]
    fn panel_size_choice_rejects_above_max() {
        let cfg = DisputeConfig::default();
        // Default max is 11 — pick 13 to land above it.
        match validate_panel_size_choice(Some(13), &cfg).unwrap_err() {
            EscrowError::PanelSizeOutOfRange { min, max, got } => {
                assert_eq!(min, 3);
                assert_eq!(max, 11);
                assert_eq!(got, 13);
            }
            other => panic!("wrong error: {other:?}"),
        }
    }

    #[test]
    fn panel_size_choice_rejects_even_in_range() {
        // 4 is within [3, 11] but even — must be rejected. `got = 4`
        // distinguishes this from out-of-range cases where `got` falls
        // outside `[min, max]`.
        let cfg = DisputeConfig::default();
        match validate_panel_size_choice(Some(4), &cfg).unwrap_err() {
            EscrowError::PanelSizeOutOfRange { min, max, got } => {
                assert_eq!(min, 3);
                assert_eq!(max, 11);
                assert_eq!(got, 4);
            }
            other => panic!("wrong error: {other:?}"),
        }
    }

    // --- validate_min_amount + compute_min_viable_amount ---

    use super::{
        compute_min_viable_amount, compute_min_viable_tip_amount, validate_min_amount,
        validate_min_tip_amount,
    };
    use crate::types::deal::DealFees;

    fn fees(escrow_fee: u128, dispute_reserve_per_party: u128) -> DealFees {
        DealFees {
            escrow_fee,
            dispute_reserve_per_party,
            withdraw_fee_pct: 25,
            ledger_fee_at_create: 10_000,
            creation_fee: 20_000,
        }
    }

    #[test]
    fn min_amount_floor_for_default_panel() {
        // EF=20_000, LF=10_000, DC/2=5_000 (→ DC=10_000), panel=3.
        // happy = 20_000 + 10_000 = 30_000.
        // dispute = 2 * 5_000 + (3 + 1) * 10_000 = 50_000.
        // floor = max(30_000, 50_000) = 50_000.
        let f = fees(20_000, 5_000);
        assert_eq!(compute_min_viable_amount(&f, 10_000, 3), 50_000);
    }

    #[test]
    fn min_amount_floor_scales_with_panel_size() {
        // Larger panel → more outgoing per-arbitrator ledger fees,
        // so the floor must grow. EF=20_000, LF=10_000, DC/2=5_000.
        // panel=11 → dispute = 10_000 + 12 * 10_000 = 130_000.
        let f = fees(20_000, 5_000);
        assert_eq!(compute_min_viable_amount(&f, 10_000, 11), 130_000);
    }

    #[test]
    fn min_amount_floor_takes_happy_path_when_panel_is_cheap() {
        // Tiny DC + tiny panel → happy path dominates.
        // EF=20_000, LF=10_000, DC/2=0, panel=3.
        // happy = 30_000. dispute = 0 + 4*10_000 = 40_000.
        // floor = max(30_000, 40_000) = 40_000. (Still dispute, even
        // with DC=0, because the per-arbitrator fees count.)
        let f = fees(20_000, 0);
        assert_eq!(compute_min_viable_amount(&f, 10_000, 3), 40_000);
    }

    #[test]
    fn min_amount_accepts_just_above_floor() {
        let f = fees(20_000, 5_000);
        assert!(validate_min_amount(50_001, &f, 10_000, 3).is_ok());
    }

    #[test]
    fn min_amount_rejects_at_floor_and_reports_min_acceptable() {
        // floor is rejected (strict inequality); error reports
        // floor + 1 so the caller can retry with the value as-is.
        let f = fees(20_000, 5_000);
        match validate_min_amount(50_000, &f, 10_000, 3).unwrap_err() {
            EscrowError::AmountBelowMinimum { min } => assert_eq!(min, 50_001),
            other => panic!("wrong error: {other:?}"),
        }
    }

    #[test]
    fn min_amount_rejects_below_floor() {
        let f = fees(20_000, 5_000);
        match validate_min_amount(1_000, &f, 10_000, 3).unwrap_err() {
            EscrowError::AmountBelowMinimum { min } => assert_eq!(min, 50_001),
            other => panic!("wrong error: {other:?}"),
        }
    }

    #[test]
    fn min_tip_amount_ignores_the_dispute_floor() {
        // A tip cannot be disputed: only EF + LF = 30_000 counts,
        // whatever the panel size.
        let f = fees(20_000, 0);
        assert_eq!(compute_min_viable_tip_amount(&f, 10_000), 30_000);
        assert!(validate_min_tip_amount(30_001, &f, 10_000).is_ok());
        match validate_min_tip_amount(30_000, &f, 10_000).unwrap_err() {
            EscrowError::AmountBelowMinimum { min } => assert_eq!(min, 30_001),
            other => panic!("wrong error: {other:?}"),
        }
    }

    // --- validate_can_open_dispute ---

    use super::validate_can_open_dispute;

    #[test]
    fn open_dispute_rejects_tip_flow_deal() {
        // Tip flow = recipient is None. Must surface
        // DisputeRequiresBoundRecipient, the first guard in
        // validate_can_open_dispute.
        let payer = test_principal(1);
        let deal = make_deal(DealStatus::Funded, Some(payer), None);
        assert!(matches!(
            validate_can_open_dispute(&deal, payer, 150, false),
            Err(EscrowError::DisputeRequiresBoundRecipient)
        ));
    }

    #[test]
    fn open_dispute_rejects_open_payer_deal() {
        // Payer is None (open-payer / invoice not yet paid) — also
        // rejected by DisputeRequiresBoundRecipient since both parties
        // must be bound to dispute.
        let recip = test_principal(2);
        let deal = make_deal(DealStatus::Funded, None, Some(recip));
        assert!(matches!(
            validate_can_open_dispute(&deal, recip, 150, false),
            Err(EscrowError::DisputeRequiresBoundRecipient)
        ));
    }

    #[test]
    fn open_dispute_rejects_unrelated_caller() {
        let payer = test_principal(1);
        let recip = test_principal(2);
        let stranger = test_principal(3);
        let deal = make_deal(DealStatus::Funded, Some(payer), Some(recip));
        assert!(matches!(
            validate_can_open_dispute(&deal, stranger, 150, false),
            Err(EscrowError::NotAuthorised)
        ));
    }

    #[test]
    fn open_dispute_rejects_created_deal() {
        // Funded gate fires after the bound-parties + caller checks.
        // Created deals are not yet at risk and cannot be disputed.
        let payer = test_principal(1);
        let recip = test_principal(2);
        let deal = make_deal(DealStatus::Created, Some(payer), Some(recip));
        match validate_can_open_dispute(&deal, payer, 150, false) {
            Err(EscrowError::InvalidState { expected, actual }) => {
                assert!(expected.contains("Funded"), "expected: {expected}");
                assert!(actual.contains("Created"), "actual: {actual}");
            }
            other => panic!("wrong response: {other:?}"),
        }
    }

    #[test]
    fn open_dispute_idempotent_on_already_disputed_deal() {
        // Disputed → Ok(true), letting the service layer short-circuit
        // and return the existing dispute view.
        let payer = test_principal(1);
        let recip = test_principal(2);
        let mut deal = make_deal(DealStatus::Disputed, Some(payer), Some(recip));
        deal.dispute = Some(42);
        assert_eq!(
            validate_can_open_dispute(&deal, payer, 150, false),
            Ok(true)
        );
    }

    #[test]
    fn open_dispute_rejects_deal_with_existing_dispute_attachment() {
        // Funded but already has a dispute attached (e.g. the dispute
        // resolved into ArbitratedSettled, leaving the audit-trail link
        // — wait, status would be ArbitratedSettled then, not Funded.
        // The realistic case: someone re-opens before status flips.
        // Either way, the guard rejects DisputeAlreadyExists.
        let payer = test_principal(1);
        let recip = test_principal(2);
        let mut deal = make_deal(DealStatus::Funded, Some(payer), Some(recip));
        deal.dispute = Some(7);
        assert!(matches!(
            validate_can_open_dispute(&deal, payer, 150, false),
            Err(EscrowError::DisputeAlreadyExists)
        ));
    }

    #[test]
    fn open_dispute_rejects_a_deal_with_a_payout_in_progress() {
        let payer = test_principal(1);
        let recip = test_principal(2);
        let mut deal = make_deal(DealStatus::Funded, Some(payer), Some(recip));
        deal.pending_payout = Some(PendingPayout {
            target_status: DealStatus::Settled,
            first_tx: 1,
        });
        assert!(matches!(
            validate_can_open_dispute(&deal, payer, 150, false),
            Err(EscrowError::InvalidState { .. })
        ));
    }

    #[test]
    fn open_dispute_rejects_expired_deal_for_direct_caller() {
        // Direct callers (allow_expired=false) cannot open a dispute
        // after expiry: the expiry sweep, applying the deal's expiry
        // policy, is the canonical post-expiry dispatcher. Without
        // this gate a malicious user could let the deal expire and
        // then "dispute" it to override the policy's outcome (by
        // default, the recipient's auto-settle).
        let payer = test_principal(1);
        let recip = test_principal(2);
        let deal = make_deal(DealStatus::Funded, Some(payer), Some(recip));
        // make_deal sets expires_at_ns = 200. now_ns = 300 → expired.
        assert!(matches!(
            validate_can_open_dispute(&deal, payer, 300, false),
            Err(EscrowError::Expired)
        ));
    }

    #[test]
    fn open_dispute_accepts_expired_deal_when_allow_expired_set() {
        // System-driven path (expiry sweep auto-Mixed dispatch)
        // bypasses the expiry gate. Used by `disputes::open_post_expiry`.
        let payer = test_principal(1);
        let recip = test_principal(2);
        let deal = make_deal(DealStatus::Funded, Some(payer), Some(recip));
        assert_eq!(
            validate_can_open_dispute(&deal, payer, 300, true),
            Ok(false)
        );
    }

    #[test]
    fn open_dispute_accepts_funded_deal_in_window() {
        let payer = test_principal(1);
        let recip = test_principal(2);
        let deal = make_deal(DealStatus::Funded, Some(payer), Some(recip));
        // expires_at_ns = 200 in make_deal; 150 is within the window.
        assert_eq!(
            validate_can_open_dispute(&deal, payer, 150, false),
            Ok(false)
        );
        assert_eq!(
            validate_can_open_dispute(&deal, recip, 150, false),
            Ok(false)
        );
    }

    // --- validate_can_sign + tally helpers ---

    use super::{
        apply_expiry_policy, tally_signatures, validate_can_sign, validate_expiry_policy_choice,
        SignatureTally,
    };

    #[test]
    fn sign_accepts_funded_bound_deal_for_payer_and_recipient() {
        let payer = test_principal(1);
        let recip = test_principal(2);
        let deal = make_deal(DealStatus::Funded, Some(payer), Some(recip));
        // expires_at_ns = 200 in make_deal; 150 is within the window.
        assert_eq!(validate_can_sign(&deal, payer, 150), Ok(true));
        assert_eq!(validate_can_sign(&deal, recip, 150), Ok(false));
    }

    #[test]
    fn sign_rejects_a_deal_with_a_payout_in_progress() {
        let payer = test_principal(1);
        let recip = test_principal(2);
        let mut deal = make_deal(DealStatus::Funded, Some(payer), Some(recip));
        deal.pending_payout = Some(PendingPayout {
            target_status: DealStatus::Aborted,
            first_tx: 1,
        });
        assert!(matches!(
            validate_can_sign(&deal, recip, 150),
            Err(EscrowError::InvalidState { .. })
        ));
    }

    #[test]
    fn sign_rejects_tip_flow_deal() {
        // recipient is None — same DisputeRequiresBoundRecipient
        // shape as validate_can_open_dispute, since both features
        // are bound-deal-only.
        let payer = test_principal(1);
        let deal = make_deal(DealStatus::Funded, Some(payer), None);
        assert!(matches!(
            validate_can_sign(&deal, payer, 150),
            Err(EscrowError::DisputeRequiresBoundRecipient)
        ));
    }

    #[test]
    fn sign_rejects_open_payer_deal() {
        let recip = test_principal(2);
        let deal = make_deal(DealStatus::Funded, None, Some(recip));
        assert!(matches!(
            validate_can_sign(&deal, recip, 150),
            Err(EscrowError::DisputeRequiresBoundRecipient)
        ));
    }

    #[test]
    fn sign_rejects_unrelated_caller() {
        let payer = test_principal(1);
        let recip = test_principal(2);
        let stranger = test_principal(3);
        let deal = make_deal(DealStatus::Funded, Some(payer), Some(recip));
        assert!(matches!(
            validate_can_sign(&deal, stranger, 150),
            Err(EscrowError::NotAuthorised)
        ));
    }

    #[test]
    fn sign_rejects_non_funded_deal() {
        // Created / Settled / Aborted / Disputed are all rejected;
        // signing is a Funded-state operation only.
        let payer = test_principal(1);
        let recip = test_principal(2);
        for status in [
            DealStatus::Created,
            DealStatus::Settled,
            DealStatus::Aborted,
            DealStatus::Disputed,
            DealStatus::Refunded,
            DealStatus::Cancelled,
            DealStatus::Rejected,
            DealStatus::ArbitratedSettled,
            DealStatus::ArbitratedRefunded,
        ] {
            let deal = make_deal(status.clone(), Some(payer), Some(recip));
            match validate_can_sign(&deal, payer, 150) {
                Err(EscrowError::InvalidState { expected, actual }) => {
                    assert_eq!(expected, "Funded");
                    assert_eq!(actual, format!("{status:?}"));
                }
                other => panic!("status={status:?}: wrong response: {other:?}"),
            }
        }
    }

    #[test]
    fn sign_rejects_expired_deal() {
        // After expiry the expiry sweep takes over; direct signs
        // are surfaced as Expired so the caller can route to the
        // expiry sweep / process_expired_deals.
        let payer = test_principal(1);
        let recip = test_principal(2);
        let deal = make_deal(DealStatus::Funded, Some(payer), Some(recip));
        // make_deal sets expires_at_ns = 200; now_ns = 300 → expired.
        assert!(matches!(
            validate_can_sign(&deal, payer, 300),
            Err(EscrowError::Expired)
        ));
    }

    #[test]
    fn tally_pending_when_either_signature_is_empty() {
        assert_eq!(
            tally_signatures(&Signature::Empty, &Signature::Empty),
            SignatureTally::Pending
        );
        assert_eq!(
            tally_signatures(&Signature::Yes, &Signature::Empty),
            SignatureTally::Pending
        );
        assert_eq!(
            tally_signatures(&Signature::Empty, &Signature::No),
            SignatureTally::Pending
        );
    }

    #[test]
    fn tally_branches_on_both_signatures_set() {
        assert_eq!(
            tally_signatures(&Signature::Yes, &Signature::Yes),
            SignatureTally::BothYes
        );
        assert_eq!(
            tally_signatures(&Signature::No, &Signature::No),
            SignatureTally::BothNo
        );
        assert_eq!(
            tally_signatures(&Signature::Yes, &Signature::No),
            SignatureTally::Mixed
        );
        assert_eq!(
            tally_signatures(&Signature::No, &Signature::Yes),
            SignatureTally::Mixed
        );
    }

    #[test]
    fn expiry_default_yes_only_overrides_empty() {
        // Empty sigs flip to Yes; explicit Yes / No are preserved.
        // Per user spec: "the party that has already signed keeps
        // the signed". The default policy (`ReleaseToRecipient`)
        // only fills in the party that did nothing.
        let cases = [
            (
                Signature::Empty,
                Signature::Empty,
                Signature::Yes,
                Signature::Yes,
            ),
            (
                Signature::No,
                Signature::Empty,
                Signature::No,
                Signature::Yes,
            ),
            (
                Signature::Empty,
                Signature::No,
                Signature::Yes,
                Signature::No,
            ),
            (Signature::Yes, Signature::No, Signature::Yes, Signature::No),
            (Signature::No, Signature::No, Signature::No, Signature::No),
            (
                Signature::Yes,
                Signature::Yes,
                Signature::Yes,
                Signature::Yes,
            ),
        ];
        for (p_in, r_in, p_out, r_out) in cases {
            let (p, r) = apply_expiry_policy(ExpiryPolicy::ReleaseToRecipient, &p_in, &r_in);
            assert_eq!(p, p_out, "payer {p_in:?},{r_in:?}");
            assert_eq!(r, r_out, "recipient {p_in:?},{r_in:?}");
        }
    }

    #[test]
    fn expiry_policy_keeps_every_signature_a_party_gave() {
        use Signature::{No, Yes};
        for policy in [
            ExpiryPolicy::ReleaseToRecipient,
            ExpiryPolicy::RefundToPayer,
            ExpiryPolicy::OpenDispute,
        ] {
            for (p, r) in [(Yes, Yes), (Yes, No), (No, Yes), (No, No)] {
                assert_eq!(apply_expiry_policy(policy, &p, &r), (p.clone(), r.clone()));
            }
        }
    }

    #[test]
    fn refund_to_payer_counts_silence_as_no() {
        use Signature::{Empty, No, Yes};
        let policy = ExpiryPolicy::RefundToPayer;
        assert_eq!(apply_expiry_policy(policy, &Empty, &Empty), (No, No));
        assert_eq!(apply_expiry_policy(policy, &Yes, &Empty), (Yes, No));
        assert_eq!(apply_expiry_policy(policy, &Empty, &Yes), (No, Yes));
        assert_eq!(apply_expiry_policy(policy, &No, &Empty), (No, No));
        assert_eq!(
            tally_signatures(&No, &No),
            SignatureTally::BothNo,
            "both silent refunds the payer"
        );
    }

    #[test]
    fn open_dispute_turns_any_silence_into_a_mixed_tally() {
        use Signature::{Empty, No, Yes};
        let policy = ExpiryPolicy::OpenDispute;
        for (p_in, r_in) in [
            (Empty, Empty),
            (Yes, Empty),
            (Empty, Yes),
            (No, Empty),
            (Empty, No),
        ] {
            let (p, r) = apply_expiry_policy(policy, &p_in, &r_in);
            assert_eq!(
                tally_signatures(&p, &r),
                SignatureTally::Mixed,
                "{p_in:?},{r_in:?}"
            );
        }
        assert_eq!(
            apply_expiry_policy(policy, &Empty, &Empty),
            (No, Yes),
            "both silent: the payer is the opener of record"
        );
    }

    #[test]
    fn expiry_policy_is_refused_on_a_tip() {
        assert!(validate_expiry_policy_choice(None, false).is_ok());
        assert!(validate_expiry_policy_choice(Some(ExpiryPolicy::OpenDispute), true).is_ok());
        assert!(matches!(
            validate_expiry_policy_choice(Some(ExpiryPolicy::ReleaseToRecipient), false),
            Err(EscrowError::ValidationError(_))
        ));
    }

    // --- is_fee_collectable ---

    use super::is_fee_collectable;

    #[test]
    fn fee_is_collectable_on_post_funding_terminals_without_arbitration() {
        for status in [
            DealStatus::Settled,
            DealStatus::Refunded,
            DealStatus::Aborted,
        ] {
            let deal = make_deal(status.clone(), Some(test_principal(1)), None);
            assert!(is_fee_collectable(&deal), "{status:?}");
        }
    }

    #[test]
    fn fee_is_not_collectable_while_the_parties_hold_funds_or_before_funding() {
        for status in [
            DealStatus::Created,
            DealStatus::Funded,
            DealStatus::Disputed,
            // An arbitrated payout charges no escrow fee: the rest is reserve dust.
            DealStatus::ArbitratedSettled,
            DealStatus::ArbitratedRefunded,
            DealStatus::Cancelled,
            DealStatus::Rejected,
        ] {
            let deal = make_deal(status.clone(), Some(test_principal(1)), None);
            assert!(!is_fee_collectable(&deal), "{status:?}");
        }
    }

    #[test]
    fn fee_is_not_collectable_with_a_payout_in_progress() {
        let mut deal = make_deal(DealStatus::Settled, Some(test_principal(1)), None);
        deal.pending_payout = Some(PendingPayout {
            target_status: DealStatus::Settled,
            first_tx: 1,
        });
        assert!(!is_fee_collectable(&deal));
    }
}

#[cfg(test)]
mod evidence_count_tests {
    use candid::Principal;

    use super::{validate_evidence_count, MAX_EVIDENCE_PER_SUBMITTER};
    use crate::{
        api::deals::errors::EscrowError,
        types::dispute::{Dispute, DisputePhase, Evidence},
    };

    fn party(id: u8) -> Principal {
        Principal::from_slice(&[id])
    }

    fn dispute_with(submitters: &[Principal]) -> Dispute {
        Dispute {
            id: 1,
            deal_id: 1,
            opened_by: party(1),
            opened_at_ns: 0,
            phase: DisputePhase::Evidence,
            evidence_deadline_ns: 1,
            voting_deadline_ns: 2,
            panel: vec![],
            evidence: submitters
                .iter()
                .map(|s| Evidence {
                    submitter: *s,
                    submitted_at_ns: 0,
                    note: Some("note".to_owned()),
                    artefact_url: None,
                    artefact_sha256: None,
                })
                .collect(),
            arbitration_fee: 0,
            outcome: None,
            payer_withdraw_proposal: None,
            recipient_withdraw_proposal: None,
            unused_reserve_refund_tx: None,
            replaced_arbitrators: vec![],
        }
    }

    #[test]
    fn accepts_evidence_below_the_cap() {
        let max = MAX_EVIDENCE_PER_SUBMITTER as usize;
        let dispute = dispute_with(&vec![party(1); max - 1]);
        assert!(validate_evidence_count(&dispute, party(1)).is_ok());
    }

    #[test]
    fn refuses_evidence_at_the_cap() {
        let max = MAX_EVIDENCE_PER_SUBMITTER as usize;
        let dispute = dispute_with(&vec![party(1); max]);
        assert_eq!(
            validate_evidence_count(&dispute, party(1)),
            Err(EscrowError::TooMuchEvidence {
                max: MAX_EVIDENCE_PER_SUBMITTER
            })
        );
    }

    #[test]
    fn counts_each_submitter_apart() {
        let max = MAX_EVIDENCE_PER_SUBMITTER as usize;
        let dispute = dispute_with(&vec![party(1); max]);
        assert!(validate_evidence_count(&dispute, party(2)).is_ok());
    }
}

#[cfg(test)]
mod allowed_ledger_tests {
    use candid::Principal;

    use super::{validate_allowed_ledger, validate_allowed_ledger_count, MAX_ALLOWED_LEDGERS};
    use crate::api::deals::errors::EscrowError;

    #[test]
    fn allowed_ledgers_may_reach_the_cap_but_not_pass_it() {
        assert!(validate_allowed_ledger_count(MAX_ALLOWED_LEDGERS).is_ok());
        assert!(validate_allowed_ledger_count(MAX_ALLOWED_LEDGERS + 1).is_err());
    }

    fn ledger(id: u8) -> Principal {
        Principal::from_slice(&[id])
    }

    #[test]
    fn accepts_a_listed_ledger() {
        assert!(validate_allowed_ledger(&[ledger(1), ledger(2)], ledger(2)).is_ok());
    }

    #[test]
    fn refuses_an_unlisted_ledger() {
        assert_eq!(
            validate_allowed_ledger(&[ledger(1)], ledger(9)),
            Err(EscrowError::UnsupportedAsset)
        );
    }
}

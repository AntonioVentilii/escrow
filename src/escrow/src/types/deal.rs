use candid::{CandidType, Deserialize, Principal};

use crate::types::{asset::Asset, dispute::DisputeId, ledger_types::PendingTransfer};

pub type DealId = u64;

#[derive(CandidType, Deserialize, Clone, Debug, PartialEq, Eq)]
pub enum DealStatus {
    Created,
    Funded,
    Settled,
    Refunded,
    Cancelled,
    Rejected,
    /// A dispute is open on this deal. Funds remain in the escrow
    /// subaccount until the dispute resolves to `ArbitratedSettled` /
    /// `ArbitratedRefunded`. The expiry sweep (`services::expiry`)
    /// skips deals in this state.
    Disputed,
    /// Dispute panel voted majority CC, OR both parties agreed
    /// out-of-band on a CC outcome: funds released to recipient.
    /// Distinct from `Settled` so callers can tell arbitrated from
    /// unilateral settlement. Terminal.
    ArbitratedSettled,
    /// Dispute panel voted majority IC, OR both parties agreed
    /// out-of-band on an IC outcome. Funds refunded to payer. Distinct
    /// from `Refunded`. Terminal.
    ArbitratedRefunded,
    /// Both parties signed `No` on a `Funded` bound deal: mutual
    /// agreement that the off-chain part of the deal did NOT happen.
    /// Funds returned to the payer using the same fee math as
    /// `Refunded` (`escrow_fee` retained, `ledger_fee` burned per
    /// transfer); the per-party dispute reserves are returned to
    /// each side. Distinct from `Refunded` (expiry-driven) and
    /// `ArbitratedRefunded` (dispute-driven) so the audit trail
    /// records WHY the deal didn't settle. Terminal.
    Aborted,
}

#[derive(CandidType, Deserialize, Clone, Debug, PartialEq, Eq)]
pub enum Consent {
    Pending,
    Accepted,
    Rejected,
}

/// What a missing settlement signature counts as when a two-party deal
/// expires. A signature a party did give always stands; the policy only
/// fills in the one that is missing. Chosen by the creator at
/// `create_deal` time and shown to the counterparty before it consents.
#[derive(CandidType, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ExpiryPolicy {
    /// A missing signature counts as `Yes`: silence releases the funds
    /// to the recipient. Suits deals where the recipient delivers and the
    /// payer has to object in time.
    #[default]
    ReleaseToRecipient,
    /// A missing signature counts as `No`: silence never releases the
    /// funds. Both silent refunds the payer; one `Yes` against silence
    /// opens a dispute.
    RefundToPayer,
    /// A missing signature leaves the decision to a panel: one answer
    /// against silence, or silence on both sides, opens a dispute.
    OpenDispute,
}

/// Per-party feedback signature recorded on a `Funded` bound deal.
/// Drives the settlement tally (see `validation::tally_signatures`).
///
/// - `Empty`: no decision yet. Default for both parties when the deal becomes `Funded`. At expiry,
///   an `Empty` signature is filled in as the deal's [`ExpiryPolicy`] says (by default `Yes`:
///   silence = release).
/// - `Yes`: the party affirms the deal completed correctly off-chain. Both parties on `Yes` →
///   `Settled` (release to recipient).
/// - `No`: the party affirms the deal did NOT complete correctly. Both parties on `No` → `Aborted`
///   (refund to payer). Mixed `Yes`/`No` → auto-`Disputed` (panel arbitration).
///
/// Tip flows (`recipient = None`) never carry signatures: the tip
/// model has no bound counterparty to sign for, and signing endpoints
/// reject tip deals with `DisputeRequiresBoundRecipient`.
#[derive(CandidType, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
pub enum Signature {
    #[default]
    Empty,
    Yes,
    No,
}

#[derive(CandidType, Deserialize, Clone, Debug)]
pub struct DealMetadata {
    pub title: Option<String>,
    pub note: Option<String>,
}

/// The deal token as its ledger described it when the deal was
/// created. A ledger can change its symbol, name, decimals and fee over
/// its life; the snapshot keeps what the parties saw when they agreed.
/// Amounts on the deal are always in the ledger's base units, which
/// stay what the ledger moves whatever these values become. The
/// create-time fee is in `DealFees::ledger_fee_at_create`.
#[derive(CandidType, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct TokenSnapshot {
    pub symbol: String,
    pub name: String,
    pub decimals: u8,
}

/// Per-deal fee snapshot taken at `create_deal` time.
///
/// Every fee the canister will charge against this deal over its
/// lifetime is locked here so that subsequent `update_config` calls
/// cannot retroactively alter the agreed economics. Same pattern as
/// `Deal.panel_size`: the deal terms are a contract at create time.
///
/// `Default` is implemented for test ergonomics: production code
/// always builds a `DealFees` via `services::deals::compute_deal_fees`.
#[derive(CandidType, Deserialize, Clone, Debug, Default, PartialEq, Eq)]
pub struct DealFees {
    /// Escrow service fee in the deal's token. Charged on the terminal
    /// states reached after funding without arbitration (`Settled`,
    /// `Refunded`, `Aborted`): the payout leaves it in the deal
    /// subaccount until `admin_collect_escrow_fees` moves it to the
    /// treasury. Not charged before funding (`Cancelled`, `Rejected`),
    /// nor on an arbitrated outcome (`ArbitratedSettled`,
    /// `ArbitratedRefunded`), where the parties already pay the panel
    /// out of their dispute reserves. Snapshot, in tokens, of
    /// `Config.escrow_fee_multiplier` times the ledger's transfer fee at
    /// `create_deal` time.
    pub escrow_fee: u128,

    /// Per-party dispute reserve. Each party pre-commits this amount
    /// before the deal can be `Funded`. Refunded on happy-path
    /// terminal states (minus one `ledger_fee` per outgoing refund
    /// transfer); consumed by the arbitrator panel on
    /// `Disputed → ArbitratedX`. Half of
    /// `compute_arbitration_fee(amount, DisputeConfig)` at create time,
    /// rounded up. Set to `0` for tip flows, which cannot be
    /// disputed.
    pub dispute_reserve_per_party: u128,

    /// Reduced-fee percentage the arbitrator panel receives when
    /// the parties resolve out-of-band via `withdraw_dispute`.
    /// Snapshot of `DisputeConfig.withdraw_fee_pct` at create time.
    pub withdraw_fee_pct: u32,

    /// Ledger `icrc1_fee` value at create time, in the deal's token.
    ///
    /// Amounts are never computed from it: every transfer asks the ledger
    /// for its fee, which comes out of what a party receives, so if the fee
    /// changes that party absorbs the difference. In a dispute the
    /// prevailing party bears the fees of the panel's transfers too;
    /// `escrow_fee` is unaffected. It says what the parties were shown,
    /// and whether a cancel or a reject sends the recipient's reserve back:
    /// not when the reserve did not cover this fee.
    pub ledger_fee_at_create: u128,

    /// Anti-spam creation fee in the deal's token. Pulled from the
    /// creator at `create_deal` time and routed to the canister's
    /// controller-controlled treasury subaccount
    /// (`subaccounts::treasury_subaccount`). Always forfeited
    /// (never refunded on any terminal) so a creator who spams
    /// deals at counterparties they know will reject still pays
    /// the per-deal stamp. Snapshot, in tokens, of
    /// `Config.creation_fee_multiplier` times the ledger's transfer fee
    /// at create time. Set to `0` for tip flows (no bound counterparty
    /// to spam, so no deterrent needed).
    pub creation_fee: u128,
}

impl DealFees {
    /// The most a dispute on this deal pays its panel: the reserves both
    /// parties deposited. Read from this snapshot, never from the live
    /// `DisputeConfig`: what the parties agreed on cannot change under them.
    #[must_use]
    pub const fn arbitration_fee(&self) -> u128 {
        self.dispute_reserve_per_party.saturating_mul(2)
    }

    /// What a dispute takes out of the deal at most: the arbitration fee,
    /// one ledger fee per seat of the panel and the one of the prevailing
    /// party's payout. `create_deal` and `open_dispute` both ask for more
    /// than this, or a deal could be made whose dispute can never open.
    #[must_use]
    pub fn dispute_costs(&self, ledger_fee: u128, panel_size: u32) -> u128 {
        let transfers = u128::from(panel_size).saturating_add(1);
        self.arbitration_fee()
            .saturating_add(ledger_fee.saturating_mul(transfers))
    }
}

#[derive(CandidType, Deserialize, Clone, Debug)]
pub struct Deal {
    pub id: DealId,
    pub payer: Option<Principal>,
    pub recipient: Option<Principal>,
    /// Settlement asset for this deal. Today always
    /// [`Asset::Icrc`]; future variants extend the canister's
    /// settlement domain without forcing a Candid-breaking field
    /// rename.
    pub asset: Asset,
    /// The token as its ledger described it at `create_deal` time.
    pub token: TokenSnapshot,
    pub amount: u128,
    pub created_at_ns: u64,
    pub created_by: Principal,
    pub updated_at_ns: Option<u64>,
    pub updated_by: Option<Principal>,
    pub expires_at_ns: u64,
    pub status: DealStatus,
    pub escrow_subaccount: Vec<u8>,
    pub funded_at_ns: Option<u64>,
    pub settled_at_ns: Option<u64>,
    pub refunded_at_ns: Option<u64>,
    pub funding_tx: Option<u128>,
    pub payout_tx: Option<u128>,
    pub refund_tx: Option<u128>,
    pub claim_code: Option<String>,
    pub payer_consent: Consent,
    pub recipient_consent: Consent,
    pub metadata: Option<DealMetadata>,
    /// `Some(dispute_id)` while a dispute is open on the deal or after
    /// it has resolved (so the audit trail back to the `Dispute` record
    /// survives terminal status). `None` for deals that never went
    /// into dispute.
    pub dispute: Option<DisputeId>,
    /// Per-deal panel size override, chosen by the deal creator at
    /// `create_deal` time. `Some(n)` locks `n` arbitrators for any
    /// dispute opened on this deal regardless of subsequent
    /// `DisputeConfig.panel_size` changes: the deal terms are a
    /// contract at create time. `None` means "use whatever
    /// `DisputeConfig.panel_size` is current at `open_dispute` time".
    /// Validated against `DisputeConfig::min_panel_size` /
    /// `max_panel_size` at create time via
    /// `validation::validate_panel_size_choice`.
    pub panel_size: Option<u32>,
    /// Fee snapshot taken at `create_deal` time. See [`DealFees`].
    pub fees: DealFees,
    /// Payer's settlement signature. Defaults to [`Signature::Empty`]
    /// at `Funded` time and stays `Empty` until the payer calls
    /// `sign_yes` / `sign_no`. Together with `recipient_signature` it
    /// drives the settlement tally, see [`Signature`] and
    /// `validation::tally_signatures`.
    pub payer_signature: Signature,
    /// Recipient's settlement signature. Mirrors
    /// [`Self::payer_signature`].
    pub recipient_signature: Signature,
    /// A settlement, refund, cancel or reject whose first transfer
    /// landed but whose second did not. While it is set, the deal can
    /// only finish that same payout: a retry skips the transfer already
    /// made, and signing or opening a dispute is refused. A cancel or
    /// reject is finished only by the same call. `None` otherwise.
    pub pending_payout: Option<PendingPayout>,
    /// A transfer of the deal that was sent but whose outcome is not
    /// stored yet, recorded before it goes out so a retry resends the
    /// exact same transaction (`ledger::send_deal_transfer`). Cleared
    /// once the outcome is known. Bookkeeping for the ledger rather
    /// than a change of the deal, so it does not move `updated_at_ns`.
    /// `None` otherwise, and on deals stored before it existed.
    pub pending_transfer: Option<PendingTransfer>,
    /// The creator's create-time deposit on a deal that `create_deal`
    /// itself cancelled (its creation fee failed, or the outcome of
    /// the deposit was uncertain), until it is returned. `cancel_deal`
    /// on the cancelled deal sends the creator at most this much and
    /// clears it. `None` on every other deal: whatever is left in its
    /// subaccount is not known to be the creator's (money anyone sent
    /// to it directly looks the same), so it is never sent to anyone.
    pub unreturned_create_deposit: Option<u128>,
    /// When the expiry sweep first found too few eligible arbitrators
    /// to open this deal's dispute. The deal stays `Funded`, its funds
    /// untouched, and the sweep tries again on every round with the
    /// deal's panel size (its locked `panel_size`, or the canister
    /// default when it has none); the dispute opens as soon as enough
    /// arbitrators are registered, which clears this field. `None`
    /// otherwise.
    pub awaiting_arbitrators_since_ns: Option<u64>,
    /// What a missing signature counts as at expiry. See
    /// [`ExpiryPolicy`]. Always the default for tips, which carry no
    /// signatures.
    pub expiry_policy: ExpiryPolicy,
}

impl DealStatus {
    /// Whether the deal is not concluded yet. `Disputed` is open: the
    /// funds are still in escrow until the dispute resolves.
    #[must_use]
    pub const fn is_open(&self) -> bool {
        match self {
            Self::Created | Self::Funded | Self::Disputed => true,
            Self::Settled
            | Self::Refunded
            | Self::Cancelled
            | Self::Rejected
            | Self::ArbitratedSettled
            | Self::ArbitratedRefunded
            | Self::Aborted => false,
        }
    }
}

/// One of the two sides of a deal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Party {
    Payer,
    Recipient,
}

impl Deal {
    /// The side `principal` is on, or `None` when it is not a party.
    #[must_use]
    pub fn party(&self, principal: Principal) -> Option<Party> {
        if self.payer == Some(principal) {
            Some(Party::Payer)
        } else if self.recipient == Some(principal) {
            Some(Party::Recipient)
        } else {
            None
        }
    }

    /// Whether `principal` may read the whole deal as its creator or a
    /// party.
    #[must_use]
    pub fn is_participant(&self, principal: Principal) -> bool {
        self.created_by == principal || self.party(principal).is_some()
    }

    #[must_use]
    pub const fn consent_of(&self, party: Party) -> &Consent {
        match party {
            Party::Payer => &self.payer_consent,
            Party::Recipient => &self.recipient_consent,
        }
    }

    pub const fn consent_of_mut(&mut self, party: Party) -> &mut Consent {
        match party {
            Party::Payer => &mut self.payer_consent,
            Party::Recipient => &mut self.recipient_consent,
        }
    }

    #[must_use]
    pub const fn signature_of(&self, party: Party) -> &Signature {
        match party {
            Party::Payer => &self.payer_signature,
            Party::Recipient => &self.recipient_signature,
        }
    }

    pub const fn signature_of_mut(&mut self, party: Party) -> &mut Signature {
        match party {
            Party::Payer => &mut self.payer_signature,
            Party::Recipient => &mut self.recipient_signature,
        }
    }

    /// How the deal counts for the reliability of `principal`:
    /// `Some(true)` in its favour, `Some(false)` against it, `None` not
    /// at all. `withdrawn` says whether the deal's dispute was withdrawn
    /// by both parties.
    ///
    /// - Deals where `principal` is neither payer nor recipient, and deals not concluded yet
    ///   (`Created`, `Funded`, `Disputed`), do not count.
    /// - `Settled`, `Refunded` and `Aborted` end with both parties' agreement or without any
    ///   objection: in favour of both.
    /// - An arbitrated outcome decided by the panel is in favour of the party that prevailed and
    ///   against the one that lost: `ArbitratedSettled` means the recipient prevailed,
    ///   `ArbitratedRefunded` the payer.
    /// - A withdrawn dispute also ends in `ArbitratedSettled` or `ArbitratedRefunded`, but both
    ///   parties agreed on that outcome, as they do for `Settled` or `Aborted`: in favour of both.
    /// - `Rejected` by the counterparty counts against the creator only: the party that declined an
    ///   invitation did nothing wrong. A creator rejecting its own deal and `Cancelled` do not
    ///   count.
    #[must_use]
    pub fn reliability_vote(&self, principal: Principal, withdrawn: bool) -> Option<bool> {
        let party = self.party(principal)?;
        match self.status {
            DealStatus::Settled | DealStatus::Refunded | DealStatus::Aborted => Some(true),
            DealStatus::ArbitratedSettled => Some(withdrawn || party == Party::Recipient),
            DealStatus::ArbitratedRefunded => Some(withdrawn || party == Party::Payer),
            DealStatus::Rejected => (self.created_by == principal
                && self.updated_by.is_some_and(|by| by != principal))
            .then_some(false),
            DealStatus::Created
            | DealStatus::Funded
            | DealStatus::Disputed
            | DealStatus::Cancelled => None,
        }
    }

    /// Whether how the deal counts for reliability depends on its
    /// dispute having been withdrawn.
    #[must_use]
    pub const fn reliability_depends_on_withdrawal(&self) -> bool {
        matches!(
            self.status,
            DealStatus::ArbitratedSettled | DealStatus::ArbitratedRefunded
        )
    }
}

/// A principal's concluded deals, kept up to date by `memory` at every
/// write of a deal or of its dispute (see [`Deal::reliability_vote`]).
#[derive(CandidType, Deserialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReliabilityCounts {
    /// Concluded deals that count in the principal's favour.
    pub positive: u32,
    /// Concluded deals that count for the principal, in its favour or
    /// against it.
    pub concluded: u32,
}

/// The first half of a two-transfer payout, recorded before the
/// second transfer so a retry can finish it without paying twice.
#[derive(CandidType, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct PendingPayout {
    /// The status the payout ends in: `Settled`, `Refunded` or
    /// `Aborted` on a `Funded` deal, `Cancelled` or `Rejected` on a
    /// `Created` one.
    pub target_status: DealStatus,
    /// Ledger block index of the first transfer: the recipient's
    /// payout for a settlement, the payer's refund otherwise (on a
    /// cancel or reject, the return of the payer's deposit).
    pub first_tx: u128,
}

#[cfg(test)]
impl Deal {
    /// A deal for unit tests, just created by its payer: principal `[1]`
    /// pays, `[2]` receives. A test writes only the fields it is about and
    /// takes the rest from here.
    #[must_use]
    pub fn sample() -> Self {
        let payer = Principal::from_slice(&[1]);
        Self {
            id: 1,
            payer: Some(payer),
            recipient: Some(Principal::from_slice(&[2])),
            asset: Asset::Icrc(Principal::from_slice(&[99])),
            token: TokenSnapshot::default(),
            amount: 1_000_000,
            created_at_ns: 100,
            created_by: payer,
            updated_at_ns: None,
            updated_by: None,
            expires_at_ns: 10_000,
            status: DealStatus::Created,
            escrow_subaccount: vec![0; 32],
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
        }
    }
}

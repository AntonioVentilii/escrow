use candid::{CandidType, Deserialize};

use crate::types::{
    deal::DealId,
    dispute::{DisputeId, DisputePhase, Vote},
};

/// Arguments for `open_dispute`.
///
/// Caller must be `payer` or `recipient` of a `Funded` deal with both
/// parties bound (tip flows are not disputable). The deal transitions
/// `Funded → Disputed`.
#[derive(CandidType, Deserialize, Clone, Debug)]
pub struct OpenDisputeArgs {
    /// Identifier of the deal to dispute.
    pub deal_id: DealId,
}

/// Arguments for `submit_evidence`.
///
/// At least one of `note` / `(artefact_url + artefact_sha256)`
/// must be present; URL and hash are paired (one without the other is
/// rejected); `note` <= 4 KiB; `artefact_url` <= 2 KiB;
/// `artefact_sha256` exactly 32 bytes when set.
#[derive(CandidType, Deserialize, Clone, Debug)]
pub struct SubmitEvidenceArgs {
    /// Identifier of the dispute receiving the evidence.
    pub dispute_id: DisputeId,
    /// Free-form note (max 4 KiB).
    pub note: Option<String>,
    /// Off-canister artefact URL (max 2 KiB).
    pub artefact_url: Option<String>,
    /// SHA-256 of the off-canister artefact. Always exactly 32 bytes
    /// when `Some`.
    pub artefact_sha256: Option<Vec<u8>>,
}

/// Arguments for `cast_vote`.
///
/// Caller must be on the dispute's panel and currently `Active`.
/// Allowed only during the open voting window
/// (`evidence_deadline_ns <= now_ns < voting_deadline_ns`). Latest-wins:
/// calling repeatedly during the window updates the recorded vote.
#[derive(CandidType, Deserialize, Clone, Debug)]
pub struct CastVoteArgs {
    pub dispute_id: DisputeId,
    pub vote: Vote,
}

/// Arguments for `finalize_dispute`.
///
/// Caller must be a party of the deal or an arbitrator on the panel
/// (else `NotAuthorised`). Idempotent: calling again after successful
/// resolution returns the resolved view. Before `voting_deadline_ns`
/// it returns `InvalidDisputePhase`, unless the parties already agreed
/// through `withdraw_dispute` and the payouts failed: then it finishes
/// them, whatever the deadline.
#[derive(CandidType, Deserialize, Clone, Debug)]
pub struct FinalizeDisputeArgs {
    pub dispute_id: DisputeId,
}

/// Arguments for `withdraw_dispute`: out-of-band settlement during
/// the Evidence phase.
///
/// Caller must be `payer` or `recipient` of the parent deal. Allowed
/// during the `Evidence` phase only. `proposal: Some(_)` records the
/// caller's proposed outcome (latest-wins overwrite); `None` retracts.
/// `Some(Abstain)` is rejected. Resolution fires when both party
/// fields are `Some` and equal.
#[derive(CandidType, Deserialize, Clone, Debug)]
pub struct WithdrawDisputeArgs {
    pub dispute_id: DisputeId,
    pub proposal: Option<Vote>,
}

/// Pagination + filter arguments for `list_my_disputes`.
#[derive(CandidType, Deserialize, Clone, Debug, Default)]
pub struct ListMyDisputesArgs {
    /// Number of disputes to skip (0-based). Defaults to `0`.
    pub offset: Option<u64>,
    /// Maximum number of disputes to return. Defaults to `50`, capped
    /// at `100`. A page of disputes full of evidence ends earlier, to fit
    /// in one reply: the next one starts at `offset` plus what came back,
    /// and the list ends with an empty page.
    pub limit: Option<u64>,
    /// Filter by the stored phase. `None` returns disputes in all phases.
    /// A dispute that is open for voting is still `Evidence` until the
    /// first vote (see `DisputePhase`).
    pub phase: Option<DisputePhase>,
}

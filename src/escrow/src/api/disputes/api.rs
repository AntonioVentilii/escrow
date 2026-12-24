use ic_cdk::api::{msg_caller, time};
use ic_cdk_macros::{query, update};

use super::{
    params::{
        CastVoteArgs, FinalizeDisputeArgs, ListMyDisputesArgs, OpenDisputeArgs, SubmitEvidenceArgs,
        WithdrawDisputeArgs,
    },
    results::{
        CastVoteResult, DisputeView, FinalizeDisputeResult, GetDisputeResult,
        GetPublicDisputeResult, OpenDisputeResult, SubmitEvidenceResult, WithdrawDisputeResult,
    },
};
use crate::{
    api::Page,
    guards::caller_is_not_anonymous,
    services,
    types::dispute::{DisputeId, DisputeOpening},
};

// ---------------------------------------------------------------------------
// Update methods
// ---------------------------------------------------------------------------

/// Opens a new dispute on a `Funded` deal. Caller must be `payer` or
/// `recipient`. Funds remain in the escrow subaccount; the deal
/// transitions `Funded → Disputed`. The expiry sweep skips
/// `Disputed` deals.
#[update(guard = "caller_is_not_anonymous")]
pub async fn open_dispute(OpenDisputeArgs { deal_id }: OpenDisputeArgs) -> OpenDisputeResult {
    services::disputes::open(msg_caller(), deal_id, time(), DisputeOpening::ByParty)
        .await
        .into()
}

/// Submits a piece of evidence on a dispute. Caller must be a party
/// of the parent deal or an arbitrator on the panel. Allowed during
/// the `Evidence` phase only.
#[update(guard = "caller_is_not_anonymous")]
#[must_use]
pub fn submit_evidence(
    SubmitEvidenceArgs {
        dispute_id,
        note,
        artefact_url,
        artefact_sha256,
    }: SubmitEvidenceArgs,
) -> SubmitEvidenceResult {
    services::disputes::submit_evidence(
        msg_caller(),
        dispute_id,
        note,
        artefact_url,
        artefact_sha256,
        time(),
    )
    .into()
}

/// Casts a vote on a dispute. Caller must be on the panel and
/// currently `Active`. Allowed only during the open voting window
/// (`evidence_deadline_ns <= now < voting_deadline_ns`). Latest-wins
/// semantics: calling repeatedly during the window updates the vote.
#[update(guard = "caller_is_not_anonymous")]
#[must_use]
pub fn cast_vote(CastVoteArgs { dispute_id, vote }: CastVoteArgs) -> CastVoteResult {
    services::disputes::cast_vote(msg_caller(), dispute_id, vote, time()).into()
}

/// Force-finalises a dispute past its `voting_deadline_ns`. Only a
/// party of the deal or an arbitrator on the panel may call it (else
/// `NotAuthorised`); the housekeeping sweep finalizes every due
/// dispute anyway. Without a majority the call succeeds and the
/// dispute stays open: a new voting round starts, with new arbitrators
/// in the seats that did not vote while there are any left to draw. Read
/// `phase` in the reply.
/// Idempotent: replays after a successful
/// finalize return the resolved view; an agreed withdrawal whose
/// payouts failed is finished whatever the deadline; partial replays (some
/// arbitrator transfers succeeded, others trapped) skip already-paid
/// panel members. Triggers tally + outcome propagation + ledger
/// transfers + arbitrator score updates.
#[update(guard = "caller_is_not_anonymous")]
pub async fn finalize_dispute(
    FinalizeDisputeArgs { dispute_id }: FinalizeDisputeArgs,
) -> FinalizeDisputeResult {
    services::disputes::finalize(msg_caller(), dispute_id, time())
        .await
        .into()
}

/// Out-of-band settlement during the Evidence phase. Caller must be
/// `payer` or `recipient`. Records the caller's proposed outcome (or
/// retracts on `proposal: None`); when both parties have proposed the
/// same outcome, the dispute resolves with
/// `DisputeOutcome::Withdrawn { agreed }`, the deal moves to
/// `ArbitratedSettled` / `ArbitratedRefunded`, and arbitrators receive
/// a reduced fee (`withdraw_fee_pct` in the deal's `fees`, fixed when the
/// deal was created). When a payout of
/// that agreement fails, calling again finishes it, also after the
/// Evidence phase.
#[update(guard = "caller_is_not_anonymous")]
pub async fn withdraw_dispute(
    WithdrawDisputeArgs {
        dispute_id,
        proposal,
    }: WithdrawDisputeArgs,
) -> WithdrawDisputeResult {
    services::disputes::withdraw(msg_caller(), dispute_id, proposal, time())
        .await
        .into()
}

// ---------------------------------------------------------------------------
// Query methods
// ---------------------------------------------------------------------------

/// Returns the full dispute view. Caller must be a party of the parent
/// deal or an arbitrator on the panel. Until the dispute is `Resolved`
/// an arbitrator sees only their own vote and a party sees none; every
/// endpoint that returns a `DisputeView` follows the same rule.
#[query(guard = "caller_is_not_anonymous")]
#[must_use]
pub fn get_dispute(dispute_id: DisputeId) -> GetDisputeResult {
    services::disputes::get(msg_caller(), dispute_id).into()
}

/// Returns a reduced public view of a dispute (no party / panel
/// principals, no evidence URLs). Any non-anonymous caller may query.
#[query(guard = "caller_is_not_anonymous")]
#[must_use]
pub fn get_public_dispute(dispute_id: DisputeId) -> GetPublicDisputeResult {
    services::disputes::get_public(dispute_id).into()
}

/// Lists disputes the caller is involved with (party of the parent
/// deal or arbitrator on the panel), newest first.
#[query(guard = "caller_is_not_anonymous")]
#[must_use]
pub fn list_my_disputes(
    ListMyDisputesArgs {
        offset,
        limit,
        phase,
    }: ListMyDisputesArgs,
) -> Vec<DisputeView> {
    services::disputes::list_for_caller(msg_caller(), phase.as_ref(), Page::new(offset, limit))
}

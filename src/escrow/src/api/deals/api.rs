use ic_cdk::api::{msg_caller, time};
use ic_cdk_macros::{query, update};

use super::{
    params::{
        AcceptDealArgs, CancelDealArgs, ConsentDealArgs, CreateDealArgs, FundDealArgs,
        ListMyDealsArgs, ReclaimDealArgs, RejectDealArgs,
    },
    results::{
        AcceptDealResult, CancelDealResult, ConsentDealResult, CreateDealResult, DealView,
        GetClaimableDealResult, GetDealResult, GetEscrowAccountResult, ProcessExpiredDealsResult,
        ReclaimDealResult, RejectDealResult, SignDealResult,
    },
};
use crate::{
    api::Page,
    guards::caller_is_not_anonymous,
    services,
    types::deal::{DealId, Signature},
};

// ---------------------------------------------------------------------------
// Update methods
// ---------------------------------------------------------------------------

/// Creates a new escrow deal.
///
/// The caller is automatically assigned as one of the parties based on the
/// supplied `payer` and `recipient` fields. Their consent is set to `Accepted`;
/// the counterparty's consent starts as `Pending`.
///
/// A cryptographically random claim code is generated and returned in the
/// `DealView`. This code must be included in QR / share links so that an
/// unbound recipient can later claim the deal.
///
/// The creator's deposit is pulled via ICRC-2 inside this call, then the
/// creation fee of a bound deal. An error says which one failed:
///
/// - the deposit: `DisputeReserveRequired` for a bound deal, the ledger's own `TransferFailed` /
///   `LedgerError` for a tip (which has no reserve). When the ledger refused it, no deal is stored.
///   When its answer is not known, the deposit may have been taken: the deal is kept as
///   `Cancelled`, and `cancel_deal` returns what it holds.
/// - the creation fee: `CreationFeeRequired`. The deposit is sent back and the deal is kept as
///   `Cancelled`; if that return fails too, `cancel_deal` sends it again.
///
/// `list_my_deals` shows a deal kept this way.
#[update(guard = "caller_is_not_anonymous")]
#[must_use]
pub async fn create_deal(args: CreateDealArgs) -> CreateDealResult {
    services::deals::create(msg_caller(), args, time())
        .await
        .into()
}

/// Claims a tip, or signs a bound deal as its recipient.
///
/// - A tip (no bound recipient) needs its `claim_code`. The tokens are released to the caller, who
///   becomes the recipient, and the deal goes from `Funded` to `Settled`.
/// - On a bound deal this is the recipient's [`sign_yes`]: the tokens are released only when the
///   payer signed `Yes` too, and if the payer signed `No` a dispute is opened, with the errors
///   [`sign_yes`] can give.
///
/// Called by a party while a payout of the deal is under way, it finishes
/// that payout. On a settled deal it returns the deal to its parties and
/// `RecipientMismatch` to anyone else.
#[update(guard = "caller_is_not_anonymous")]
pub async fn accept_deal(
    AcceptDealArgs {
        deal_id,
        claim_code,
    }: AcceptDealArgs,
) -> AcceptDealResult {
    services::deals::accept(msg_caller(), deal_id, time(), claim_code)
        .await
        .into()
}

/// Resolves an expired `Funded` deal on the payer's request.
///
/// Only the payer can call it, and only after `expires_at_ns`. A tip is
/// refunded to the payer (`Refunded`). A bound deal ends as the expiry sweep
/// would end it: its `expiry_policy` fills in each missing signature (`Yes`
/// under the default `ReleaseToRecipient`), then both `Yes` settles to the
/// recipient, both `No` refunds the payer (`Aborted`), and a mixed tally opens
/// a dispute. With too few eligible arbitrators the deal stays `Funded` and
/// the sweep tries again on every round (`awaiting_arbitrators_since_ns`).
///
/// A payout that already started comes first, whatever the expiry or the
/// signatures say: it is finished as recorded, before expiry too, and either
/// party may ask for it. A tip whose claim was sent but not answered is
/// therefore paid to its claimer, not refunded.
#[update(guard = "caller_is_not_anonymous")]
pub async fn reclaim_deal(ReclaimDealArgs { deal_id }: ReclaimDealArgs) -> ReclaimDealResult {
    services::deals::reclaim(msg_caller(), deal_id, time())
        .await
        .into()
}

/// Cancels a deal that has not yet been funded.
///
/// Either party may cancel. The deal transitions from `Created` to
/// `Cancelled`, and each deposit goes back to the party that made it,
/// minus one ledger fee. A recipient's reserve that did not cover a ledger
/// fee when the deal was created stays in the deal's subaccount. No `escrow_fee` is charged; the
/// `creation_fee` stays in the treasury. Calling it again on a cancelled deal returns the
/// creator's deposit when `create_deal` cancelled the deal and could not
/// refund it. Funded deals cannot be cancelled: a tip ends when it is
/// claimed or expires, a bound deal by the parties' signatures, by a dispute
/// or at expiry.
#[update(guard = "caller_is_not_anonymous")]
pub async fn cancel_deal(CancelDealArgs { deal_id }: CancelDealArgs) -> CancelDealResult {
    services::deals::cancel(msg_caller(), deal_id, time())
        .await
        .into()
}

/// Explicitly consents to a deal's terms.
///
/// The caller must be the payer or recipient. When called by the
/// bound counterparty of a `Created` deal, `consent_deal` also
/// performs the ICRC-2 deposit of that party's commit-at-first-action
/// share into the deal subaccount:
///
/// - 3a consenting recipient: pulls `DC/2` (approve at least `DC/2 + ledger_fee`).
/// - 3b consenting payer: pulls `amount + DC/2` (approve at least `amount + DC/2 + ledger_fee`).
///
/// Once both consents are recorded, the deal auto-flips from
/// `Created` to `Funded` in the same call: there is no separate
/// funding step.
#[update(guard = "caller_is_not_anonymous")]
pub async fn consent_deal(ConsentDealArgs { deal_id }: ConsentDealArgs) -> ConsentDealResult {
    services::deals::consent(msg_caller(), deal_id, time())
        .await
        .into()
}

/// Rejects a deal's terms. The deal transitions to `Rejected` (terminal).
///
/// The caller must be the payer or recipient. Their consent is set
/// to `Rejected` and the deal becomes final. Deposits go back as in
/// [`cancel_deal`].
#[update(guard = "caller_is_not_anonymous")]
pub async fn reject_deal(RejectDealArgs { deal_id }: RejectDealArgs) -> RejectDealResult {
    services::deals::reject(msg_caller(), deal_id, time())
        .await
        .into()
}

/// Records the caller's `Yes` settlement signature on a `Funded`
/// bound deal and dispatches the resulting two-party tally:
///
/// - other party also `Yes` → settle (release to recipient).
/// - other party `No` → auto-open a dispute.
/// - other party still `Empty` → no-op; deal stays `Funded` with the new signature recorded.
///
/// Caller must be the bound payer or recipient. Tip flows
/// (`recipient = None`) reject with `DisputeRequiresBoundRecipient`:
/// use `accept_deal` (with the claim code) to claim a tip.
/// While the deal is still `Funded`, re-signing overwrites the
/// previous vote (latest-wins), until both signed the same or a payout
/// was sent: then the outcome stands, the same signature finishes a
/// payout that failed, and the other one is refused with `InvalidState`. A signature is stored also
/// when the dispute it leads to cannot open yet (`InsufficientArbitrators`,
/// `AmountTooSmallForArbitration`): signing again tries once more. At
/// expiry the housekeeping sweep
/// fills in any unsigned party as the deal's `expiry_policy` says
/// (`Yes` under the default `ReleaseToRecipient`); calling `sign_yes`
/// after expiry returns `Expired` to make the transition explicit.
///
/// Paired with [`sign_no`]: split into two endpoints (instead of
/// a single `sign_deal(vote)`) to match the canister's
/// `verb + deal_id` convention used by every other deal-action
/// endpoint, and to make "sign with empty vote" unrepresentable
/// at the Candid boundary.
#[update(guard = "caller_is_not_anonymous")]
pub async fn sign_yes(FundDealArgs { deal_id }: FundDealArgs) -> SignDealResult {
    services::deals::sign(msg_caller(), deal_id, Signature::Yes, time())
        .await
        .into()
}

/// Records the caller's `No` settlement signature on a `Funded`
/// bound deal and dispatches the resulting two-party tally:
///
/// - other party also `No` → abort (refund to payer; new `Aborted` terminal).
/// - other party `Yes` → auto-open a dispute.
/// - other party still `Empty` → no-op; deal stays `Funded` with the new signature recorded.
///
/// Same caller / tip / re-sign / post-expiry semantics as
/// [`sign_yes`].
#[update(guard = "caller_is_not_anonymous")]
pub async fn sign_no(FundDealArgs { deal_id }: FundDealArgs) -> SignDealResult {
    services::deals::sign(msg_caller(), deal_id, Signature::No, time())
        .await
        .into()
}

/// Batch-processes expired `Funded` deals, as the expiry sweep does.
///
/// Scans up to `limit` of them, capped by `MAX_EXPIRED_BATCH` in the expiry
/// service: tips are refunded to the payer, bound deals end as described
/// on [`reclaim_deal`]. Each call starts after the last deal of the previous one,
/// so deals that keep failing do not hold back the rest. Returns the IDs of
/// the deals that were processed.
#[update(guard = "caller_is_not_anonymous")]
pub async fn process_expired_deals(limit: u32) -> ProcessExpiredDealsResult {
    Ok(services::expiry::process_expired(limit).await).into()
}

// ---------------------------------------------------------------------------
// Query methods
// ---------------------------------------------------------------------------

/// Returns the full deal view.
///
/// Only the deal's creator, its payer and recipient, and the arbitrators on
/// the panel of its dispute may query it.
#[query(guard = "caller_is_not_anonymous")]
#[must_use]
pub fn get_deal(deal_id: DealId) -> GetDealResult {
    services::deals::get(msg_caller(), deal_id).into()
}

/// Lists the deals the caller created, pays or receives, newest first, with
/// pagination.
#[query(guard = "caller_is_not_anonymous")]
#[must_use]
pub fn list_my_deals(ListMyDealsArgs { offset, limit }: ListMyDealsArgs) -> Vec<DealView> {
    services::deals::list_for_caller(msg_caller(), Page::new(offset, limit))
}

/// Reduced view for claim/share-link pages: limited info (no payer, no
/// claim code, no internal fields). The deal's creator and parties may
/// read it; anyone else must pass the deal's claim code, which the share
/// link carries, so a not-yet-bound recipient can preview the deal before
/// accepting. Without it: `MissingClaimCode`; a wrong one:
/// `InvalidClaimCode`. `claim_code` is a trailing `opt`, so callers that
/// omit it still decode.
#[query(guard = "caller_is_not_anonymous")]
#[must_use]
pub fn get_claimable_deal(deal_id: DealId, claim_code: Option<String>) -> GetClaimableDealResult {
    let caller = msg_caller();
    match claim_code {
        Some(code) => services::deals::get_claimable(caller, deal_id, Some(&code)),
        None => services::deals::get_claimable(caller, deal_id, None),
    }
    .into()
}

/// Returns the escrow `Account` (canister principal + deal subaccount) for a
/// deal. Only the deal's creator, payer and recipient may query it.
#[query(guard = "caller_is_not_anonymous")]
#[must_use]
pub fn get_escrow_account(deal_id: DealId) -> GetEscrowAccountResult {
    services::deals::get_escrow_account(msg_caller(), deal_id).into()
}

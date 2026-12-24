use core::{cmp::Reverse, fmt::Write};

use candid::Principal;
use ic_cdk::{
    api::{canister_self, time},
    println,
};

use super::{disputes, reliability};
use crate::{
    api::deals::{
        errors::EscrowError,
        params::CreateDealArgs,
        results::{ClaimableDealView, DealView},
    },
    ledger::{self, send_deal_transfer, TransferKey},
    memory::{
        deal_ids_of, get_deal as load_deal, get_dispute, insert_new_deal, lock_deal, remove_deal,
        with_deal, CONFIG,
    },
    subaccounts::{derive_deal_subaccount, treasury_subaccount},
    types::{
        deal::{
            Consent, Deal, DealFees, DealId, DealMetadata, DealStatus, PendingPayout, Signature,
        },
        dispute::DisputeConfig,
        ledger_types::{Account, TransferLeg},
    },
    validation,
};

// ---------------------------------------------------------------------------
// Fee snapshot + accessors
// ---------------------------------------------------------------------------

/// Returns the ICRC ledgers a deal may settle in.
#[must_use]
pub fn load_allowed_ledgers() -> Vec<Principal> {
    CONFIG.with(|c| c.borrow().allowed_ledgers.clone())
}

/// Returns `(escrow_fee, creation_fee)` in tokens for a ledger whose
/// live transfer fee is `ledger_fee`. Called once per `create_deal` to
/// build the per-deal [`DealFees`] snapshot.
#[must_use]
pub fn load_fees_for(ledger_fee: u128) -> (u128, u128) {
    CONFIG.with(|c| c.borrow().fees_for(ledger_fee))
}

/// Computes the per-deal fee snapshot from the current configs +
/// the deal's `amount` + the ledger's live fee. The returned
/// [`DealFees`] is stored verbatim on the new deal so subsequent
/// `update_config` calls cannot retroactively change the agreed
/// economics.
///
/// `dispute_reserve_per_party` = `compute_arbitration_fee(amount,
/// dispute_config).div_ceil(2)`. Ceiling division ensures
/// `2 × dispute_reserve_per_party ≥ full_dispute_cost` even when
/// the full cost is odd, so the panel can always be paid in full
/// at finalize time. The (at-most-one-unit) overage on odd fees
/// stays in the deal subaccount and accrues to the operator.
///
/// Returns the bound-deal snapshot. `create` zeroes the creation
/// fee and the dispute reserve for tips, which have no bound
/// counterparty to spam or to dispute with.
#[must_use]
pub fn compute_deal_fees(
    amount: u128,
    escrow_fee: u128,
    creation_fee: u128,
    dispute_cfg: &DisputeConfig,
    ledger_fee: u128,
) -> DealFees {
    let full_dispute_cost = disputes::compute_arbitration_fee(amount, dispute_cfg);
    DealFees {
        escrow_fee,
        dispute_reserve_per_party: full_dispute_cost.div_ceil(2),
        withdraw_fee_pct: dispute_cfg.withdraw_fee_pct,
        ledger_fee_at_create: ledger_fee,
        creation_fee,
    }
}

// ---------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------

pub async fn create(
    caller: Principal,
    args: CreateDealArgs,
    now: u64,
) -> Result<DealView, EscrowError> {
    validation::validate_create(args.amount, args.expires_at_ns, now)?;
    validation::validate_metadata(args.title.as_deref(), args.note.as_deref())?;
    reliability::validate(caller)?;

    // Per-deal panel_size override — validate against the active
    // DisputeConfig bounds. None is always valid (= "use whatever
    // canister default applies at open_dispute time"); Some(n) must be
    // odd and within [min_panel_size, max_panel_size]. The validated
    // value is locked into the deal record so subsequent
    // DisputeConfig changes can't retroactively alter the agreed
    // dispute terms.
    let dispute_cfg = disputes::load_dispute_config();
    validation::validate_panel_size_choice(args.panel_size, &dispute_cfg)?;

    let (payer, recipient, payer_consent, recipient_consent) =
        validation::resolve_parties(caller, args.payer, args.recipient)?;
    validation::validate_expiry_policy_choice(args.expiry_policy, recipient.is_some())?;

    // Snapshot the token and every fee against the deal at create
    // time, from one `icrc1_metadata` call. The ledger fee is stored
    // for the record and the min-amount check, but every later
    // transfer re-queries it and takes it out of the amount it sends:
    // if the ledger raises its fee after create, the party receiving
    // that transfer gets less, and `escrow_fee` is unaffected. A
    // failure to reach the ledger aborts the create (no stuck deals).
    let token_ledger = args.asset.as_icrc()?;
    validation::validate_allowed_ledger(&load_allowed_ledgers(), token_ledger)?;
    let ledger::TokenMetadata {
        token,
        fee: ledger_fee,
    } = ledger::token_metadata(token_ledger).await?;
    let (escrow_fee, creation_fee) = load_fees_for(ledger_fee);
    let bound_fees = compute_deal_fees(
        args.amount,
        escrow_fee,
        creation_fee,
        &dispute_cfg,
        ledger_fee,
    );
    // A tip has no bound counterparty after party resolution: nobody
    // to spam with invitations and nobody to dispute with, so it
    // carries neither the creation fee nor a dispute reserve.
    let fees = if recipient.is_some() {
        bound_fees
    } else {
        DealFees {
            creation_fee: 0,
            dispute_reserve_per_party: 0,
            ..bound_fees
        }
    };
    // A bound deal must survive a dispute with the panel size that
    // will actually be in effect: the deal's locked override if
    // `Some(_)`, otherwise the current canister default. A tip cannot
    // be disputed, so only its happy path counts.
    if recipient.is_some() {
        let effective_panel_size = args.panel_size.unwrap_or(dispute_cfg.panel_size);
        validation::validate_min_amount(args.amount, &fees, ledger_fee, effective_panel_size)?;
    } else {
        validation::validate_min_tip_amount(args.amount, &fees, ledger_fee)?;
    }

    let claim_code = generate_claim_code().await?;

    // Checked again after the last await, so the check and the insert
    // below run in one message: two concurrent creates by the same
    // caller both passed the first check while the other was waiting
    // on the ledger or `raw_rand`, and only one may take the last slot.
    reliability::validate(caller)?;

    let metadata = if args.title.is_some() || args.note.is_some() {
        Some(DealMetadata {
            title: args.title,
            note: args.note,
        })
    } else {
        None
    };

    let asset_for_deal = args.asset.clone();
    let deal = insert_new_deal(|deal_id| Deal {
        id: deal_id,
        payer,
        recipient,
        asset: asset_for_deal,
        token,
        amount: args.amount,
        created_at_ns: now,
        created_by: caller,
        updated_at_ns: None,
        updated_by: None,
        expires_at_ns: args.expires_at_ns,
        status: DealStatus::Created,
        escrow_subaccount: derive_deal_subaccount(deal_id),
        funded_at_ns: None,
        settled_at_ns: None,
        refunded_at_ns: None,
        funding_tx: None,
        payout_tx: None,
        refund_tx: None,
        claim_code: Some(claim_code),
        payer_consent,
        recipient_consent,
        metadata,
        dispute: None,
        panel_size: args.panel_size,
        expiry_policy: args.expiry_policy.unwrap_or_default(),
        fees,
        payer_signature: Signature::Empty,
        recipient_signature: Signature::Empty,
        pending_payout: None,
        pending_transfer: None,
        unreturned_create_deposit: None,
        awaiting_arbitrators_since_ns: None,
    });

    // Commit-at-first-action: the creator deposits everything
    // they're on the hook for as part of `create_deal` itself.
    // Three cases driven by `(payer, recipient)`:
    //
    // - **Tip** (`recipient = None`): payer is the creator and the only future actor. Pulls
    //   `amount` to the deal subaccount; status flips straight to `Funded` (no counterparty to
    //   consent). No `creation_fee` and no dispute reserve (no spam target, nothing to dispute).
    // - **3a payer-creator** (caller is the bound payer): pulls `amount + DC/2` to the deal
    //   subaccount + `creation_fee` to the treasury subaccount. Status stays `Created` until the
    //   recipient consents.
    // - **3b recipient-creator** (caller is the bound recipient and not the payer): pulls `DC/2` to
    //   the deal subaccount + `creation_fee` to the treasury subaccount. Status stays `Created`
    //   until the payer consents.
    //
    // If the ledger refuses the first deposit no money has moved and
    // the deal is removed, so failed calls cannot grow the state. If a later
    // deposit fails the deal is rolled forward to `Cancelled`, with
    // whatever was already in the subaccount refunded to the creator
    // (so a partial-approval failure doesn't strand funds). If that
    // refund fails too, `cancel_deal` on the cancelled deal retries it.
    if let Ok(_lock) = lock_deal(deal.id) {
        execute_create_time_creator_deposit(deal.id, &deal, caller, token_ledger, now).await?;
    }

    load_deal(deal.id)
        .map(|d| DealView::from(&d))
        .ok_or(EscrowError::NotFound)
}

/// Pulls everything the creator is on the hook for into the deal
/// subaccount + treasury subaccount, and (for tips) flips the
/// status to `Funded`. Called exclusively from `create` under the
/// per-deal lock.
///
/// If the ledger refuses the big deposit, no money has moved and the
/// deal is removed from the store (see [`discard_failed_create`]). The `creation_fee` transfer is
/// the LAST step; if it fails after the big deposit succeeded, the deal
/// is rolled forward to `Cancelled`, keeping the record of the money
/// that moved, and the big deposit is refunded back (see
/// [`return_cancelled_deposit`], which `cancel_deal` runs again when
/// this refund fails).
async fn execute_create_time_creator_deposit(
    deal_id: DealId,
    deal: &Deal,
    caller: Principal,
    token_ledger: Principal,
    now: u64,
) -> Result<(), EscrowError> {
    let creator_account = Account {
        owner: caller,
        subaccount: None,
    };
    let escrow_account = Account {
        owner: canister_self(),
        subaccount: Some(deal.escrow_subaccount.clone()),
    };
    let treasury_account = Account {
        owner: canister_self(),
        subaccount: Some(treasury_subaccount()),
    };

    // Decide what the creator deposits + whether the deal flips to Funded.
    let is_tip = deal.recipient.is_none();
    let caller_is_payer = deal.payer == Some(caller);
    let reserve = deal.fees.dispute_reserve_per_party;
    // - tip:   payer pulls `amount` (a tip carries no dispute reserve).
    // - 3a:    payer (creator) pulls `amount + DC/2`.
    // - 3b:    recipient (creator) pulls just `DC/2`.
    let big_pull = if caller_is_payer {
        deal.amount.saturating_add(reserve)
    } else {
        reserve
    };
    let creation_fee = deal.fees.creation_fee;

    // Step 1 — pull the big amount to the deal subaccount. If this
    // fails (likely cause: under-approval), no money has moved, so
    // the deal is removed unless the outcome is uncertain.
    if big_pull > 0 {
        let key = TransferKey::for_deal(deal_id, TransferLeg::CreatorDeposit, time());
        let pull_result = ledger::transfer_from(
            token_ledger,
            creator_account.clone(),
            escrow_account.clone(),
            big_pull,
            key,
        )
        .await;
        if let Err(pull_error) = pull_result {
            discard_failed_create(deal_id, &pull_error, caller, now, big_pull);
            // A tip deposits no reserve, so the reserve-specific
            // variant would misdirect the caller: surface the ledger's
            // own error instead.
            if is_tip {
                return Err(pull_error);
            }
            // Bound deals: a 3a payer not approving the deal amount
            // maps to `DisputeReserveRequired` (legacy variant covering
            // create-time pull failures). 3b recipient already had
            // the same mapping pre-restructure.
            return Err(EscrowError::DisputeReserveRequired);
        }
    }

    // Step 2 — pull creation_fee to the treasury subaccount. Only
    // applies to bound deals (recipient bound). On failure, roll to
    // Cancelled and refund the big deposit, or remove the deal if
    // there was no big deposit.
    if !is_tip && creation_fee > 0 {
        let key = TransferKey::for_deal(deal_id, TransferLeg::CreationFee, time());
        let fee_pull = ledger::transfer_from(
            token_ledger,
            creator_account.clone(),
            treasury_account,
            creation_fee,
            key,
        )
        .await;
        if let Err(fee_error) = fee_pull {
            if big_pull == 0 {
                discard_failed_create(deal_id, &fee_error, caller, now, 0);
                return Err(EscrowError::CreationFeeRequired);
            }
            // Cancelled before the refund, so the deal never stays
            // `Created` without its creation fee, and a refund that
            // fails here stays claimable: `cancel_deal` on the
            // cancelled deal runs the same refund again. The caller
            // gets the error that explains why the create failed; a
            // refund error would hide it, so it only goes to the log.
            cancel_failed_create(deal_id, caller, now, big_pull);
            if let Err(refund_error) = return_cancelled_deposit(deal_id, caller).await {
                println!(
                    "deal {deal_id}: deposit not refunded after the creation fee failed, \
                     cancel_deal returns it: {refund_error:?}"
                );
            }
            return Err(EscrowError::CreationFeeRequired);
        }
    }

    // All deposits succeeded. For tips, flip directly to Funded —
    // no counterparty needs to consent. For bound deals, status
    // stays `Created` until the counterparty consents (which, when
    // it fires, will auto-flip the deal to `Funded`).
    with_deal(deal_id, |d| {
        d.updated_at_ns = Some(now);
        d.updated_by = Some(caller);
        if is_tip && d.status == DealStatus::Created {
            d.status = DealStatus::Funded;
            d.funded_at_ns = Some(now);
        }
    });
    Ok(())
}

/// Undoes a create whose first deposit failed. Only a `TransferFailed`
/// is a definitive "the ledger moved nothing"; any other error (a
/// rejected call, an undecodable reply) leaves open that the transfer
/// went through, so the deal is kept as `Cancelled` to keep its
/// subaccount on record, and the `deposit` it may hold stays
/// claimable by the creator.
fn discard_failed_create(
    deal_id: DealId,
    error: &EscrowError,
    caller: Principal,
    now: u64,
    deposit: u128,
) {
    match error {
        EscrowError::TransferFailed(_) => remove_deal(deal_id),
        _ => cancel_failed_create(deal_id, caller, now, deposit),
    }
}

/// Cancels a deal from inside its own `create_deal` and records the
/// creator's `deposit` the create may have taken, so `cancel_deal` can
/// return it: nobody else can have deposited, since the counterparty
/// cannot consent while the create holds the deal lock.
fn cancel_failed_create(deal_id: DealId, caller: Principal, now: u64, deposit: u128) {
    with_deal(deal_id, |d| {
        d.status = DealStatus::Cancelled;
        d.unreturned_create_deposit = (deposit > 0).then_some(deposit);
        d.updated_at_ns = Some(now);
        d.updated_by = Some(caller);
    });
}

/// Returns the creator's create-time deposit recorded on a deal that
/// `create_deal` cancelled (`Deal::unreturned_create_deposit`), minus
/// one ledger fee, and clears the record. The caller holds the
/// per-deal lock.
///
/// Only the recorded deposit is ever sent, and never more than the
/// subaccount holds. A deal cancelled any other way records nothing,
/// so nothing moves: money left in its subaccount (such as money
/// anyone sent to it directly) cannot be attributed and stays there. A
/// counterparty deposit whose `consent_deal` reply was lost is not in
/// that case: the cancel or reject that ended the deal returned it
/// (see `count_unanswered_deposit`). The retry is idempotent: the refund
/// goes through `send_deal_transfer`, so a retry after a lost reply
/// resends the same recorded transaction, a successful refund clears
/// the record, and an empty subaccount (a deposit that never landed,
/// or a refund that took it all) clears it too, with any record of
/// this leg still waiting.
async fn return_cancelled_deposit(deal_id: DealId, actor: Principal) -> Result<(), EscrowError> {
    let deal = load_deal(deal_id).ok_or(EscrowError::NotFound)?;
    let Some(deposit) = deal.unreturned_create_deposit else {
        return Ok(());
    };
    if deal.status != DealStatus::Cancelled {
        return Ok(());
    }
    let token_ledger = deal.asset.as_icrc()?;
    let deal_account = Account {
        owner: canister_self(),
        subaccount: Some(deal.escrow_subaccount.clone()),
    };
    let balance = ledger::balance_of(token_ledger, deal_account).await?;
    if balance == 0 {
        with_deal(deal_id, |d| {
            d.unreturned_create_deposit = None;
            if d.pending_transfer
                .as_ref()
                .is_some_and(|p| p.leg == TransferLeg::CreatorDepositReturn)
            {
                d.pending_transfer = None;
            }
        });
        return Ok(());
    }
    let ledger_fee = ledger::fee(token_ledger).await?;
    let Some(refund) = create_deposit_refund(deposit, balance, ledger_fee) else {
        return Ok(());
    };
    let refund_tx = send_deal_transfer(
        deal_id,
        TransferLeg::CreatorDepositReturn,
        None,
        Account {
            owner: deal.created_by,
            subaccount: None,
        },
        refund,
    )
    .await?;
    let refunded_at = time();
    with_deal(deal_id, |d| {
        d.unreturned_create_deposit = None;
        d.refund_tx = Some(refund_tx);
        d.refunded_at_ns = Some(refunded_at);
        d.updated_at_ns = Some(refunded_at);
        d.updated_by = Some(actor);
    });
    Ok(())
}

/// What returning the recorded create-time `deposit` sends to the
/// creator: never more than the deposit, even when the subaccount holds
/// more, nor more than it holds, minus the ledger fee.
fn create_deposit_refund(deposit: u128, balance: u128, ledger_fee: u128) -> Option<u128> {
    ledger::amount_after_fee(deposit.min(balance), ledger_fee)
}

pub async fn accept(
    caller: Principal,
    deal_id: DealId,
    now: u64,
    claim_code: Option<String>,
) -> Result<DealView, EscrowError> {
    let deal = load_deal(deal_id).ok_or(EscrowError::NotFound)?;
    // A tip's claimer whose payout is still unanswered retries it here,
    // after expiry too: the claim was made in time.
    if is_party(&deal, caller) || validation::pending_tip_claimer(&deal) == Some(caller) {
        if let Some(finished) = finish_pending_payout(deal_id, caller, now).await {
            return finished;
        }
    }

    let already_done = validation::validate_can_accept(&deal, caller, now, claim_code.as_deref())?;
    if already_done {
        return Ok(DealView::from(&deal));
    }

    // Bound deals route through the two-signature tally: accepting
    // is conceptually the recipient saying "Yes, release to me".
    // The deal only actually settles when the payer has also signed
    // `Yes` (or, at expiry, the deal's expiry policy counts the
    // payer's silence as `Yes`, as the default does); otherwise the
    // signature is recorded and the deal stays `Funded`.
    // `validate_can_accept` already enforced `caller == bound
    // recipient` for bound deals, so the role is fixed.
    //
    // Tip flows (recipient unbound) keep the legacy unilateral
    // claim + settle: the funds release immediately and the caller
    // becomes the recipient once the payout landed (`execute_accept`),
    // so a tip whose payout failed is still a tip on the next claim.
    // Tips have no payer-side signature concept so no tally applies.
    if deal.recipient.is_some() && deal.payer.is_some() {
        return record_signature_and_dispatch(deal_id, caller, false, Signature::Yes, now).await;
    }

    let _lock = lock_deal(deal_id)?;
    execute_accept(deal_id, &deal, caller).await
}

pub async fn reclaim(
    caller: Principal,
    deal_id: DealId,
    now: u64,
) -> Result<DealView, EscrowError> {
    let deal = load_deal(deal_id).ok_or(EscrowError::NotFound)?;
    if is_party(&deal, caller) {
        if let Some(finished) = finish_pending_payout(deal_id, caller, now).await {
            return finished;
        }
    }

    let already_done = validation::validate_can_reclaim(&deal, caller, now)?;
    if already_done {
        return Ok(DealView::from(&deal));
    }

    // Bound deals: route through the expiry dispatcher so a manual
    // `reclaim_deal` after expiry produces the same outcome as the
    // housekeeping sweep would. The deal's expiry policy fills in
    // any `Empty` signature first; under the default
    // `ReleaseToRecipient` (silence = release) the recipient
    // typically wins, NOT the payer, unlike the legacy
    // `reclaim → Refunded` semantics. Without this routing a payer
    // could race the housekeeping sweep and unilaterally refund
    // themselves on a bound deal the policy was about to settle.
    //
    // Under the default policy the dispatch result depends on the
    // signature state (`RefundToPayer` counts `Empty` as `No`
    // instead, `OpenDispute` turns any silence into a dispute; see
    // `validation::apply_expiry_policy`):
    //   - both `Empty` → both auto-`Yes` → settle to recipient.
    //   - one party signed `Yes`, other `Empty` → both effective `Yes` → settle.
    //   - one party signed `No`, other `Empty` → mixed → auto-dispute.
    //   - both signed `No` → abort (refund to payer).
    //   - both signed `Yes` → settle.
    //
    // Tips (recipient unbound) keep the legacy unilateral refund
    // since signatures don't apply to tip flows.
    if deal.recipient.is_some() {
        super::expiry::dispatch_one_expired(deal_id, now).await?;
        return load_deal(deal_id)
            .map(|d| DealView::from(&d))
            .ok_or(EscrowError::NotFound);
    }

    let _lock = lock_deal(deal_id)?;
    execute_reclaim(deal_id, &deal, caller).await
}

pub async fn cancel(caller: Principal, deal_id: DealId, now: u64) -> Result<DealView, EscrowError> {
    let deal = load_deal(deal_id).ok_or(EscrowError::NotFound)?;

    let already_cancelled = validation::validate_can_cancel(&deal, caller)?;

    let _lock = lock_deal(deal_id)?;
    if already_cancelled {
        // A create whose creation fee failed is cancelled with the
        // creator's deposit recorded, and its refund may have failed
        // too: cancelling again is how that deposit comes back.
        return_cancelled_deposit(deal_id, caller).await?;
        return load_deal(deal_id)
            .map(|d| DealView::from(&d))
            .ok_or(EscrowError::NotFound);
    }
    execute_terminate(deal_id, caller, now, DealStatus::Cancelled).await
}

pub async fn consent(
    caller: Principal,
    deal_id: DealId,
    now: u64,
) -> Result<DealView, EscrowError> {
    let deal = load_deal(deal_id).ok_or(EscrowError::NotFound)?;

    let is_payer = validation::validate_can_consent(&deal, caller, now)?;

    // Idempotent short-circuit: caller already consented (and, if
    // they were the counterparty, already deposited their
    // obligation at that earlier consent). Both bound parties end
    // up here when the deal is `Funded` — no further consent work
    // is needed. The check covers the wallet-with-stale-allowance
    // attack vector that previously affected receiver-consent: a
    // generous open allowance could otherwise be drained by
    // accidental (UI retry) or malicious repeated calls, each
    // pulling another deposit.
    let already_consented = if is_payer {
        matches!(deal.payer_consent, Consent::Accepted)
    } else {
        matches!(deal.recipient_consent, Consent::Accepted)
    };
    if already_consented {
        return Ok(DealView::from(&deal));
    }

    // First-time counterparty consent now ALSO pulls their money,
    // per the commit-at-first-action design:
    //
    // - 3a recipient consent: pulls `DC/2` from recipient → deal subaccount.
    // - 3b payer consent: pulls `amount + DC/2` from payer → deal subaccount.
    //
    // Once both consents are `Accepted` the status auto-flips from
    // `Created` to `Funded`, putting the deal in the two-signature
    // tally state.
    let _lock = lock_deal(deal_id)?;
    execute_counterparty_consent(deal_id, &deal, caller, is_payer, now).await
}

pub async fn reject(caller: Principal, deal_id: DealId, now: u64) -> Result<DealView, EscrowError> {
    let deal = load_deal(deal_id).ok_or(EscrowError::NotFound)?;

    let is_payer = validation::validate_can_reject(&deal, caller)?;

    let _lock = lock_deal(deal_id)?;
    execute_terminate_with_reject(deal_id, caller, now, is_payer).await
}

/// Records the caller's settlement signature on a `Funded` bound
/// deal and dispatches the resulting tally:
///
/// - both `Yes` → settle (release to recipient via [`execute_accept`]).
/// - both `No` → abort (refund to payer via [`execute_refund`] with `target_status = Aborted`).
/// - mixed (`Yes` / `No`) → auto-open a dispute via [`disputes::open`].
/// - one signature still `Empty` → no-op; deal stays `Funded` with the new signature recorded.
///
/// The signature itself is set under the per-deal processing lock
/// (so two concurrent `sign` calls on the same deal serialise their
/// writes). Dispatch happens AFTER releasing the lock — each
/// dispatch path re-acquires the lock and either runs an executor
/// directly (settle / abort) or delegates to `disputes::open` (mixed,
/// which manages its own lock). Each path is idempotent if a racing
/// caller already moved the deal to a terminal state. The signature
/// itself is latest-wins while `Funded` — re-signing with a
/// different vote overwrites; once the tally fires the next sign
/// hits `InvalidState`.
///
/// `vote` must be [`Signature::Yes`] or [`Signature::No`]. The
/// public api wrappers (`sign_yes` / `sign_no`) inject the vote, so
/// `Empty` is unreachable from the Candid boundary; passing `Empty`
/// here from internal code would record an `Empty` signature and
/// always tally to `Pending` (no-op).
pub async fn sign(
    caller: Principal,
    deal_id: DealId,
    vote: Signature,
    now: u64,
) -> Result<DealView, EscrowError> {
    let deal = load_deal(deal_id).ok_or(EscrowError::NotFound)?;
    // Signing the same again is how a party retries a payout that failed.
    // One that is under way finishes; another signature is refused below.
    let repeated = (deal.payer == Some(caller) && deal.payer_signature == vote)
        || (deal.recipient == Some(caller) && deal.recipient_signature == vote);
    if repeated {
        if let Some(finished) = finish_pending_payout(deal_id, caller, now).await {
            return finished;
        }
    }
    let is_payer = validation::validate_can_sign(&deal, caller, now)?;
    record_signature_and_dispatch(deal_id, caller, is_payer, vote, now).await
}

/// Sets `caller`'s signature on a `Funded` bound deal under the
/// per-deal lock and dispatches the resulting tally. Shared between
/// `sign` (full new flow) and `accept` (legacy entry that routes
/// to `sign(Yes)` for bound deals). Kept private — the caller is
/// expected to have already validated `validate_can_sign` (or the
/// `accept`-equivalent) so this helper trusts its inputs.
///
/// Lock semantics:
/// - Phase 1 holds the per-deal lock briefly to set the signature atomically with a status re-check
///   (defends against a racing terminal flip between caller validation and write).
/// - Phase 2 dispatches via the existing private executors (`execute_accept`, `execute_refund`)
///   under their own re-acquired locks, or via the public `disputes::open` (Mixed) which acquires
///   its own. Each dispatch path is idempotent if a racing dispatcher already moved the deal to a
///   terminal state.
async fn record_signature_and_dispatch(
    deal_id: DealId,
    caller: Principal,
    is_payer: bool,
    vote: Signature,
    now: u64,
) -> Result<DealView, EscrowError> {
    let lock = lock_deal(deal_id)?;
    let set_result: Result<(), EscrowError> = with_deal(deal_id, |d| {
        if d.status != DealStatus::Funded {
            return Err(EscrowError::InvalidState {
                expected: "Funded".to_owned(),
                actual: format!("{:?}", d.status),
            });
        }
        if is_payer {
            d.payer_signature = vote.clone();
        } else {
            d.recipient_signature = vote.clone();
        }
        d.updated_at_ns = Some(now);
        d.updated_by = Some(caller);
        Ok(())
    })
    .ok_or(EscrowError::NotFound)?;
    drop(lock);
    set_result?;

    let updated = load_deal(deal_id).ok_or(EscrowError::NotFound)?;
    if updated.status != DealStatus::Funded {
        return Ok(DealView::from(&updated));
    }
    match validation::tally_signatures(&updated.payer_signature, &updated.recipient_signature) {
        validation::SignatureTally::BothYes => {
            let recipient = updated.recipient.ok_or(EscrowError::NeitherPartySet)?;
            let _lock = lock_deal(deal_id)?;
            execute_accept(deal_id, &updated, recipient).await
        }
        validation::SignatureTally::BothNo => {
            let _lock = lock_deal(deal_id)?;
            execute_refund(deal_id, &updated, caller, now, DealStatus::Aborted).await
        }
        validation::SignatureTally::Mixed => {
            // Auto-open a dispute. `disputes::open` acquires its own
            // per-deal lock. If opening fails (e.g.
            // `InsufficientArbitrators` / `AmountTooSmallForArbitration`)
            // the signature is still recorded, the deal stays `Funded`,
            // and the caller can retry by signing again or calling
            // `open_dispute` explicitly.
            disputes::open(caller, deal_id, now).await?;
            load_deal(deal_id)
                .map(|d| DealView::from(&d))
                .ok_or(EscrowError::NotFound)
        }
        validation::SignatureTally::Pending => Ok(DealView::from(&updated)),
    }
}

// ---------------------------------------------------------------------------
// Queries
// ---------------------------------------------------------------------------

/// Returns the full deal view. Caller must be a party of the deal, or
/// an arbitrator on the panel of its dispute: the panel needs the
/// amount, title and note to judge, and the public ICRC-7 metadata no
/// longer carries them.
pub fn get(caller: Principal, deal_id: DealId) -> Result<DealView, EscrowError> {
    let deal = load_deal(deal_id).ok_or(EscrowError::NotFound)?;
    if !is_on_dispute_panel(&deal, caller) {
        authorize_deal_participant(&deal, caller)?;
    }
    Ok(DealView::from(&deal))
}

/// Whether `caller` sits on the panel of the deal's dispute. Replaced
/// arbitrators are no longer on it.
fn is_on_dispute_panel(deal: &Deal, caller: Principal) -> bool {
    deal.dispute
        .and_then(get_dispute)
        .is_some_and(|dispute| dispute.panel.iter().any(|m| m.principal == caller))
}

#[must_use]
pub fn list_for_caller(caller: Principal, offset: usize, limit: usize) -> Vec<DealView> {
    let mut matched: Vec<DealView> = deal_ids_of(caller)
        .into_iter()
        .filter_map(load_deal)
        .map(|d| DealView::from(&d))
        .collect();
    matched.sort_by_key(|d| Reverse(d.created_at_ns));
    matched.into_iter().skip(offset).take(limit).collect()
}

/// Reduced view for claim/share-link pages: the deal's creator and
/// parties, or a caller with its claim code (see
/// `validation::validate_can_preview_claim`).
pub fn get_claimable(
    caller: Principal,
    deal_id: DealId,
    claim_code: Option<&str>,
) -> Result<ClaimableDealView, EscrowError> {
    let deal = load_deal(deal_id).ok_or(EscrowError::NotFound)?;
    validation::validate_can_preview_claim(&deal, caller, claim_code)?;
    Ok(ClaimableDealView::from(&deal))
}

/// Returns the escrow account for a deal. Caller must be payer or recipient.
pub fn get_escrow_account(caller: Principal, deal_id: DealId) -> Result<Account, EscrowError> {
    let deal = load_deal(deal_id).ok_or(EscrowError::NotFound)?;
    authorize_deal_participant(&deal, caller)?;
    Ok(Account {
        owner: canister_self(),
        subaccount: Some(deal.escrow_subaccount),
    })
}

fn authorize_deal_participant(deal: &Deal, caller: Principal) -> Result<(), EscrowError> {
    if deal.created_by == caller || deal.payer == Some(caller) || deal.recipient == Some(caller) {
        return Ok(());
    }
    Err(EscrowError::NotAuthorised)
}

// ---------------------------------------------------------------------------
// Claim code generation
// ---------------------------------------------------------------------------

async fn generate_claim_code() -> Result<String, EscrowError> {
    let (random_bytes,): (Vec<u8>,) = ledger::raw_rand().await?;

    let hex = random_bytes
        .iter()
        .take(16)
        .fold(String::with_capacity(32), |mut acc, b| {
            let _ = write!(acc, "{b:02x}");
            acc
        });

    Ok(hex)
}

// ---------------------------------------------------------------------------
// Internal async executors (run inside processing lock)
// ---------------------------------------------------------------------------

/// Pulls the counterparty's deposit during `consent_deal` and
/// auto-flips status to `Funded` once both parties have consented.
/// Shared between 3a recipient consent and 3b payer consent — the
/// only thing that varies is **what** they deposit:
///
/// - 3a recipient (`is_payer = false`): pulls `DC/2` to the deal subaccount.
/// - 3b payer (`is_payer = true`): pulls `amount + DC/2` to the deal subaccount.
///
/// On ledger failure the deal stays `Created` with the caller's
/// consent still `Pending` so they can retry after fixing approval.
/// Maps the ledger error to `DisputeReserveRequired` (the
/// canonical "create-time / consent-time pull failed" variant).
async fn execute_counterparty_consent(
    deal_id: DealId,
    deal: &Deal,
    caller: Principal,
    is_payer: bool,
    now: u64,
) -> Result<DealView, EscrowError> {
    let reserve = deal.fees.dispute_reserve_per_party;
    let pull = if is_payer {
        deal.amount.saturating_add(reserve)
    } else {
        reserve
    };

    if pull > 0 {
        let caller_account = Account {
            owner: caller,
            subaccount: None,
        };
        let escrow_account = Account {
            owner: canister_self(),
            subaccount: Some(deal.escrow_subaccount.clone()),
        };
        send_deal_transfer(
            deal_id,
            TransferLeg::CounterpartyDeposit,
            Some(caller_account),
            escrow_account,
            pull,
        )
        .await
        .map_err(|_| EscrowError::DisputeReserveRequired)?;
    }

    // Set this party's consent + auto-flip status to Funded if both
    // consents are now Accepted (which is the normal case for the
    // counterparty's first consent). The funded_at_ns / funding_tx
    // pair is set on the auto-flip for backward audit-trail
    // compatibility — in this commit-at-first-action world there's
    // no single "funding tx" to point at (funding is split across
    // create_deal and consent_deal), so funding_tx is left None.
    with_deal(deal_id, |d| {
        if is_payer {
            d.payer_consent = Consent::Accepted;
        } else {
            d.recipient_consent = Consent::Accepted;
        }
        d.updated_at_ns = Some(now);
        d.updated_by = Some(caller);
        if d.status == DealStatus::Created
            && matches!(d.payer_consent, Consent::Accepted)
            && matches!(d.recipient_consent, Consent::Accepted)
        {
            d.status = DealStatus::Funded;
            d.funded_at_ns = Some(now);
        }
    });

    load_deal(deal_id)
        .map(|d| DealView::from(&d))
        .ok_or(EscrowError::NotFound)
}

/// Finishes a payout that stopped halfway or whose first transfer is
/// still unanswered ([`validation::payout_under_way`]), or returns `None`
/// when the deal has none.
///
/// The outcome is already decided and may be paid in part, so anyone
/// may push it to the end: `accept_deal`, `reclaim_deal`, a repeated
/// signature and the expiry sweep call this before their own checks. The recorded first transfer
/// is not repeated, and a tip's recorded payout is resent to its
/// claimer ([`validation::pending_tip_claimer`]) rather than refunded,
/// since it may have landed.
///
/// Only a `Funded` deal's payout is finished here. A `Created` deal
/// with a payout recorded is a cancel or reject stopped halfway, which
/// only the same `cancel_deal` / `reject_deal` finishes, so the other
/// endpoints run their own checks on it.
pub(crate) async fn finish_pending_payout(
    deal_id: DealId,
    caller: Principal,
    now: u64,
) -> Option<Result<DealView, EscrowError>> {
    let deal = load_deal(deal_id)?;
    if let Some(claimer) = validation::pending_tip_claimer(&deal) {
        let _lock = match lock_deal(deal_id) {
            Ok(lock) => lock,
            Err(err) => return Some(Err(err)),
        };
        return Some(execute_accept(deal_id, &deal, claimer).await);
    }
    let target = validation::payout_under_way(&deal)?;
    if deal.status != DealStatus::Funded {
        return None;
    }
    let _lock = match lock_deal(deal_id) {
        Ok(lock) => lock,
        Err(err) => return Some(Err(err)),
    };
    Some(match target {
        DealStatus::Settled => match deal.recipient {
            Some(recipient) => execute_accept(deal_id, &deal, recipient).await,
            None => Err(EscrowError::NeitherPartySet),
        },
        target => execute_refund(deal_id, &deal, caller, now, target).await,
    })
}

/// Whether `caller` is the payer or the recipient of `deal`. Only they
/// may push a half-paid deal to the end from a public endpoint, since
/// the answer is the full `DealView`.
fn is_party(deal: &Deal, caller: Principal) -> bool {
    deal.payer == Some(caller) || deal.recipient == Some(caller)
}

/// Returns the block index of the first transfer of a two-transfer
/// payout towards `target`: the one recorded by an earlier attempt, or
/// `None` if no attempt got that far. Errors when an earlier attempt
/// recorded a payout towards a different outcome.
fn recorded_first_transfer(
    deal_id: DealId,
    target: &DealStatus,
) -> Result<Option<u128>, EscrowError> {
    let pending = with_deal(deal_id, |d| d.pending_payout.clone()).flatten();
    match pending {
        None => Ok(None),
        Some(p) if &p.target_status == target => Ok(Some(p.first_tx)),
        Some(p) => Err(EscrowError::InvalidState {
            expected: format!("payout to {:?}", p.target_status),
            actual: format!("payout to {target:?}"),
        }),
    }
}

/// Records the first transfer of a two-transfer payout, so that a
/// retry after a failed second transfer does not repeat it.
fn record_first_transfer(
    deal_id: DealId,
    target: DealStatus,
    first_tx: u128,
    actor: Principal,
    now: u64,
) {
    with_deal(deal_id, |d| {
        d.pending_payout = Some(PendingPayout {
            target_status: target,
            first_tx,
        });
        d.updated_at_ns = Some(now);
        d.updated_by = Some(actor);
    });
}

pub(crate) async fn execute_accept(
    deal_id: DealId,
    deal: &Deal,
    recipient: Principal,
) -> Result<DealView, EscrowError> {
    // Defensive: re-check the deal's status under the per-deal lock
    // that the caller is expected to be holding. The `deal`
    // snapshot may be stale if the caller acquired the lock AFTER
    // its own `load_deal` (e.g. the sign dispatcher releases its
    // brief sig-write lock and re-acquires for the executor; the
    // expiry sweep snapshots before locking; the legacy
    // `accept` validates pre-lock). Without this guard the ledger
    // fan-out below would fire against the stale `amount` /
    // `fees` even though another caller already finalised the
    // deal — at best the ledger rejects on insufficient subaccount
    // balance, at worst it surfaces a confusing error to a caller
    // whose intent ("settle this deal") is already satisfied.
    // Idempotent return on a non-`Funded` status is the same shape
    // as `validate_can_accept(Settled) → Ok(true)` upstream.
    let still_funded = with_deal(deal_id, |d| d.status == DealStatus::Funded).unwrap_or(false);
    if !still_funded {
        return load_deal(deal_id)
            .map(|d| DealView::from(&d))
            .ok_or(EscrowError::NotFound);
    }

    let token_ledger = deal.asset.as_icrc()?;
    let ledger_fee = ledger::fee(token_ledger).await?;
    let reserve = deal.fees.dispute_reserve_per_party;

    // Fan-out per RFC-002 § Q5:
    //   - Recipient gets `amount − EF + DC/2 − LF` in ONE combined transfer (settlement + reserve
    //     refund, minus the single LF burned on the outbound transfer).
    //   - Payer gets `DC/2 − LF` in a separate transfer.
    // Subaccount math: held `amount + DC` after fund. Outgoing
    // ledger debits: `(amount − EF + DC/2)` (combined transfer
    // amount + 1 LF burned by the ledger) + `DC/2` (payer reserve
    // amount + 1 LF burned), totalling `amount − EF + DC`. Subaccount
    // left with `(amount + DC) − (amount − EF + DC) = EF`.
    let recipient_payout = deal
        .amount
        .saturating_sub(deal.fees.escrow_fee)
        .saturating_add(reserve)
        .saturating_sub(ledger_fee);
    let payer_reserve_refund = reserve.saturating_sub(ledger_fee);

    // The two transfers are not atomic. The first is recorded on the
    // deal before the second runs, so a retry after a failed second
    // transfer skips it instead of paying the recipient twice.
    let payout_tx = if let Some(tx) = recorded_first_transfer(deal_id, &DealStatus::Settled)? {
        tx
    } else {
        let tx = send_deal_transfer(
            deal_id,
            TransferLeg::SettlementPayout,
            None,
            Account {
                owner: recipient,
                subaccount: None,
            },
            recipient_payout,
        )
        .await?;
        // A tip's claimer is bound only with the payout that landed:
        // bound before it, a failed payout would leave the tip looking
        // like a two-party deal, routed to the signature tally on the
        // next claim. Until then the claim in flight is the
        // `pending_transfer` record (`validation::pending_tip_claimer`).
        with_deal(deal_id, |d| {
            if d.recipient.is_none() {
                d.recipient = Some(recipient);
            }
            d.recipient_consent = Consent::Accepted;
        });
        record_first_transfer(deal_id, DealStatus::Settled, tx, recipient, time());
        tx
    };

    if payer_reserve_refund > 0 {
        if let Some(payer) = deal.payer {
            send_deal_transfer(
                deal_id,
                TransferLeg::SettlementReserveReturn,
                None,
                Account {
                    owner: payer,
                    subaccount: None,
                },
                payer_reserve_refund,
            )
            .await?;
        }
    }

    let settled_at = time();
    with_deal(deal_id, |d| {
        if d.status == DealStatus::Funded {
            d.status = DealStatus::Settled;
            d.settled_at_ns = Some(settled_at);
            d.payout_tx = Some(payout_tx);
            d.pending_payout = None;
            d.updated_at_ns = Some(settled_at);
            d.updated_by = Some(recipient);
        }
    });

    load_deal(deal_id)
        .map(|d| DealView::from(&d))
        .ok_or(EscrowError::NotFound)
}

async fn execute_reclaim(
    deal_id: DealId,
    deal: &Deal,
    caller: Principal,
) -> Result<DealView, EscrowError> {
    let now = time();
    execute_refund(deal_id, deal, caller, now, DealStatus::Refunded).await
}

/// Refunds a `Funded` deal to the payer using the same fee math
/// as `execute_reclaim` and flips the status to `target_status`
/// (one of [`DealStatus::Refunded`] for expiry / payer-reclaim
/// flows, or [`DealStatus::Aborted`] for the mutual-No tally
/// terminal). Per the project constraint "no fee logic changes for
/// the new terminal", `Aborted` and `Refunded` share the entire
/// fan-out: payer gets `amount − EF + DC/2 − LF` combined, recipient
/// gets `DC/2 − LF`, and the operator's `EF` stays in the subaccount.
///
/// Idempotent: a non-`Funded` deal is left unchanged at the final
/// `with_deal` write — the fee math runs once, the status flip
/// fires once.
pub(crate) async fn execute_refund(
    deal_id: DealId,
    deal: &Deal,
    caller: Principal,
    now_ns: u64,
    target_status: DealStatus,
) -> Result<DealView, EscrowError> {
    // Defensive: re-check status under the per-deal lock the caller
    // is expected to be holding — same rationale as `execute_accept`.
    // Without this guard a stale `deal` snapshot reaching here
    // (sign dispatcher's release-then-reacquire pattern, or the
    // expiry sweep's snapshot-before-lock) would fire the ledger
    // fan-out against a deal that another caller already finalised.
    let still_funded = with_deal(deal_id, |d| d.status == DealStatus::Funded).unwrap_or(false);
    if !still_funded {
        return load_deal(deal_id)
            .map(|d| DealView::from(&d))
            .ok_or(EscrowError::NotFound);
    }

    let payer = deal.payer.ok_or(EscrowError::PayerNotSet)?;
    let token_ledger = deal.asset.as_icrc()?;
    let ledger_fee = ledger::fee(token_ledger).await?;
    let reserve = deal.fees.dispute_reserve_per_party;

    // Symmetric fan-out with `execute_accept`, but the deal amount
    // flows BACK to the payer.
    //   - Payer gets `amount − EF + DC/2 − LF` combined (deal-amount refund + their own reserve
    //     refund, minus one outbound LF).
    //   - Recipient gets `DC/2 − LF` separately.
    let payer_refund = deal
        .amount
        .saturating_sub(deal.fees.escrow_fee)
        .saturating_add(reserve)
        .saturating_sub(ledger_fee);
    let recipient_reserve_refund = reserve.saturating_sub(ledger_fee);

    // Same two-step record as `execute_accept`.
    let refund_tx = if let Some(tx) = recorded_first_transfer(deal_id, &target_status)? {
        tx
    } else {
        let tx = send_deal_transfer(
            deal_id,
            TransferLeg::RefundPayout,
            None,
            Account {
                owner: payer,
                subaccount: None,
            },
            payer_refund,
        )
        .await?;
        record_first_transfer(deal_id, target_status.clone(), tx, caller, now_ns);
        tx
    };

    if recipient_reserve_refund > 0 {
        if let Some(recipient) = deal.recipient {
            send_deal_transfer(
                deal_id,
                TransferLeg::RefundReserveReturn,
                None,
                Account {
                    owner: recipient,
                    subaccount: None,
                },
                recipient_reserve_refund,
            )
            .await?;
        }
    }

    with_deal(deal_id, |d| {
        if d.status == DealStatus::Funded {
            d.status = target_status;
            d.refunded_at_ns = Some(now_ns);
            d.refund_tx = Some(refund_tx);
            d.pending_payout = None;
            d.updated_at_ns = Some(now_ns);
            d.updated_by = Some(caller);
        }
    });

    load_deal(deal_id)
        .map(|d| DealView::from(&d))
        .ok_or(EscrowError::NotFound)
}

/// Returns the deposits made on a `Created` deal and flips the status
/// to the supplied terminal (`Cancelled` or `Rejected`). The caller
/// holds the per-deal lock.
///
/// In the commit-at-first-action model, `Consent::Accepted` means the
/// party has deposited its obligation, at `create_deal` as the creator
/// or at `consent_deal` as the counterparty: the payer `amount + DC/2`,
/// the recipient `DC/2`. Each gets it back minus one outgoing ledger
/// fee. A counterparty deposit whose `consent_deal` reply was lost is
/// counted first (see [`count_unanswered_deposit`]), so it comes back
/// too.
///
/// The operator does NOT take `escrow_fee` on a pre-funding
/// termination: `cancel_deal` / `reject_deal` are callable by either
/// party, so charging `EF` to whatever's in the subaccount would
/// unfairly penalise the non-rejecting side. The operator's revenue
/// model fires only on the post-funding terminal states reached
/// without arbitration (`Settled`, `Refunded`, `Aborted`); an
/// arbitrated outcome pays the panel from the reserves instead, and
/// pre-funding terminations are a wash with the operator absorbing
/// the outgoing ledger fees. The `creation_fee` is already in the
/// treasury subaccount and stays there (forfeited by design).
///
/// The payer's return and the recipient's are two transfers, not
/// atomic with each other. The payer's is recorded in `pending_payout`
/// as soon as it lands, as in [`execute_accept`], so a retry of the
/// same call after a failed recipient return skips it and sends only
/// what is still owed. A retry through the other call (a reject after
/// a cancel stopped halfway, or the reverse) is refused, so the deal
/// ends in the status its first return was sent for.
async fn execute_terminate(
    deal_id: DealId,
    caller: Principal,
    now: u64,
    new_status: DealStatus,
) -> Result<DealView, EscrowError> {
    // The caller validated a snapshot taken before it locked the deal.
    // Nothing can change the deal in between today, but a refund sent
    // to a deal that is no longer `Created` would never be followed by
    // the status flip below, so the status is checked again under the
    // lock before any money moves.
    let current = load_deal(deal_id).ok_or(EscrowError::NotFound)?;
    match current.status {
        DealStatus::Created => {}
        ref status if *status == new_status => return Ok(DealView::from(&current)),
        ref status => {
            return Err(EscrowError::InvalidState {
                expected: "Created".to_owned(),
                actual: format!("{status:?}"),
            })
        }
    }
    let payer_refund_tx = recorded_first_transfer(deal_id, &new_status)?;
    count_unanswered_deposit(deal_id, caller, now).await?;
    let deal = load_deal(deal_id).ok_or(EscrowError::NotFound)?;
    let reserve = deal.fees.dispute_reserve_per_party;
    let (payer_refund_to, recipient_refund_to) = termination_depositors(&deal);
    // A reserve that did not even cover the ledger fee at create stays in
    // the subaccount, as when a payout ends the deal, instead of keeping the
    // deal open until the ledger lowers its fee.
    let recipient_refund_to =
        recipient_refund_to.filter(|_| reserve > deal.fees.ledger_fee_at_create);

    if payer_refund_to.is_some() || recipient_refund_to.is_some() {
        let ledger_fee = ledger::fee(deal.asset.as_icrc()?).await?;

        if let (Some(payer), None) = (payer_refund_to, payer_refund_tx) {
            let refund = deal
                .amount
                .saturating_add(reserve)
                .saturating_sub(ledger_fee);
            if refund > 0 {
                let tx = send_deal_transfer(
                    deal_id,
                    TransferLeg::PayerDepositReturn,
                    None,
                    Account {
                        owner: payer,
                        subaccount: None,
                    },
                    refund,
                )
                .await?;
                record_first_transfer(deal_id, new_status.clone(), tx, caller, time());
            }
        }

        if let Some(recipient) = recipient_refund_to {
            // `checked_sub` so a `reserve < ledger_fee` (the ledger
            // raised its fee past the reserve after create) surfaces
            // explicitly instead of silently confiscating the
            // receiver's deposit. The payer's return above is
            // recorded by then, so a retry once the fee allows it
            // sends only this one.
            let refund = reserve.checked_sub(ledger_fee).ok_or_else(|| {
                EscrowError::ValidationError(format!(
                    "reserve ({reserve}) too small to cover ledger_fee ({ledger_fee}); \
                     refund would underflow",
                ))
            })?;
            if refund > 0 {
                send_deal_transfer(
                    deal_id,
                    TransferLeg::RecipientDepositReturn,
                    None,
                    Account {
                        owner: recipient,
                        subaccount: None,
                    },
                    refund,
                )
                .await?;
            }
        }
    }

    with_deal(deal_id, |d| {
        if d.status == DealStatus::Created {
            d.status = new_status;
            d.pending_payout = None;
            d.updated_at_ns = Some(now);
            d.updated_by = Some(caller);
        }
    });

    load_deal(deal_id)
        .map(|d| DealView::from(&d))
        .ok_or(EscrowError::NotFound)
}

/// The parties a cancel or reject of `deal` returns a deposit to, as
/// `(payer, recipient)`: each is set when that party is bound and its
/// consent is `Accepted`, which means it deposited. The recipient's
/// deposit is the dispute reserve, so there is nothing to return to it
/// when the reserve is zero.
fn termination_depositors(deal: &Deal) -> (Option<Principal>, Option<Principal>) {
    let payer = match (&deal.payer_consent, deal.payer) {
        (Consent::Accepted, Some(payer)) => Some(payer),
        _ => None,
    };
    let recipient = match (&deal.recipient_consent, deal.recipient) {
        (Consent::Accepted, Some(recipient)) if deal.fees.dispute_reserve_per_party > 0 => {
            Some(recipient)
        }
        _ => None,
    };
    (payer, recipient)
}

/// Settles a `consent_deal` deposit whose outcome the deal never
/// stored (its reply was lost, so `pending_transfer` still holds it and
/// the consent stayed `Pending`), before a cancel or reject returns the
/// deposits.
///
/// The deal subaccount balance decides, as for any record another leg
/// finds (`ledger::recorded_transfer_landed`). If the deposit landed,
/// the depositor's consent becomes `Accepted`, so the termination
/// returns it with the other party's; if it did not, nothing is owed.
/// Either way the record is dropped in the same message, so a retry of
/// the termination finds the outcome on the deal.
async fn count_unanswered_deposit(
    deal_id: DealId,
    caller: Principal,
    now: u64,
) -> Result<(), EscrowError> {
    let deal = load_deal(deal_id).ok_or(EscrowError::NotFound)?;
    let Some(pending) = deal
        .pending_transfer
        .filter(|p| p.leg == TransferLeg::CounterpartyDeposit)
    else {
        return Ok(());
    };
    let Some(depositor) = pending.from.as_ref().map(|from| from.owner) else {
        return Ok(());
    };
    let deal_account = Account {
        owner: canister_self(),
        subaccount: Some(deal.escrow_subaccount.clone()),
    };
    let balance = ledger::balance_of(deal.asset.as_icrc()?, deal_account).await?;
    let landed = ledger::recorded_transfer_landed(&pending, balance);
    with_deal(deal_id, |d| {
        d.pending_transfer = None;
        if landed {
            record_landed_deposit(d, depositor, caller, now);
        }
    });
    Ok(())
}

/// Marks `depositor`'s consent `Accepted` on a `Created` deal whose
/// `consent_deal` deposit landed without the consent being stored. A
/// principal that is not a party changes nothing.
fn record_landed_deposit(deal: &mut Deal, depositor: Principal, actor: Principal, now: u64) {
    let consent = if deal.payer == Some(depositor) {
        &mut deal.payer_consent
    } else if deal.recipient == Some(depositor) {
        &mut deal.recipient_consent
    } else {
        return;
    };
    *consent = Consent::Accepted;
    deal.updated_at_ns = Some(now);
    deal.updated_by = Some(actor);
}

async fn execute_terminate_with_reject(
    deal_id: DealId,
    caller: Principal,
    now: u64,
    is_payer: bool,
) -> Result<DealView, EscrowError> {
    execute_terminate(deal_id, caller, now, DealStatus::Rejected).await?;
    with_deal(deal_id, |d| {
        if is_payer {
            d.payer_consent = Consent::Rejected;
        } else {
            d.recipient_consent = Consent::Rejected;
        }
    });
    // Read again so the reply shows the rejection just stored.
    load_deal(deal_id)
        .map(|d| DealView::from(&d))
        .ok_or(EscrowError::NotFound)
}

// ---------------------------------------------------------------------------
// Tests — sync service functions only (async requires IC runtime)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use candid::Principal;

    use super::{create_deposit_refund, get, get_claimable, get_escrow_account, list_for_caller};
    use crate::{
        api::deals::errors::EscrowError,
        memory::insert_new_deal,
        subaccounts::derive_deal_subaccount,
        types::{
            asset::Asset,
            deal::{
                Consent, Deal, DealFees, DealMetadata, DealStatus, ExpiryPolicy, Signature,
                TokenSnapshot,
            },
        },
    };

    fn test_principal(id: u8) -> Principal {
        Principal::from_slice(&[id])
    }

    fn ledger_principal() -> Principal {
        test_principal(99)
    }

    fn store_deal(
        payer: Option<Principal>,
        recipient: Option<Principal>,
        status: DealStatus,
        payer_consent: Consent,
        recipient_consent: Consent,
    ) -> Deal {
        insert_new_deal(|deal_id| Deal {
            id: deal_id,
            payer,
            recipient,
            asset: Asset::Icrc(ledger_principal()),
            token: TokenSnapshot::default(),
            amount: 1_000_000,
            created_at_ns: 100,
            created_by: payer.or(recipient).unwrap_or(test_principal(1)),
            updated_at_ns: None,
            updated_by: None,
            expires_at_ns: 1000,
            status,
            escrow_subaccount: derive_deal_subaccount(deal_id),
            funded_at_ns: None,
            settled_at_ns: None,
            refunded_at_ns: None,
            funding_tx: None,
            payout_tx: None,
            refund_tx: None,
            claim_code: Some("test-code-abc".to_owned()),
            payer_consent,
            recipient_consent,
            metadata: Some(DealMetadata {
                title: Some("Test".to_owned()),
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
        })
    }

    fn store_tip(payer: Principal) -> Deal {
        store_deal(
            Some(payer),
            None,
            DealStatus::Created,
            Consent::Accepted,
            Consent::Pending,
        )
    }

    // `cancel`, `consent`, and `reject` are now async (they may
    // pull / refund reserves via ICRC-2). Their happy paths and
    // authorisation checks are covered by the integration tests
    // in `tests/it/`; the validator-only invariants live in
    // `validation::tests`.

    #[test]
    fn get_returns_deal_for_payer() {
        let payer = test_principal(1);
        let deal = store_tip(payer);
        let fetched = get(payer, deal.id).unwrap();
        assert_eq!(fetched.id, deal.id);
    }

    #[test]
    fn get_returns_deal_for_recipient() {
        let payer = test_principal(1);
        let recipient = test_principal(2);
        let deal = store_deal(
            Some(payer),
            Some(recipient),
            DealStatus::Created,
            Consent::Accepted,
            Consent::Pending,
        );
        let fetched = get(recipient, deal.id).unwrap();
        assert_eq!(fetched.id, deal.id);
    }

    #[test]
    fn get_rejects_unrelated_caller() {
        let payer = test_principal(1);
        let stranger = test_principal(3);
        let deal = store_tip(payer);
        let err = get(stranger, deal.id).unwrap_err();
        assert_eq!(err, EscrowError::NotAuthorised);
    }

    #[test]
    fn get_returns_not_found() {
        assert!(get(test_principal(1), 999_999).is_err());
    }

    #[test]
    fn get_escrow_account_rejects_unrelated_caller() {
        let payer = test_principal(1);
        let stranger = test_principal(3);
        let deal = store_tip(payer);
        let err = get_escrow_account(stranger, deal.id).unwrap_err();
        assert_eq!(err, EscrowError::NotAuthorised);
    }

    #[test]
    fn list_returns_own_deals_only() {
        let payer = test_principal(1);
        let other = test_principal(2);
        let deal = store_tip(payer);

        let own = list_for_caller(payer, 0, 50);
        assert!(own.iter().any(|d| d.id == deal.id));

        let theirs = list_for_caller(other, 0, 50);
        assert!(!theirs.iter().any(|d| d.id == deal.id));
    }

    #[test]
    fn get_claimable_hides_sensitive_fields() {
        let payer = test_principal(1);
        let deal = store_tip(payer);
        let claimer = test_principal(2);
        let claimable = get_claimable(claimer, deal.id, Some("test-code-abc")).unwrap();
        assert!(!claimable.is_recipient_bound);
        assert_eq!(claimable.amount, 1_000_000);
    }

    #[test]
    fn get_claimable_refuses_a_stranger_without_the_code() {
        let deal = store_tip(test_principal(1));
        assert_eq!(
            get_claimable(test_principal(2), deal.id, None).map(|v| v.amount),
            Err(EscrowError::MissingClaimCode)
        );
    }

    #[test]
    fn deal_view_contains_claim_code() {
        let payer = test_principal(1);
        let deal = store_tip(payer);
        let view = get(payer, deal.id).unwrap();
        assert_eq!(view.claim_code.as_deref(), Some("test-code-abc"));
    }

    // --- cancel / reject of a `Created` deal ---

    use super::{
        record_first_transfer, record_landed_deposit, recorded_first_transfer,
        termination_depositors,
    };
    use crate::{
        memory::{get_deal, with_deal},
        types::deal::PendingPayout,
    };

    fn store_bound(payer_consent: Consent, recipient_consent: Consent, reserve: u128) -> Deal {
        let deal = store_deal(
            Some(test_principal(1)),
            Some(test_principal(2)),
            DealStatus::Created,
            payer_consent,
            recipient_consent,
        );
        with_deal(deal.id, |d| d.fees.dispute_reserve_per_party = reserve);
        get_deal(deal.id).unwrap()
    }

    #[test]
    fn termination_returns_a_deposit_to_each_party_that_consented() {
        let both = store_bound(Consent::Accepted, Consent::Accepted, 500);
        assert_eq!(
            termination_depositors(&both),
            (Some(test_principal(1)), Some(test_principal(2)))
        );
        let payer_only = store_bound(Consent::Accepted, Consent::Pending, 500);
        assert_eq!(
            termination_depositors(&payer_only),
            (Some(test_principal(1)), None)
        );
        let recipient_only = store_bound(Consent::Pending, Consent::Accepted, 500);
        assert_eq!(
            termination_depositors(&recipient_only),
            (None, Some(test_principal(2)))
        );
    }

    #[test]
    fn termination_returns_nothing_to_a_recipient_without_a_reserve() {
        let deal = store_bound(Consent::Accepted, Consent::Accepted, 0);
        assert_eq!(
            termination_depositors(&deal),
            (Some(test_principal(1)), None)
        );
    }

    #[test]
    fn termination_returns_nothing_to_an_unbound_party() {
        let tip = store_tip(test_principal(1));
        with_deal(tip.id, |d| d.recipient_consent = Consent::Accepted);
        let tip = get_deal(tip.id).unwrap();
        assert_eq!(
            termination_depositors(&tip),
            (Some(test_principal(1)), None)
        );
    }

    #[test]
    fn a_landed_consent_deposit_counts_as_the_depositor_s_consent() {
        let mut deal = store_bound(Consent::Accepted, Consent::Pending, 500);
        record_landed_deposit(&mut deal, test_principal(2), test_principal(1), 7);
        assert_eq!(deal.recipient_consent, Consent::Accepted);
        assert_eq!(deal.payer_consent, Consent::Accepted);
        assert_eq!(deal.updated_at_ns, Some(7));
        assert_eq!(deal.updated_by, Some(test_principal(1)));

        let mut deal = store_bound(Consent::Pending, Consent::Accepted, 500);
        record_landed_deposit(&mut deal, test_principal(1), test_principal(2), 7);
        assert_eq!(deal.payer_consent, Consent::Accepted);
    }

    #[test]
    fn a_landed_deposit_from_a_stranger_changes_nothing() {
        let mut deal = store_bound(Consent::Accepted, Consent::Pending, 500);
        record_landed_deposit(&mut deal, test_principal(9), test_principal(1), 7);
        assert_eq!(deal.payer_consent, Consent::Accepted);
        assert_eq!(deal.recipient_consent, Consent::Pending);
        assert_eq!(deal.updated_at_ns, None);
    }

    #[test]
    fn a_recorded_termination_return_is_found_by_the_same_call_only() {
        let deal = store_bound(Consent::Accepted, Consent::Accepted, 500);
        assert_eq!(
            recorded_first_transfer(deal.id, &DealStatus::Cancelled),
            Ok(None)
        );

        record_first_transfer(deal.id, DealStatus::Cancelled, 42, test_principal(1), 7);

        assert_eq!(
            get_deal(deal.id).unwrap().pending_payout,
            Some(PendingPayout {
                target_status: DealStatus::Cancelled,
                first_tx: 42,
            })
        );
        assert_eq!(
            recorded_first_transfer(deal.id, &DealStatus::Cancelled),
            Ok(Some(42))
        );
        assert!(matches!(
            recorded_first_transfer(deal.id, &DealStatus::Rejected),
            Err(EscrowError::InvalidState { .. })
        ));
    }

    // --- fee snapshot + payout math ---

    use super::{compute_deal_fees, load_fees_for};
    use crate::{
        memory::CONFIG,
        types::{dispute::DisputeConfig, state::Config},
    };

    #[test]
    fn create_deposit_refund_leaves_what_is_beyond_the_deposit() {
        // A counterparty deposit next to the creator's stays put.
        assert_eq!(
            create_deposit_refund(25_000_000, 50_000_000, 10_000),
            Some(24_990_000)
        );
    }

    #[test]
    fn create_deposit_refund_sends_no_more_than_the_subaccount_holds() {
        assert_eq!(
            create_deposit_refund(25_000_000, 1_000_000, 10_000),
            Some(990_000)
        );
        assert_eq!(create_deposit_refund(25_000_000, 10_000, 10_000), None);
        assert_eq!(create_deposit_refund(25_000_000, 0, 10_000), None);
    }

    #[test]
    fn load_fees_for_scales_the_ledger_fee() {
        CONFIG.with(|c| {
            *c.borrow_mut() = Config {
                escrow_fee_multiplier: 3,
                creation_fee_multiplier: 5,
                ..Config::default()
            };
        });
        assert_eq!(load_fees_for(10), (30, 50));
        // Reset to default to avoid cross-test pollution.
        CONFIG.with(|c| {
            *c.borrow_mut() = Config::default();
        });
    }

    #[test]
    fn compute_deal_fees_splits_dispute_cost_in_half() {
        // amount = 1_000_000, default DisputeConfig: fee_bps=500 (5%),
        // min_fee=0 → full DC = 50_000, half = 25_000.
        let cfg = DisputeConfig::default();
        let fees = compute_deal_fees(1_000_000, 20_000, 20_000, &cfg, 10_000);
        assert_eq!(fees.escrow_fee, 20_000);
        assert_eq!(fees.dispute_reserve_per_party, 25_000);
        assert_eq!(fees.withdraw_fee_pct, cfg.withdraw_fee_pct);
        assert_eq!(fees.ledger_fee_at_create, 10_000);
        assert_eq!(fees.creation_fee, 20_000);
    }

    #[test]
    fn compute_deal_fees_honours_min_fee_floor() {
        // amount = 1_000, fee_bps=500 (5%) → bps_fee = 50,
        // min_fee = 10_000 wins → DC = 10_000, half = 5_000.
        let cfg = DisputeConfig {
            arbitration_fee_bps: 500,
            arbitration_min_fee: 10_000,
            ..DisputeConfig::default()
        };
        let fees = compute_deal_fees(1_000, 20_000, 20_000, &cfg, 10_000);
        assert_eq!(fees.dispute_reserve_per_party, 5_000);
    }

    #[test]
    fn compute_deal_fees_zero_creation_fee_preserved() {
        // Tip flow path passes 0 for creation_fee (no spam
        // counterparty to deter). Snapshot must reflect that.
        let cfg = DisputeConfig::default();
        let fees = compute_deal_fees(1_000_000, 20_000, 0, &cfg, 10_000);
        assert_eq!(fees.creation_fee, 0);
    }
}

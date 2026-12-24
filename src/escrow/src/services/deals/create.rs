//! Creating a deal, with the deposit of its creator.

use core::fmt::Write;

use candid::Principal;
use ic_cdk::{api::time, println};

use super::{
    fees::{compute_deal_fees, load_allowed_ledgers, load_fees_for},
    queries::view,
    termination::return_cancelled_deposit,
};
use crate::{
    api::deals::{errors::EscrowError, params::CreateDealArgs, results::DealView},
    ledger::{self, TransferKey},
    memory::{insert_new_deal, lock_deal, remove_deal, with_deal},
    services::{disputes, reliability},
    subaccounts::{deal_account, derive_deal_subaccount, treasury_account},
    types::{
        deal::{Deal, DealFees, DealId, DealMetadata, DealStatus, Signature},
        ledger_types::{Account, TransferLeg},
    },
    validation::{self},
};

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

    view(deal.id)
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
            Account::of(caller),
            deal_account(deal),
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
            Account::of(caller),
            treasury_account(),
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

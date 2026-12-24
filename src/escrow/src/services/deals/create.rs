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
    validation,
};

pub async fn create(
    caller: Principal,
    args: CreateDealArgs,
    now: u64,
) -> Result<DealView, EscrowError> {
    validation::validate_create(args.amount, args.expires_at_ns, now)?;
    validation::validate_metadata(args.title.as_deref(), args.note.as_deref())?;
    reliability::validate(caller)?;

    // The chosen panel size is stored on the deal, so a later change of the
    // configuration cannot alter the dispute terms both parties accepted.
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
    let fees_of =
        |amount| compute_deal_fees(amount, escrow_fee, creation_fee, &dispute_cfg, ledger_fee);
    let bound_fees = fees_of(args.amount);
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
        validate_bound_amount(args.amount, fees_of, ledger_fee, effective_panel_size)?;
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

    let deal = insert_new_deal(|deal_id| Deal {
        id: deal_id,
        payer,
        recipient,
        asset: args.asset,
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

    // A failed call must neither grow the state nor strand money: the
    // deposit removes the deal when nothing moved, and otherwise cancels it
    // and returns what did.
    let _lock = lock_deal(deal.id)?;
    execute_create_time_creator_deposit(deal.id, &deal, caller, token_ledger, now).await?;

    view(deal.id)
}

/// Pulls what the creator owes, and makes a tip `Funded`: it has no other
/// party to wait for. The caller holds the deal's lock.
///
/// | Deal                       | Into the deal subaccount | Into the treasury |
/// | -------------------------- | ------------------------ | ----------------- |
/// | Tip                        | `amount`                 | nothing           |
/// | 3a, created by the payer   | `amount + DC/2`          | `creation_fee`    |
/// | 3b, created by the recipient | `DC/2`                 | `creation_fee`    |
///
/// When the ledger refuses the deposit, no money has moved and the deal is
/// removed ([`discard_failed_create`]). When the creation fee fails after
/// the deposit landed, the deal becomes `Cancelled` and the deposit goes
/// back ([`return_cancelled_deposit`], which `cancel_deal` runs again if
/// this refund fails too).
async fn execute_create_time_creator_deposit(
    deal_id: DealId,
    deal: &Deal,
    caller: Principal,
    token_ledger: Principal,
    now: u64,
) -> Result<(), EscrowError> {
    let is_tip = deal.recipient.is_none();
    let caller_is_payer = deal.payer == Some(caller);
    let reserve = deal.fees.dispute_reserve_per_party;
    let big_pull = if caller_is_payer {
        deal.amount.saturating_add(reserve)
    } else {
        reserve
    };
    let creation_fee = deal.fees.creation_fee;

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
            return Err(EscrowError::DisputeReserveRequired);
        }
    }

    // Last, so a deal never pays the fee of a deposit that failed.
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

/// Refuses an amount a two-party deal cannot carry, with a `min` that a
/// second call accepts.
///
/// The dispute reserve is a share of the amount, so the floor of the refused
/// amount is too low for the next one: each `min` is checked in turn until
/// one passes. With an arbitration fee close to the whole amount none ever
/// does, hence the bound; the last `min` is returned then.
fn validate_bound_amount(
    amount: u128,
    fees_of: impl Fn(u128) -> DealFees,
    ledger_fee: u128,
    panel_size: u32,
) -> Result<(), EscrowError> {
    let check =
        |amount| validation::validate_min_amount(amount, &fees_of(amount), ledger_fee, panel_size);
    let mut result = check(amount);
    for _ in 0..64 {
        let Err(EscrowError::AmountBelowMinimum { min }) = result else {
            break;
        };
        match check(min) {
            Ok(()) => break,
            refused => result = refused,
        }
    }
    result
}

/// The secret that claims a tip: 128 random bits, in hexadecimal.
async fn generate_claim_code() -> Result<String, EscrowError> {
    let random_bytes = ledger::raw_rand().await?;
    Ok(random_bytes
        .iter()
        .take(16)
        .fold(String::with_capacity(32), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        }))
}

#[cfg(test)]
mod tests {
    use super::validate_bound_amount;
    use crate::{
        api::deals::errors::EscrowError, services::deals::fees::compute_deal_fees,
        types::dispute::DisputeConfig,
    };

    fn check(amount: u128, arbitration_fee_bps: u32) -> Result<(), EscrowError> {
        let cfg = DisputeConfig {
            arbitration_fee_bps,
            ..DisputeConfig::default()
        };
        let fees_of = |amount| compute_deal_fees(amount, 20_000, 20_000, &cfg, 10_000);
        validate_bound_amount(amount, fees_of, 10_000, 3)
    }

    #[test]
    fn the_minimum_of_a_refusal_is_the_smallest_amount_accepted() {
        for bps in [0, 500, 5_000] {
            let Err(EscrowError::AmountBelowMinimum { min }) = check(1_000, bps) else {
                panic!("1_000 must be refused at {bps}");
            };
            assert_eq!(check(min, bps), Ok(()), "{min} at {bps}");
            assert!(check(min - 1, bps).is_err(), "{min} at {bps}");
        }
    }

    #[test]
    fn an_arbitration_fee_of_everything_refuses_every_amount() {
        assert!(check(1_000_000_000, 10_000).is_err());
    }
}

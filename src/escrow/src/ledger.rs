use core::fmt::Debug;

use candid::{Nat, Principal};
use ic_cdk::{
    api::time,
    call::{Call, CallErrorExt, CallFailed},
};

use crate::{
    api::deals::errors::EscrowError,
    memory::{get_deal, with_deal},
    subaccounts::deal_account,
    types::{
        deal::{DealId, TokenSnapshot},
        ledger_types::{
            Account, MetadataValue, PendingTransfer, TransferArg, TransferError, TransferFromArgs,
            TransferFromError, TransferLeg,
        },
    },
};

/// What `create_deal` reads about the token, in one ledger call: the
/// description to snapshot on the deal and the live transfer fee.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TokenMetadata {
    pub token: TokenSnapshot,
    pub fee: u128,
}

/// The `created_at_time` and memo of an outgoing transfer.
///
/// The ledger deduplicates a transaction sent again with the same
/// arguments, these two included, inside its transaction window. A
/// retry of a transfer must therefore carry the same key, amount and
/// accounts as the first attempt: then, if the first attempt landed
/// and only its reply was lost, the ledger answers `Duplicate` instead
/// of paying twice. [`send_deal_transfer`] keeps all of them on the
/// deal for that.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TransferKey {
    pub created_at_time: u64,
    pub memo: Vec<u8>,
}

impl TransferKey {
    /// The key of `leg` of deal `deal_id`: the memo is the leg code
    /// followed by the deal id, big-endian.
    #[must_use]
    pub fn for_deal(deal_id: DealId, leg: TransferLeg, created_at_time: u64) -> Self {
        let mut memo = Vec::with_capacity(9);
        memo.push(leg.code());
        memo.extend_from_slice(&deal_id.to_be_bytes());
        Self {
            created_at_time,
            memo,
        }
    }

    /// The key of a treasury withdrawal: no deal, so the memo is the
    /// leg code alone.
    #[must_use]
    pub fn for_treasury_withdrawal(created_at_time: u64) -> Self {
        Self {
            created_at_time,
            memo: vec![TransferLeg::TreasuryWithdrawal.code()],
        }
    }
}

/// What one transfer attempt tells about the transaction it sent.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Attempt {
    /// This attempt put the transaction on the ledger, at this block.
    Landed(u128),
    /// An earlier attempt of the same transaction is on the ledger at
    /// this block: the ledger answered `Duplicate`. Unlike `Landed`, the
    /// fee it paid is the one of that earlier attempt.
    Duplicate(u128),
    /// This attempt moved nothing. `earlier_ruled_out` is set when the
    /// reply also proves that no earlier attempt of the same
    /// transaction landed: the ledger gives it only after looking for a
    /// duplicate (`InsufficientFunds`, `InsufficientAllowance`).
    /// Other refusals (`BadFee`, `TemporarilyUnavailable`, …) and clean
    /// call rejects come before that check and say nothing about an
    /// earlier attempt.
    NotLanded {
        error: EscrowError,
        earlier_ruled_out: bool,
    },
    /// The ledger refused the `created_at_time` as older than its
    /// transaction window. Whether an earlier attempt landed is no
    /// longer something the ledger answers.
    TooOld,
    /// The outcome of this attempt is unknown: the call was rejected
    /// in a way that may leave the ledger changed, or its reply could
    /// not be read.
    Unknown(EscrowError),
}

impl Attempt {
    fn into_result(self) -> Result<u128, EscrowError> {
        match self {
            Self::Landed(block_index) | Self::Duplicate(block_index) => Ok(block_index),
            Self::NotLanded { error, .. } | Self::Unknown(error) => Err(error),
            Self::TooOld => Err(EscrowError::TransferFailed("TooOld".to_owned())),
        }
    }
}

fn refused(error: impl Debug, earlier_ruled_out: bool) -> Attempt {
    Attempt::NotLanded {
        error: EscrowError::TransferFailed(format!("{error:?}")),
        earlier_ruled_out,
    }
}

fn landed(block_index: &Nat, as_attempt: fn(u128) -> Attempt) -> Attempt {
    match nat_to_u128(block_index) {
        Ok(block_index) => as_attempt(block_index),
        Err(error) => Attempt::Unknown(error),
    }
}

/// Reads an `icrc1_transfer` reply.
fn transfer_attempt(reply: Result<Nat, TransferError>) -> Attempt {
    match reply {
        Ok(block_index) => landed(&block_index, Attempt::Landed),
        Err(TransferError::Duplicate { duplicate_of }) => landed(&duplicate_of, Attempt::Duplicate),
        Err(TransferError::TooOld) => Attempt::TooOld,
        Err(error @ TransferError::InsufficientFunds { .. }) => refused(error, true),
        Err(error) => refused(error, false),
    }
}

/// Reads an `icrc2_transfer_from` reply.
fn transfer_from_attempt(reply: Result<Nat, TransferFromError>) -> Attempt {
    match reply {
        Ok(block_index) => landed(&block_index, Attempt::Landed),
        Err(TransferFromError::Duplicate { duplicate_of }) => {
            landed(&duplicate_of, Attempt::Duplicate)
        }
        Err(TransferFromError::TooOld) => Attempt::TooOld,
        Err(
            error @ (TransferFromError::InsufficientFunds { .. }
            | TransferFromError::InsufficientAllowance { .. }),
        ) => refused(error, true),
        Err(error) => refused(error, false),
    }
}

/// Reads a failed call. A clean reject left the ledger unchanged; any
/// other may not have.
fn failed_call_attempt(error: &CallFailed) -> Attempt {
    let error_text = format!("{error:?}");
    if error.is_clean_reject() {
        Attempt::NotLanded {
            error: EscrowError::LedgerError(error_text),
            earlier_ruled_out: false,
        }
    } else {
        Attempt::Unknown(EscrowError::LedgerError(error_text))
    }
}

async fn send_transfer_from(
    ledger: Principal,
    from: Account,
    to: Account,
    amount: u128,
    key: TransferKey,
) -> Attempt {
    let args = TransferFromArgs {
        spender_subaccount: None,
        from,
        to,
        amount: Nat::from(amount),
        fee: None,
        memo: Some(key.memo),
        created_at_time: Some(key.created_at_time),
    };
    let response = match Call::unbounded_wait(ledger, "icrc2_transfer_from")
        .with_args(&(args,))
        .await
    {
        Ok(response) => response,
        Err(error) => return failed_call_attempt(&error),
    };
    match response.candid_tuple::<(Result<Nat, TransferFromError>,)>() {
        Ok((reply,)) => transfer_from_attempt(reply),
        Err(error) => Attempt::Unknown(EscrowError::LedgerError(format!("{error:?}"))),
    }
}

async fn send_transfer(
    ledger: Principal,
    from_subaccount: Option<Vec<u8>>,
    to: Account,
    amount: u128,
    key: TransferKey,
) -> Attempt {
    let args = TransferArg {
        from_subaccount,
        to,
        amount: Nat::from(amount),
        fee: None,
        memo: Some(key.memo),
        created_at_time: Some(key.created_at_time),
    };
    let response = match Call::unbounded_wait(ledger, "icrc1_transfer")
        .with_args(&(args,))
        .await
    {
        Ok(response) => response,
        Err(error) => return failed_call_attempt(&error),
    };
    match response.candid_tuple::<(Result<Nat, TransferError>,)>() {
        Ok((reply,)) => transfer_attempt(reply),
        Err(error) => Attempt::Unknown(EscrowError::LedgerError(format!("{error:?}"))),
    }
}

/// Transfers tokens from `from` to `to` via ICRC-2 `transfer_from`,
/// once: nothing is recorded for a retry. Only for transfers that are
/// never retried as such (the deposits of `create_deal`); a deal's
/// retryable legs go through [`send_deal_transfer`].
///
/// The escrow canister must have been approved as spender beforehand.
/// Returns the ledger block index on success, also when the ledger
/// answers `Duplicate`.
pub async fn transfer_from(
    ledger: Principal,
    from: Account,
    to: Account,
    amount: u128,
    key: TransferKey,
) -> Result<u128, EscrowError> {
    send_transfer_from(ledger, from, to, amount, key)
        .await
        .into_result()
}

/// Transfers tokens from a canister-owned subaccount via ICRC-1
/// `transfer`, once, like [`transfer_from`]. Used where the record is
/// elsewhere: the escrow fee collection (the subaccount balance) and
/// the treasury withdrawal (the controller's own `created_at_time`).
///
/// Returns the ledger block index on success, also when the ledger
/// answers `Duplicate`.
pub async fn transfer(
    ledger: Principal,
    from_subaccount: Option<Vec<u8>>,
    to: Account,
    amount: u128,
    key: TransferKey,
) -> Result<u128, EscrowError> {
    send_transfer(ledger, from_subaccount, to, amount, key)
        .await
        .into_result()
}

/// Sends `leg` of deal `deal_id` so that no retry can pay it twice,
/// and returns its block index.
///
/// `from` is the account to pull from with `icrc2_transfer_from` (into
/// the deal subaccount, which must be `to`); `None` sends `amount` out
/// of the deal subaccount with `icrc1_transfer`. The caller holds the
/// deal's lock and stores the block index it gets back in the same
/// message.
///
/// The first attempt of a leg is recorded on the deal
/// (`Deal.pending_transfer`) before it goes out: amount, accounts,
/// memo and `created_at_time`, taken then, plus the subaccount balance
/// read just before. While the record is there, a retry of the same
/// leg (same `leg`, `from` and `to`) resends exactly that transaction,
/// whatever `amount` the caller computes now, so the ledger answers
/// `Duplicate` if the first attempt landed. The fee is left to the
/// ledger (`fee: None`) for the same reason: the ledger checks an
/// explicit fee before it looks for a duplicate, so after a fee change
/// a resend with the old fee would get `BadFee` even when the first
/// attempt landed. The record is dropped once the outcome is known:
/// when the leg landed (the caller stores the block), and when the
/// ledger proves it did not (see [`Attempt::NotLanded`]).
///
/// `TooOld`, or a record left by another leg, means the ledger can no
/// longer tell whether the recorded attempt landed. The subaccount
/// balance decides ([`recorded_transfer_landed`]): if it did not, the
/// record is dropped and the leg sent anew with a fresh time; if it
/// did, nothing is sent and the error says so. That leaves the deal
/// waiting on a check by hand, the price of never paying twice.
pub async fn send_deal_transfer(
    deal_id: DealId,
    leg: TransferLeg,
    from: Option<Account>,
    to: Account,
    amount: u128,
) -> Result<u128, EscrowError> {
    send_leg(deal_id, leg, from, to, amount, false, PayoutSize::Exact)
        .await
        .map(|(block_index, _)| block_index)
}

/// How [`send_deal_payout`] sizes a payout when it first sends it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PayoutSize {
    /// The amount the caller computed.
    Exact,
    /// The amount the caller computed, but never more than the deal
    /// subaccount holds less one ledger fee. For the payout that
    /// empties the deal: it is computed from fees recorded earlier,
    /// and a wrong record must not make it ask for more than is there,
    /// which the ledger would refuse on every retry.
    AtMostBalance,
}

/// A payout [`send_deal_payout`] landed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PaidTransfer {
    pub block_index: u128,
    /// The ledger fee the transfer paid: the one read just before the
    /// attempt that landed it, taken from the record when a resend was
    /// answered with `Duplicate`.
    pub ledger_fee: u128,
}

/// Sends `leg` of deal `deal_id` out of the deal subaccount like
/// [`send_deal_transfer`], for a flow that accounts for the ledger fee
/// each of its transfers paid.
///
/// The ledger fee is read just before each attempt, not once by the
/// caller: the fee may change while a flow awaits its earlier
/// transfers. The fee read for the first attempt of the leg is recorded
/// with it. When a retry resends that attempt and the ledger answers
/// `Duplicate`, the fee returned is the recorded one, the fee the
/// landed attempt paid; when the resend itself lands (the first
/// attempt never reached the ledger), it is the fee read for the
/// resend. A record written before the fee was kept falls back to the
/// fee read now.
///
/// `size` applies when the leg is first sent; a resend sends the
/// recorded amount, as always.
pub async fn send_deal_payout(
    deal_id: DealId,
    leg: TransferLeg,
    to: Account,
    amount: u128,
    size: PayoutSize,
) -> Result<PaidTransfer, EscrowError> {
    let (block_index, ledger_fee) = send_leg(deal_id, leg, None, to, amount, true, size).await?;
    Ok(PaidTransfer {
        block_index,
        // Always `Some` here: `send_leg` reads the fee for every
        // attempt of a fee-aware leg.
        ledger_fee: ledger_fee.unwrap_or_default(),
    })
}

/// The amount of a payout out of a subaccount holding `balance`:
/// `amount`, but no more than `balance` less the `ledger_fee` the
/// transfer itself costs, or `None` when that leaves nothing to send.
#[must_use]
pub fn payout_within_balance(amount: u128, balance: u128, ledger_fee: u128) -> Option<u128> {
    Some(amount.min(balance.saturating_sub(ledger_fee))).filter(|amount| *amount > 0)
}

/// The body of [`send_deal_transfer`] and [`send_deal_payout`]. Returns
/// the block index and, when `fee_aware`, the ledger fee the landed
/// transaction paid (see [`send_deal_payout`]).
async fn send_leg(
    deal_id: DealId,
    leg: TransferLeg,
    from: Option<Account>,
    to: Account,
    amount: u128,
    fee_aware: bool,
    size: PayoutSize,
) -> Result<(u128, Option<u128>), EscrowError> {
    let deal = get_deal(deal_id).ok_or(EscrowError::NotFound)?;
    let ledger = deal.asset.as_icrc()?;
    let deal_account = deal_account(&deal);

    let mut resend = match deal.pending_transfer {
        Some(pending) if pending.leg == leg && pending.from == from && pending.to == to => {
            Some(pending)
        }
        Some(other) => {
            settle_unanswered(ledger, deal_id, &deal_account, &other, leg).await?;
            None
        }
        None => None,
    };

    // At most twice: a resend the ledger refuses as `TooOld`, when the
    // balance shows it never landed, is followed by one fresh attempt.
    for _ in 0..2 {
        let ledger_fee = if fee_aware {
            Some(fee(ledger).await?)
        } else {
            None
        };
        let (pending, fresh) = if let Some(pending) = resend.take() {
            (pending, false)
        } else {
            let deal_balance_before = balance_of(ledger, deal_account.clone()).await?;
            let amount = match (size, ledger_fee) {
                (PayoutSize::AtMostBalance, Some(fee)) => {
                    payout_within_balance(amount, deal_balance_before, fee).ok_or_else(|| {
                        EscrowError::TransferFailed(format!(
                            "the deal subaccount holds {deal_balance_before}, nothing above the \
                             ledger fee {fee}"
                        ))
                    })?
                }
                _ => amount,
            };
            let pending = PendingTransfer {
                leg,
                from: from.clone(),
                to: to.clone(),
                amount,
                created_at_time: time(),
                deal_balance_before,
                ledger_fee,
            };
            set_pending_transfer(deal_id, Some(pending.clone()))?;
            (pending, true)
        };

        let key = TransferKey::for_deal(deal_id, leg, pending.created_at_time);
        let attempt = match pending.from.clone() {
            Some(from) => {
                send_transfer_from(ledger, from, pending.to.clone(), pending.amount, key).await
            }
            None => {
                send_transfer(
                    ledger,
                    deal_account.subaccount.clone(),
                    pending.to.clone(),
                    pending.amount,
                    key,
                )
                .await
            }
        };

        match attempt {
            Attempt::Landed(block_index) => {
                set_pending_transfer(deal_id, None)?;
                return Ok((block_index, ledger_fee));
            }
            Attempt::Duplicate(block_index) => {
                set_pending_transfer(deal_id, None)?;
                return Ok((block_index, pending.ledger_fee.or(ledger_fee)));
            }
            Attempt::NotLanded {
                error,
                earlier_ruled_out,
            } => {
                if fresh || earlier_ruled_out {
                    set_pending_transfer(deal_id, None)?;
                }
                return Err(error);
            }
            Attempt::Unknown(error) => return Err(error),
            Attempt::TooOld => {
                let balance_now = balance_of(ledger, deal_account.clone()).await?;
                if recorded_transfer_landed(&pending, balance_now) {
                    return Err(landed_unconfirmed(&pending));
                }
                set_pending_transfer(deal_id, None)?;
            }
        }
    }
    Err(EscrowError::TransferFailed("TooOld".to_owned()))
}

/// Deals with a record left by a leg other than `next`, before `next`
/// is sent. Resending it is not an option: the flow that owned it may
/// not want it any more. If the balance shows it never landed, the
/// record is dropped; otherwise `next` must wait.
async fn settle_unanswered(
    ledger: Principal,
    deal_id: DealId,
    deal_account: &Account,
    pending: &PendingTransfer,
    next: TransferLeg,
) -> Result<(), EscrowError> {
    let balance_now = balance_of(ledger, deal_account.clone()).await?;
    if recorded_transfer_landed(pending, balance_now) {
        return Err(EscrowError::InvalidState {
            expected: format!("the {:?} transfer to finish", pending.leg),
            actual: format!("{next:?} transfer"),
        });
    }
    set_pending_transfer(deal_id, None)
}

fn set_pending_transfer(
    deal_id: DealId,
    pending: Option<PendingTransfer>,
) -> Result<(), EscrowError> {
    with_deal(deal_id, |deal| deal.pending_transfer = pending).ok_or(EscrowError::NotFound)
}

fn landed_unconfirmed(pending: &PendingTransfer) -> EscrowError {
    EscrowError::TransferFailed(format!(
        "the {:?} transfer sent at {} is past the ledger's transaction window and the deal \
         balance shows it landed; it stays recorded and needs a check by hand",
        pending.leg, pending.created_at_time
    ))
}

/// Whether the recorded attempt landed, judged from the deal
/// subaccount balance now against the one read just before it.
///
/// Only that attempt can have moved the canister's own funds of the
/// deal in between: the deal's legs run one at a time under its lock,
/// a new leg is held back while another is recorded, and the escrow
/// fee collection skips a deal with a record. Anyone else can only
/// add to the subaccount. So:
///
/// - out of the subaccount, it landed if the balance went down. A deposit by someone else at least
///   as large as the transfer hides it, and the leg is sent again out of that deposit.
/// - into the subaccount, it landed if the balance grew by the amount. A deposit by someone else of
///   that size passes for it, and the leg is not sent again: nothing is pulled twice.
#[must_use]
pub fn recorded_transfer_landed(pending: &PendingTransfer, balance_now: u128) -> bool {
    match pending.from {
        None => balance_now < pending.deal_balance_before,
        Some(_) => balance_now >= pending.deal_balance_before.saturating_add(pending.amount),
    }
}

/// Queries `icrc1_balance_of(account)` on `ledger`. Returns the
/// token balance of the requested account on that ledger.
///
/// Used by `services::admin::treasury_balance` to surface the
/// canister-owned treasury subaccount's balance to controllers.
pub async fn balance_of(ledger: Principal, account: Account) -> Result<u128, EscrowError> {
    let response = Call::unbounded_wait(ledger, "icrc1_balance_of")
        .with_args(&(account,))
        .await
        .map_err(|e| EscrowError::LedgerError(format!("{e:?}")))?;

    let (balance,): (Nat,) = response
        .candid_tuple()
        .map_err(|e| EscrowError::LedgerError(format!("icrc1_balance_of decode failed: {e:?}")))?;

    nat_to_u128(&balance)
}

/// Queries `icrc1_fee` on `ledger`. Returns the per-transfer fee
/// (in token units) the ledger will charge on subsequent
/// `icrc1_transfer` / `icrc2_transfer_from` calls.
///
/// Used by `services::disputes::finalize` to size the prevailing-party
/// payout so the per-arbitrator transfers' ledger fees are absorbed by
/// the prevailing party rather than coming out of each arbitrator's
/// fee slice.
pub async fn fee(ledger: Principal) -> Result<u128, EscrowError> {
    let response = Call::unbounded_wait(ledger, "icrc1_fee")
        .await
        .map_err(|e| EscrowError::LedgerError(format!("{e:?}")))?;

    let (fee_nat,): (Nat,) = response
        .candid_tuple()
        .map_err(|e| EscrowError::LedgerError(format!("icrc1_fee decode failed: {e:?}")))?;

    nat_to_u128(&fee_nat)
}

/// Queries `icrc1_metadata` on `ledger` and reads the token's symbol,
/// name, decimals and transfer fee from it. These belong to the ledger
/// and can change, so they are read when a deal is created and never
/// stored anywhere but on that deal.
pub async fn token_metadata(ledger: Principal) -> Result<TokenMetadata, EscrowError> {
    let response = Call::unbounded_wait(ledger, "icrc1_metadata")
        .await
        .map_err(|e| EscrowError::LedgerError(format!("{e:?}")))?;

    let (entries,): (Vec<(String, MetadataValue)>,) = response
        .candid_tuple()
        .map_err(|e| EscrowError::LedgerError(format!("icrc1_metadata decode failed: {e:?}")))?;

    parse_token_metadata(&entries)
}

/// Reads the four ICRC-1 standard keys out of an `icrc1_metadata`
/// reply. A missing or mistyped key is a `LedgerError`: every listed
/// ledger publishes them.
pub fn parse_token_metadata(
    entries: &[(String, MetadataValue)],
) -> Result<TokenMetadata, EscrowError> {
    let find = |key: &str| {
        entries
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, value)| value)
            .ok_or_else(|| EscrowError::LedgerError(format!("icrc1_metadata lacks {key}")))
    };
    let text = |key: &str| match find(key)? {
        MetadataValue::Text(value) => Ok(value.clone()),
        _ => Err(EscrowError::LedgerError(format!("{key} is not text"))),
    };
    let nat = |key: &str| match find(key)? {
        MetadataValue::Nat(value) => {
            nat_to_u128(value).map_err(|_| EscrowError::LedgerError(format!("{key} exceeds u128")))
        }
        _ => Err(EscrowError::LedgerError(format!("{key} is not a nat"))),
    };

    let decimals = u8::try_from(nat("icrc1:decimals")?)
        .map_err(|_| EscrowError::LedgerError("icrc1:decimals exceeds u8".to_owned()))?;
    Ok(TokenMetadata {
        token: TokenSnapshot {
            symbol: text("icrc1:symbol")?,
            name: text("icrc1:name")?,
            decimals,
        },
        fee: nat("icrc1:fee")?,
    })
}

/// Calls the IC management canister to obtain 32 bytes of cryptographic randomness.
pub async fn raw_rand() -> Result<(Vec<u8>,), EscrowError> {
    let response = Call::unbounded_wait(Principal::management_canister(), "raw_rand")
        .await
        .map_err(|e| EscrowError::LedgerError(format!("{e:?}")))?;

    response
        .candid_tuple()
        .map_err(|e| EscrowError::LedgerError(format!("raw_rand decode failed: {e:?}")))
}

/// Draws `count` independent random numbers. One `raw_rand` reply holds
/// four, so a larger `count` takes more calls.
pub async fn random_numbers(count: usize) -> Result<Vec<u64>, EscrowError> {
    let mut numbers = Vec::with_capacity(count);
    while numbers.len() < count {
        let (random_bytes,) = raw_rand().await?;
        numbers.extend(numbers_in(&random_bytes));
    }
    numbers.truncate(count);
    Ok(numbers)
}

fn numbers_in(bytes: &[u8]) -> impl Iterator<Item = u64> + '_ {
    bytes
        .chunks_exact(8)
        .map(|chunk| chunk.iter().fold(0, |n, byte| (n << 8) | u64::from(*byte)))
}

/// What a transfer of a whole `balance` can send once the ledger takes
/// its `ledger_fee`, or `None` when the balance does not cover more
/// than the fee. Sending this amount leaves the account empty, so a
/// second pass over the same account finds nothing to move.
#[must_use]
pub fn amount_after_fee(balance: u128, ledger_fee: u128) -> Option<u128> {
    balance.checked_sub(ledger_fee).filter(|amount| *amount > 0)
}

fn nat_to_u128(nat: &Nat) -> Result<u128, EscrowError> {
    u128::try_from(&nat.0)
        .map_err(|_| EscrowError::LedgerError("Block index exceeds u128".to_owned()))
}

#[cfg(test)]
mod tests {
    use candid::{Nat, Principal};

    use super::{
        amount_after_fee, nat_to_u128, numbers_in, parse_token_metadata, payout_within_balance,
        recorded_transfer_landed, transfer_attempt, transfer_from_attempt, Attempt, TokenMetadata,
        TransferKey,
    };
    use crate::{
        api::deals::errors::EscrowError,
        types::{
            deal::TokenSnapshot,
            ledger_types::{
                Account, MetadataValue, PendingTransfer, TransferError, TransferFromError,
                TransferLeg,
            },
        },
    };

    #[test]
    fn a_deal_memo_names_the_leg_then_the_deal() {
        let key = TransferKey::for_deal(0x0102, TransferLeg::SettlementPayout, 7);
        assert_eq!(key.created_at_time, 7);
        assert_eq!(key.memo, vec![5, 0, 0, 0, 0, 0, 0, 0x01, 0x02]);
        assert!(
            key.memo.len() <= 32,
            "ICRC ledgers cap the memo at 32 bytes"
        );
    }

    #[test]
    fn two_legs_of_one_deal_have_different_memos() {
        let payout = TransferKey::for_deal(1, TransferLeg::RefundPayout, 7);
        let reserve = TransferKey::for_deal(1, TransferLeg::RefundReserveReturn, 7);
        assert_ne!(payout, reserve);
    }

    #[test]
    fn a_treasury_withdrawal_memo_is_its_leg_code() {
        assert_eq!(TransferKey::for_treasury_withdrawal(7).memo, vec![15]);
    }

    #[test]
    fn a_duplicate_is_the_block_of_the_attempt_that_landed() {
        assert_eq!(transfer_attempt(Ok(Nat::from(4_u32))), Attempt::Landed(4));
        assert_eq!(
            transfer_attempt(Err(TransferError::Duplicate {
                duplicate_of: Nat::from(3_u32)
            })),
            Attempt::Duplicate(3)
        );
        assert_eq!(
            transfer_from_attempt(Err(TransferFromError::Duplicate {
                duplicate_of: Nat::from(3_u32)
            })),
            Attempt::Duplicate(3)
        );
    }

    #[test]
    fn too_old_is_neither_landed_nor_refused() {
        assert_eq!(
            transfer_attempt(Err(TransferError::TooOld)),
            Attempt::TooOld
        );
        assert_eq!(
            transfer_from_attempt(Err(TransferFromError::TooOld)),
            Attempt::TooOld
        );
    }

    #[test]
    fn only_a_refusal_after_the_duplicate_check_rules_out_an_earlier_attempt() {
        let rules_out = |attempt: Attempt| match attempt {
            Attempt::NotLanded {
                earlier_ruled_out, ..
            } => earlier_ruled_out,
            other => panic!("not a refusal: {other:?}"),
        };
        assert!(rules_out(transfer_attempt(Err(
            TransferError::InsufficientFunds {
                balance: Nat::from(0_u32)
            }
        ))));
        assert!(rules_out(transfer_from_attempt(Err(
            TransferFromError::InsufficientAllowance {
                allowance: Nat::from(0_u32)
            }
        ))));
        // The ledger checks an explicit fee before it looks for a
        // duplicate, so `BadFee` says nothing about an earlier attempt.
        assert!(!rules_out(transfer_attempt(Err(TransferError::BadFee {
            expected_fee: Nat::from(1_u32)
        }))));
        assert!(!rules_out(transfer_attempt(Err(
            TransferError::TemporarilyUnavailable
        ))));
    }

    #[test]
    fn a_refusal_is_a_transfer_failure() {
        assert!(matches!(
            transfer_attempt(Err(TransferError::TemporarilyUnavailable)).into_result(),
            Err(EscrowError::TransferFailed(_))
        ));
    }

    fn pending(from: Option<Account>) -> PendingTransfer {
        let account = Account::of(Principal::from_slice(&[1]));
        PendingTransfer {
            leg: TransferLeg::RefundPayout,
            from,
            to: account,
            amount: 300,
            created_at_time: 7,
            deal_balance_before: 1_000,
            ledger_fee: None,
        }
    }

    #[test]
    fn a_transfer_out_landed_when_the_balance_went_down() {
        let out = pending(None);
        assert!(recorded_transfer_landed(&out, 690));
        assert!(recorded_transfer_landed(&out, 999));
        assert!(!recorded_transfer_landed(&out, 1_000));
        assert!(!recorded_transfer_landed(&out, 1_500));
    }

    #[test]
    fn a_pull_in_landed_when_the_balance_grew_by_its_amount() {
        let pull = pending(Some(Account::of(Principal::from_slice(&[2]))));
        assert!(recorded_transfer_landed(&pull, 1_300));
        assert!(recorded_transfer_landed(&pull, 1_400));
        assert!(!recorded_transfer_landed(&pull, 1_299));
        assert!(!recorded_transfer_landed(&pull, 1_000));
    }

    fn entries() -> Vec<(String, MetadataValue)> {
        vec![
            (
                "icrc1:symbol".to_owned(),
                MetadataValue::Text("ckETH".to_owned()),
            ),
            (
                "icrc1:name".to_owned(),
                MetadataValue::Text("ckETH".to_owned()),
            ),
            (
                "icrc1:decimals".to_owned(),
                MetadataValue::Nat(Nat::from(18_u32)),
            ),
            (
                "icrc1:fee".to_owned(),
                MetadataValue::Nat(Nat::from(2_000_000_000_000_u64)),
            ),
            (
                "icrc1:logo".to_owned(),
                MetadataValue::Text("data:...".to_owned()),
            ),
        ]
    }

    #[test]
    fn reads_the_four_standard_keys() {
        assert_eq!(
            parse_token_metadata(&entries()),
            Ok(TokenMetadata {
                token: TokenSnapshot {
                    symbol: "ckETH".to_owned(),
                    name: "ckETH".to_owned(),
                    decimals: 18,
                },
                fee: 2_000_000_000_000,
            })
        );
    }

    #[test]
    fn refuses_a_reply_without_a_standard_key() {
        let without_decimals: Vec<_> = entries()
            .into_iter()
            .filter(|(key, _)| key != "icrc1:decimals")
            .collect();
        assert_eq!(
            parse_token_metadata(&without_decimals),
            Err(EscrowError::LedgerError(
                "icrc1_metadata lacks icrc1:decimals".to_owned()
            ))
        );
    }

    #[test]
    fn refuses_a_key_of_the_wrong_type() {
        let mut wrong = entries();
        wrong[0].1 = MetadataValue::Nat(Nat::from(1_u32));
        assert!(parse_token_metadata(&wrong).is_err());
    }

    #[test]
    fn refuses_a_number_too_large_with_its_key() {
        let mut huge = entries();
        huge[3].1 = MetadataValue::Nat(Nat::from(u128::MAX) + 1_u128);
        assert_eq!(
            parse_token_metadata(&huge),
            Err(EscrowError::LedgerError(
                "icrc1:fee exceeds u128".to_owned()
            ))
        );
    }

    #[test]
    fn amount_after_fee_sends_the_balance_minus_the_fee() {
        assert_eq!(amount_after_fee(25_000_000, 10_000), Some(24_990_000));
        assert_eq!(amount_after_fee(10_001, 10_000), Some(1));
    }

    #[test]
    fn amount_after_fee_moves_nothing_the_fee_would_eat() {
        assert_eq!(amount_after_fee(0, 10_000), None);
        assert_eq!(amount_after_fee(9_999, 10_000), None);
        assert_eq!(amount_after_fee(10_000, 10_000), None);
    }

    #[test]
    fn amount_after_fee_with_no_fee_sends_any_balance() {
        assert_eq!(amount_after_fee(0, 0), None);
        assert_eq!(amount_after_fee(1, 0), Some(1));
    }

    #[test]
    fn a_payout_within_the_balance_is_sent_as_computed() {
        assert_eq!(payout_within_balance(900, 1_000, 100), Some(900));
        assert_eq!(payout_within_balance(500, 1_000, 100), Some(500));
    }

    #[test]
    fn a_payout_above_the_balance_is_cut_to_the_balance_less_its_fee() {
        // A recorded panel fee lower than the one paid makes the
        // computed payout too large: it is cut to what the transfer can
        // move, so the ledger does not refuse it on every retry.
        assert_eq!(payout_within_balance(905, 1_000, 100), Some(900));
        assert_eq!(payout_within_balance(u128::MAX, 1_000, 0), Some(1_000));
    }

    #[test]
    fn a_payout_the_fee_would_eat_is_not_sent() {
        assert_eq!(payout_within_balance(900, 100, 100), None);
        assert_eq!(payout_within_balance(900, 50, 100), None);
        assert_eq!(payout_within_balance(0, 1_000, 100), None);
    }

    #[test]
    fn nat_to_u128_takes_every_u128_and_nothing_above() {
        assert_eq!(nat_to_u128(&Nat::from(0_u128)).ok(), Some(0));
        assert_eq!(nat_to_u128(&Nat::from(u128::MAX)).ok(), Some(u128::MAX));
        assert!(nat_to_u128(&(Nat::from(u128::MAX) + 1_u128)).is_err());
    }

    #[test]
    fn a_random_reply_holds_four_different_numbers() {
        let bytes: Vec<u8> = (0..32).collect();
        assert_eq!(
            numbers_in(&bytes).collect::<Vec<_>>(),
            [
                0x0001_0203_0405_0607,
                0x0809_0a0b_0c0d_0e0f,
                0x1011_1213_1415_1617,
                0x1819_1a1b_1c1d_1e1f,
            ]
        );
    }
}

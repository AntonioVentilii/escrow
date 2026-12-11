use candid::{Nat, Principal};
use ic_cdk::call::Call;

use crate::{
    api::deals::errors::EscrowError,
    types::{
        deal::{DealId, TokenSnapshot},
        ledger_types::{
            Account, MetadataValue, TransferArg, TransferError, TransferFromArgs, TransferFromError,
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

/// The transaction window of the ICRC ledgers the canister accepts
/// (ICP and the ICRC-1 ledger suite behind ckBTC, ckETH and ckUSDC):
/// inside it a transaction sent again with the same arguments is
/// answered `Duplicate`, and a `created_at_time` older than it is
/// refused as `TooOld`.
pub const LEDGER_TX_WINDOW_NS: u64 = 24 * 60 * 60 * 1_000_000_000;

/// How long a deal reuses the `created_at_time` recorded for its
/// transfers (see [`reusable_created_at_time`]). Stopping an hour
/// short of [`LEDGER_TX_WINDOW_NS`] leaves room for the clocks of two
/// subnets and for a call that waits in a queue.
pub const CREATED_AT_TIME_REUSE_NS: u64 = LEDGER_TX_WINDOW_NS - 60 * 60 * 1_000_000_000;

/// Which transfer of the canister a ledger transaction is.
///
/// Its code opens the memo of the transaction, so two transfers of
/// one deal sent with the same `created_at_time` stay different
/// transactions for the ledger, and whoever reads the ledger sees the
/// deal and the step a transaction belongs to. The same economic leg
/// keeps the same code whichever flow sends it (a tip refunded by the
/// expiry sweep or by `reclaim_deal`), so the ledger deduplicates it
/// across those flows too.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransferLeg {
    /// The creator's deposit into the deal subaccount at `create_deal`.
    CreatorDeposit,
    /// The creation fee pulled into the treasury at `create_deal`.
    CreationFee,
    /// The creator's deposit sent back when the creation fee could not
    /// be pulled.
    CreatorDepositReturn,
    /// The counterparty's deposit at `consent_deal`.
    CounterpartyDeposit,
    /// What the recipient receives when the deal settles.
    SettlementPayout,
    /// The payer's reserve sent back when the deal settles.
    SettlementReserveReturn,
    /// What the payer receives when the deal is refunded or aborted.
    RefundPayout,
    /// The recipient's reserve sent back when the deal is refunded or
    /// aborted.
    RefundReserveReturn,
    /// The payer's deposit sent back when a `Created` deal is
    /// cancelled or rejected.
    PayerDepositReturn,
    /// The recipient's reserve sent back when a `Created` deal is
    /// cancelled or rejected.
    RecipientDepositReturn,
    /// One panel member's share of the arbitration fee.
    ArbitratorFee,
    /// The non-prevailing party's share of the reserve the panel was
    /// not paid.
    UnusedReserveReturn,
    /// What the prevailing party receives when a dispute resolves.
    DisputePayout,
    /// What a concluded deal left in its subaccount, moved to the
    /// treasury.
    EscrowFeeCollection,
    /// A controller's withdrawal from the treasury.
    TreasuryWithdrawal,
}

impl TransferLeg {
    /// The first byte of the memo. Never renumber a leg: the code is
    /// written on the ledger for good.
    #[must_use]
    pub const fn code(self) -> u8 {
        match self {
            Self::CreatorDeposit => 1,
            Self::CreationFee => 2,
            Self::CreatorDepositReturn => 3,
            Self::CounterpartyDeposit => 4,
            Self::SettlementPayout => 5,
            Self::SettlementReserveReturn => 6,
            Self::RefundPayout => 7,
            Self::RefundReserveReturn => 8,
            Self::PayerDepositReturn => 9,
            Self::RecipientDepositReturn => 10,
            Self::ArbitratorFee => 11,
            Self::UnusedReserveReturn => 12,
            Self::DisputePayout => 13,
            Self::EscrowFeeCollection => 14,
            Self::TreasuryWithdrawal => 15,
        }
    }
}

/// The `created_at_time` and memo of an outgoing transfer.
///
/// The ledger deduplicates a transaction sent again with the same
/// arguments, these two included, inside its transaction window. A
/// retry of a transfer must therefore carry the same key as the first
/// attempt: then, if the first attempt landed and only its reply was
/// lost, the ledger answers `Duplicate` instead of paying twice.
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

/// The `created_at_time` a deal's next transfer carries, given the
/// one `recorded` on the deal and the time `now`.
///
/// The recorded time is reused while it is less than
/// [`CREATED_AT_TIME_REUSE_NS`] old, so a retry within the ledger's
/// window sends the same transaction and cannot pay twice. Past that
/// the ledger would refuse it as `TooOld`, so a fresh time is taken
/// and the ledger can no longer deduplicate against the earlier
/// attempt. That is safe only when the earlier attempt is known to
/// have failed, which is the usual case: calls wait for their reply
/// (`unbounded_wait`), so an outcome stays unknown only when the
/// canister traps after the transfer, and the flows that retry on
/// their own (the expiry sweep, the dispute auto-finalize) come back
/// within minutes. A time in the future of `now` cannot come from
/// this canister's clock and is replaced too.
#[must_use]
pub fn reusable_created_at_time(recorded: Option<u64>, now: u64) -> u64 {
    match recorded {
        Some(time) if time <= now && now - time < CREATED_AT_TIME_REUSE_NS => time,
        _ => now,
    }
}

/// Transfers tokens from `from` to `to` via ICRC-2 `transfer_from`.
///
/// The escrow canister must have been approved as spender beforehand.
/// Returns the ledger block index on success, also when the ledger
/// answers that the same transaction already landed (see
/// [`TransferKey`]).
pub async fn transfer_from(
    ledger: Principal,
    from: Account,
    to: Account,
    amount: u128,
    key: TransferKey,
) -> Result<u128, EscrowError> {
    let args = TransferFromArgs {
        spender_subaccount: None,
        from,
        to,
        amount: Nat::from(amount),
        fee: None,
        memo: Some(key.memo),
        created_at_time: Some(key.created_at_time),
    };

    let response = Call::unbounded_wait(ledger, "icrc2_transfer_from")
        .with_args(&(args,))
        .await
        .map_err(|e| EscrowError::LedgerError(format!("{e:?}")))?;

    let (inner_result,): (Result<Nat, TransferFromError>,) = response
        .candid_tuple()
        .map_err(|e| EscrowError::LedgerError(format!("{e:?}")))?;

    transfer_from_block_index(inner_result)
}

/// Transfers tokens from a canister-owned subaccount via ICRC-1 `transfer`.
///
/// Used for settlement (to recipient) and refund (back to payer).
/// Returns the ledger block index on success, also when the ledger
/// answers that the same transaction already landed (see
/// [`TransferKey`]).
pub async fn transfer(
    ledger: Principal,
    from_subaccount: Option<Vec<u8>>,
    to: Account,
    amount: u128,
    key: TransferKey,
) -> Result<u128, EscrowError> {
    let args = TransferArg {
        from_subaccount,
        to,
        amount: Nat::from(amount),
        fee: None,
        memo: Some(key.memo),
        created_at_time: Some(key.created_at_time),
    };

    let response = Call::unbounded_wait(ledger, "icrc1_transfer")
        .with_args(&(args,))
        .await
        .map_err(|e| EscrowError::LedgerError(format!("{e:?}")))?;

    let (inner_result,): (Result<Nat, TransferError>,) = response
        .candid_tuple()
        .map_err(|e| EscrowError::LedgerError(format!("{e:?}")))?;

    transfer_block_index(inner_result)
}

/// The block index an `icrc1_transfer` reply stands for. `Duplicate`
/// means an earlier attempt of the same transaction landed, so it is
/// that attempt's block, not an error.
fn transfer_block_index(reply: Result<Nat, TransferError>) -> Result<u128, EscrowError> {
    match reply {
        Ok(block_index)
        | Err(TransferError::Duplicate {
            duplicate_of: block_index,
        }) => nat_to_u128(&block_index),
        Err(e) => Err(EscrowError::TransferFailed(format!("{e:?}"))),
    }
}

/// Same as [`transfer_block_index`] for an `icrc2_transfer_from` reply.
fn transfer_from_block_index(reply: Result<Nat, TransferFromError>) -> Result<u128, EscrowError> {
    match reply {
        Ok(block_index)
        | Err(TransferFromError::Duplicate {
            duplicate_of: block_index,
        }) => nat_to_u128(&block_index),
        Err(e) => Err(EscrowError::TransferFailed(format!("{e:?}"))),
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

fn nat_to_u128(nat: &Nat) -> Result<u128, EscrowError> {
    u128::try_from(&nat.0)
        .map_err(|_| EscrowError::LedgerError("Block index exceeds u128".to_owned()))
}

#[cfg(test)]
mod tests {
    use candid::Nat;

    use super::{
        nat_to_u128, parse_token_metadata, reusable_created_at_time, transfer_block_index,
        transfer_from_block_index, TokenMetadata, TransferKey, TransferLeg,
        CREATED_AT_TIME_REUSE_NS,
    };
    use crate::{
        api::deals::errors::EscrowError,
        types::{
            deal::TokenSnapshot,
            ledger_types::{MetadataValue, TransferError, TransferFromError},
        },
    };

    #[test]
    fn a_recorded_time_is_reused_inside_the_window() {
        let recorded = 1_000;
        assert_eq!(reusable_created_at_time(Some(recorded), recorded), recorded);
        assert_eq!(
            reusable_created_at_time(Some(recorded), recorded + CREATED_AT_TIME_REUSE_NS - 1),
            recorded
        );
    }

    #[test]
    fn a_fresh_time_is_taken_past_the_window_or_without_a_record() {
        let recorded = 1_000;
        let late = recorded + CREATED_AT_TIME_REUSE_NS;
        assert_eq!(reusable_created_at_time(Some(recorded), late), late);
        assert_eq!(reusable_created_at_time(None, late), late);
    }

    #[test]
    fn a_recorded_time_ahead_of_now_is_replaced() {
        assert_eq!(reusable_created_at_time(Some(2_000), 1_000), 1_000);
    }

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
    fn a_duplicate_transfer_is_the_block_of_the_first_attempt() {
        assert_eq!(transfer_block_index(Ok(Nat::from(4_u32))), Ok(4));
        assert_eq!(
            transfer_block_index(Err(TransferError::Duplicate {
                duplicate_of: Nat::from(3_u32)
            })),
            Ok(3)
        );
        assert!(matches!(
            transfer_block_index(Err(TransferError::TooOld)),
            Err(EscrowError::TransferFailed(_))
        ));
    }

    #[test]
    fn a_duplicate_transfer_from_is_the_block_of_the_first_attempt() {
        assert_eq!(
            transfer_from_block_index(Err(TransferFromError::Duplicate {
                duplicate_of: Nat::from(3_u32)
            })),
            Ok(3)
        );
        assert!(matches!(
            transfer_from_block_index(Err(TransferFromError::InsufficientAllowance {
                allowance: Nat::from(0_u32)
            })),
            Err(EscrowError::TransferFailed(_))
        ));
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
    fn nat_to_u128_takes_every_u128_and_nothing_above() {
        assert_eq!(nat_to_u128(&Nat::from(0_u128)).ok(), Some(0));
        assert_eq!(nat_to_u128(&Nat::from(u128::MAX)).ok(), Some(u128::MAX));
        assert!(nat_to_u128(&(Nat::from(u128::MAX) + 1_u128)).is_err());
    }
}

use candid::{Nat, Principal};
use ic_cdk::call::Call;

use crate::{
    api::deals::errors::EscrowError,
    types::{
        deal::TokenSnapshot,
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

/// Transfers tokens from `from` to `to` via ICRC-2 `transfer_from`.
///
/// The escrow canister must have been approved as spender beforehand.
/// Returns the ledger block index on success.
pub async fn transfer_from(
    ledger: Principal,
    from: Account,
    to: Account,
    amount: u128,
) -> Result<u128, EscrowError> {
    let args = TransferFromArgs {
        spender_subaccount: None,
        from,
        to,
        amount: Nat::from(amount),
        fee: None,
        memo: None,
        created_at_time: None,
    };

    let response = Call::unbounded_wait(ledger, "icrc2_transfer_from")
        .with_args(&(args,))
        .await
        .map_err(|e| EscrowError::LedgerError(format!("{e:?}")))?;

    let (inner_result,): (Result<Nat, TransferFromError>,) = response
        .candid_tuple()
        .map_err(|e| EscrowError::LedgerError(format!("{e:?}")))?;

    match inner_result {
        Ok(block_index) => nat_to_u128(&block_index),
        Err(e) => Err(EscrowError::TransferFailed(format!("{e:?}"))),
    }
}

/// Transfers tokens from a canister-owned subaccount via ICRC-1 `transfer`.
///
/// Used for settlement (to recipient) and refund (back to payer).
/// Returns the ledger block index on success.
pub async fn transfer(
    ledger: Principal,
    from_subaccount: Option<Vec<u8>>,
    to: Account,
    amount: u128,
) -> Result<u128, EscrowError> {
    let args = TransferArg {
        from_subaccount,
        to,
        amount: Nat::from(amount),
        fee: None,
        memo: None,
        created_at_time: None,
    };

    let response = Call::unbounded_wait(ledger, "icrc1_transfer")
        .with_args(&(args,))
        .await
        .map_err(|e| EscrowError::LedgerError(format!("{e:?}")))?;

    let (inner_result,): (Result<Nat, TransferError>,) = response
        .candid_tuple()
        .map_err(|e| EscrowError::LedgerError(format!("{e:?}")))?;

    match inner_result {
        Ok(block_index) => nat_to_u128(&block_index),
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
    use candid::Nat;

    use super::{amount_after_fee, nat_to_u128, parse_token_metadata, TokenMetadata};
    use crate::{
        api::deals::errors::EscrowError,
        types::{deal::TokenSnapshot, ledger_types::MetadataValue},
    };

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
    fn nat_to_u128_takes_every_u128_and_nothing_above() {
        assert_eq!(nat_to_u128(&Nat::from(0_u128)).ok(), Some(0));
        assert_eq!(nat_to_u128(&Nat::from(u128::MAX)).ok(), Some(u128::MAX));
        assert!(nat_to_u128(&(Nat::from(u128::MAX) + 1_u128)).is_err());
    }
}

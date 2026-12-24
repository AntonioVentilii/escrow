use candid::{Nat, Principal};

use super::{
    amount_after_fee, nat_to_u128, parse_token_metadata, payout_within_balance,
    recorded_transfer_landed, transfer_attempt, transfer_from_attempt, Attempt, LegRequest,
    TokenMetadata, TransferKey,
};
use crate::{
    api::deals::errors::EscrowError,
    types::{
        deal::TokenSnapshot,
        ledger_types::{
            Account, MetadataValue, PendingTransfer, TransferError, TransferFromError, TransferLeg,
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
fn a_leg_retries_only_the_same_leg_between_the_same_accounts() {
    let account = |id: u8| Account::of(Principal::from_slice(&[id]));
    let earlier = pending(None);
    let request = |leg, from, to| LegRequest {
        leg,
        from,
        to,
        amount: 300,
        payout: None,
    };
    let refund = TransferLeg::RefundPayout;

    assert!(request(refund, None, account(1)).is_retry_of(&earlier));
    assert!(!request(refund, None, account(2)).is_retry_of(&earlier));
    assert!(!request(refund, Some(account(3)), account(1)).is_retry_of(&earlier));
    assert!(!request(TransferLeg::SettlementPayout, None, account(1)).is_retry_of(&earlier));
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

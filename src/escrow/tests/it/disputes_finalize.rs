//! What `finalize_dispute` refuses without a deal or a ledger. The whole flow is in
//! `disputes_money_flow/verdict.rs`.

use candid::Principal;
use escrow::api::{
    deals::errors::EscrowError,
    disputes::{params::FinalizeDisputeArgs, results::FinalizeDisputeResult},
};

use crate::utils::{
    pic_canister::PicCanisterTrait,
    setup::{escrow_alone, user},
};

#[test]
fn finalize_dispute_returns_dispute_not_found() {
    let (_pic, escrow) = escrow_alone();
    let result: FinalizeDisputeResult = escrow
        .update(
            user(1),
            "finalize_dispute",
            (FinalizeDisputeArgs {
                dispute_id: 9_999_999,
            },),
        )
        .expect("update call failed");
    match result {
        FinalizeDisputeResult::Err(EscrowError::DisputeNotFound) => {}
        other => panic!("wrong response: {other:?}"),
    }
}

#[test]
fn finalize_dispute_anonymous_caller_blocked() {
    let (_pic, escrow) = escrow_alone();
    let result: Result<FinalizeDisputeResult, String> = escrow.update(
        Principal::anonymous(),
        "finalize_dispute",
        (FinalizeDisputeArgs { dispute_id: 1 },),
    );
    let err = result.expect_err("anonymous should be rejected by guard");
    assert!(
        err.contains("Anonymous caller not authorised"),
        "got: {err}",
    );
}

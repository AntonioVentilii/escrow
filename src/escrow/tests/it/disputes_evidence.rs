//! What `submit_evidence` refuses without a deal or a ledger. The whole flow is in
//! `disputes_money_flow/proceedings.rs`.

use candid::Principal;
use escrow::api::{
    deals::errors::EscrowError,
    disputes::{params::SubmitEvidenceArgs, results::SubmitEvidenceResult},
};

use crate::utils::{
    pic_canister::{PicCanister, PicCanisterTrait},
    setup::{escrow_alone, user},
};

fn try_submit(
    escrow: &PicCanister,
    caller: Principal,
    args: SubmitEvidenceArgs,
) -> SubmitEvidenceResult {
    escrow
        .update(caller, "submit_evidence", (args,))
        .expect("submit_evidence call failed")
}

#[test]
fn submit_evidence_returns_dispute_not_found() {
    let (_pic, escrow) = escrow_alone();
    let result = try_submit(
        &escrow,
        user(1),
        SubmitEvidenceArgs {
            dispute_id: 9_999_999,
            note: Some("hello".to_owned()),
            artefact_url: None,
            artefact_sha256: None,
        },
    );
    match result {
        SubmitEvidenceResult::Err(EscrowError::DisputeNotFound) => {}
        other => panic!("wrong response: {other:?}"),
    }
}

#[test]
fn submit_evidence_rejects_empty_payload_at_canister_boundary() {
    let (_pic, escrow) = escrow_alone();
    // Even before reaching the dispute-not-found check, the validator
    // rejects empty evidence with `ValidationError`. This exercises the
    // canister-boundary length / shape validation end-to-end.
    let result = try_submit(
        &escrow,
        user(1),
        SubmitEvidenceArgs {
            dispute_id: 1,
            note: None,
            artefact_url: None,
            artefact_sha256: None,
        },
    );
    match result {
        SubmitEvidenceResult::Err(EscrowError::ValidationError(_)) => {}
        other => panic!("wrong response: {other:?}"),
    }
}

#[test]
fn submit_evidence_rejects_url_without_hash() {
    let (_pic, escrow) = escrow_alone();
    let result = try_submit(
        &escrow,
        user(1),
        SubmitEvidenceArgs {
            dispute_id: 1,
            note: None,
            artefact_url: Some("https://example.com/proof.pdf".to_owned()),
            artefact_sha256: None,
        },
    );
    match result {
        SubmitEvidenceResult::Err(EscrowError::ValidationError(msg)) => {
            assert!(msg.contains("supplied together"), "msg: {msg}");
        }
        other => panic!("wrong response: {other:?}"),
    }
}

#[test]
fn submit_evidence_rejects_short_hash() {
    let (_pic, escrow) = escrow_alone();
    let result = try_submit(
        &escrow,
        user(1),
        SubmitEvidenceArgs {
            dispute_id: 1,
            note: None,
            artefact_url: Some("https://example.com/x".to_owned()),
            artefact_sha256: Some(vec![0_u8; 16]),
        },
    );
    match result {
        SubmitEvidenceResult::Err(EscrowError::ValidationError(msg)) => {
            assert!(msg.contains("32 bytes"), "msg: {msg}");
        }
        other => panic!("wrong response: {other:?}"),
    }
}

#[test]
fn submit_evidence_rejects_oversized_note() {
    let (_pic, escrow) = escrow_alone();
    let huge = "x".repeat(5000);
    let result = try_submit(
        &escrow,
        user(1),
        SubmitEvidenceArgs {
            dispute_id: 1,
            note: Some(huge),
            artefact_url: None,
            artefact_sha256: None,
        },
    );
    match result {
        SubmitEvidenceResult::Err(EscrowError::EvidenceTooLarge { max }) => {
            assert_eq!(max, 4096);
        }
        other => panic!("wrong response: {other:?}"),
    }
}

#[test]
fn submit_evidence_rejects_oversized_artefact_url() {
    let (_pic, escrow) = escrow_alone();
    // 3000-byte URL exceeds the 2 KiB cap. Use a typed
    // `EvidenceTooLarge` variant matching the note-overflow shape
    // so callers can pattern-match all evidence size violations
    // uniformly; `max` indicates which limit was breached (2048 for
    // URL vs 4096 for note).
    let huge_url = format!("https://example.com/{}", "x".repeat(3000));
    let result = try_submit(
        &escrow,
        user(1),
        SubmitEvidenceArgs {
            dispute_id: 1,
            note: None,
            artefact_url: Some(huge_url),
            artefact_sha256: Some(vec![0_u8; 32]),
        },
    );
    match result {
        SubmitEvidenceResult::Err(EscrowError::EvidenceTooLarge { max }) => {
            assert_eq!(max, 2048);
        }
        other => panic!("wrong response: {other:?}"),
    }
}

#[test]
fn submit_evidence_takes_a_note_and_a_url_at_the_limit() {
    let (_pic, escrow) = escrow_alone();
    let result = try_submit(
        &escrow,
        user(1),
        SubmitEvidenceArgs {
            dispute_id: 1,
            note: Some("x".repeat(4096)),
            artefact_url: Some("x".repeat(2048)),
            artefact_sha256: Some(vec![0_u8; 32]),
        },
    );
    // The arguments pass, so the answer is about the dispute, which does not
    // exist here.
    assert!(
        matches!(
            result,
            SubmitEvidenceResult::Err(EscrowError::DisputeNotFound)
        ),
        "{result:?}"
    );
}

#[test]
fn submit_evidence_anonymous_caller_blocked() {
    let (_pic, escrow) = escrow_alone();
    let result: Result<SubmitEvidenceResult, String> = escrow.update(
        Principal::anonymous(),
        "submit_evidence",
        (SubmitEvidenceArgs {
            dispute_id: 1,
            note: Some("x".to_owned()),
            artefact_url: None,
            artefact_sha256: None,
        },),
    );
    let err = result.expect_err("anonymous should be rejected by guard");
    assert!(
        err.contains("Anonymous caller not authorised"),
        "got: {err}",
    );
}

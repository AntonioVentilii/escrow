//! What `create_deal` refuses before it takes any money.

use escrow::{
    api::deals::{errors::EscrowError, params::CreateDealArgs, results::CreateDealResult},
    types::deal::ExpiryPolicy,
};

use super::{far_future, payer_create_approval};
use crate::utils::{
    pic_canister::PicCanisterTrait,
    setup::{bound_deal_args, escrow_and_ledger, payer},
};

#[test]
fn create_deal_checks_its_arguments_before_any_money_moves() {
    let (pic, escrow, ledger) = escrow_and_ledger();
    let amount: u128 = 1_000_000_000;
    let approval = payer_create_approval(amount, ledger.fee);
    ledger.approve(payer(), escrow.canister_id(), approval);
    let before = ledger.balance_of_owner(payer());
    let valid = bound_deal_args(&ledger, amount, far_future(&pic));
    let refusal = |args: CreateDealArgs| {
        let result: CreateDealResult = escrow
            .update(payer(), "create_deal", (args,))
            .expect("create_deal call");
        match result {
            CreateDealResult::Ok(deal) => panic!("deal {} was created", deal.id),
            CreateDealResult::Err(error) => error,
        }
    };

    let expired = refusal(CreateDealArgs {
        expires_at_ns: 1,
        ..valid.clone()
    });
    assert_eq!(expired, EscrowError::InvalidExpiry);
    let long_title = refusal(CreateDealArgs {
        title: Some("x".repeat(201)),
        ..valid.clone()
    });
    assert!(matches!(long_title, EscrowError::MetadataTooLong { .. }));
    let tip_with_policy = refusal(CreateDealArgs {
        recipient: None,
        expiry_policy: Some(ExpiryPolicy::RefundToPayer),
        ..valid.clone()
    });
    assert!(matches!(tip_with_policy, EscrowError::ValidationError(_)));
    let too_small = refusal(CreateDealArgs {
        amount: 4 * ledger.fee,
        ..valid
    });
    assert!(matches!(too_small, EscrowError::AmountBelowMinimum { .. }));

    assert_eq!(ledger.balance_of_owner(payer()), before);
}

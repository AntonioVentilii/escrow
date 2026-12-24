//! The expiry sweep called by hand. What its timer and the dispute sweep do
//! on their own is in `disputes_money_flow`, with deals for them to end.

use escrow::api::deals::results::ProcessExpiredDealsResult;

use crate::utils::{
    pic_canister::PicCanisterTrait,
    setup::{escrow_alone, payer},
};

#[test]
fn process_expired_returns_empty_when_no_deals() {
    let (_pic, escrow) = escrow_alone();

    let result: ProcessExpiredDealsResult = escrow
        .update(payer(), "process_expired_deals", (10_u32,))
        .expect("update call failed");

    match result {
        ProcessExpiredDealsResult::Ok(ids) => assert!(ids.is_empty()),
        ProcessExpiredDealsResult::Err(e) => panic!("unexpected error: {e:?}"),
    }
}

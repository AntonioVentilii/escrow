use core::time::Duration;

use escrow::api::{
    deals::results::ProcessExpiredDealsResult,
    disputes::{params::ListMyDisputesArgs, results::DisputeView},
};

use crate::utils::{
    pic_canister::PicCanisterTrait,
    setup::{admin, escrow_alone, payer},
};

#[test]
fn deploys_with_expiry_sweep_timer() {
    let (_pic, _escrow) = escrow_alone();
}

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

#[test]
fn canister_healthy_after_sweep_timer_fires() {
    let (pic, escrow) = escrow_alone();

    pic.advance_time(Duration::from_mins(6));
    for _ in 0..10 {
        pic.tick();
    }

    let result: ProcessExpiredDealsResult = escrow
        .update(payer(), "process_expired_deals", (10_u32,))
        .expect("canister should still be operational after sweep");

    match result {
        ProcessExpiredDealsResult::Ok(ids) => assert!(ids.is_empty()),
        ProcessExpiredDealsResult::Err(e) => panic!("unexpected error: {e:?}"),
    }
}

#[test]
fn dispute_sweep_runs_without_panicking() {
    // The auto-finalize dispute sweep is wired from `init` and
    // `post_upgrade`. With no disputes in storage (empty canister), the
    // sweep should fire its 5-minute timer, find no due disputes, and
    // exit cleanly without trapping.
    let (pic, escrow) = escrow_alone();

    pic.advance_time(Duration::from_mins(6));
    for _ in 0..10 {
        pic.tick();
    }

    // The canister is still operational — `list_my_disputes` returns
    // empty rather than trapping, which would happen if the sweep
    // timer trapped during its first cycle.
    let result: Vec<DisputeView> = escrow
        .query(
            payer(),
            "list_my_disputes",
            (ListMyDisputesArgs::default(),),
        )
        .expect("canister should still be operational after dispute sweep");
    assert!(result.is_empty());
}

#[test]
fn survives_upgrade_with_timer_restart() {
    let (pic, escrow) = escrow_alone();

    pic.advance_time(Duration::from_mins(6));
    for _ in 0..5 {
        pic.tick();
    }

    escrow
        .upgrade("escrow", Some(admin()))
        .expect("upgrade failed");

    pic.advance_time(Duration::from_mins(6));
    for _ in 0..10 {
        pic.tick();
    }

    let result: ProcessExpiredDealsResult = escrow
        .update(payer(), "process_expired_deals", (10_u32,))
        .expect("canister should be operational after upgrade + sweep");

    match result {
        ProcessExpiredDealsResult::Ok(ids) => assert!(ids.is_empty()),
        ProcessExpiredDealsResult::Err(e) => panic!("unexpected error: {e:?}"),
    }
}

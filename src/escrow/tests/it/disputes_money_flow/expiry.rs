//! An expired deal opens a dispute, or does not.

use core::time::Duration;

use escrow::{
    api::deals::{params::FundDealArgs, results::SignDealResult},
    types::deal::{DealStatus, ExpiryPolicy},
};

use super::{spare_arbitrators, Env, AMOUNT, PAST_DEAL_EXPIRY};
use crate::utils::{
    pic_canister::PicCanisterTrait,
    setup::{payer, recipient},
};

#[test]
fn refund_to_payer_policy_refunds_when_both_parties_stay_silent() {
    let env = Env::new();
    let lf = env.ledger.fee;
    let deal = env.funded_deal_with(Some(ExpiryPolicy::RefundToPayer));
    assert_eq!(deal.expiry_policy, ExpiryPolicy::RefundToPayer);
    let reserve = deal.fees.dispute_reserve_per_party;
    let payer_before = env.balance(payer());
    let recipient_before = env.balance(recipient());

    env.advance(PAST_DEAL_EXPIRY);
    env.settle_sweeps();
    for _ in 0..2 {
        env.process_expired();
        let refunded = env.deal(deal.id);
        assert_eq!(refunded.status, DealStatus::Aborted);
        assert_eq!(
            env.balance(payer()) - payer_before,
            AMOUNT - deal.fees.escrow_fee + reserve - lf
        );
        assert_eq!(env.balance(recipient()) - recipient_before, reserve - lf);
        assert_eq!(env.subaccount_balance(&deal), deal.fees.escrow_fee);
    }
}

#[test]
fn open_dispute_policy_opens_a_dispute_when_the_payer_stays_silent() {
    let env = Env::new();
    let deal = env.funded_deal_with(Some(ExpiryPolicy::OpenDispute));
    let yes: SignDealResult = env
        .escrow
        .update(
            recipient(),
            "sign_yes",
            (FundDealArgs { deal_id: deal.id },),
        )
        .expect("sign_yes call");
    assert!(matches!(yes, SignDealResult::Ok(_)));
    let recipient_before = env.balance(recipient());

    env.advance(PAST_DEAL_EXPIRY);
    env.settle_sweeps();
    env.process_expired();
    let disputed = env.deal(deal.id);
    assert_eq!(disputed.status, DealStatus::Disputed);
    assert!(disputed.dispute.is_some());
    assert_eq!(
        env.balance(recipient()),
        recipient_before,
        "nothing is paid out while the panel decides"
    );

    // A second sweep leaves the open dispute alone.
    env.process_expired();
    assert_eq!(env.deal(deal.id).dispute, disputed.dispute);
}

#[test]
fn an_expired_deal_waits_for_arbitrators_and_keeps_its_panel_size() {
    // Three arbitrators are registered; the deal asks for a panel of 5.
    let env = Env::new();
    let deal = env.funded_deal_with_panel(Some(5), Some(ExpiryPolicy::OpenDispute));
    let yes: SignDealResult = env
        .escrow
        .update(
            recipient(),
            "sign_yes",
            (FundDealArgs { deal_id: deal.id },),
        )
        .expect("sign_yes call");
    assert!(matches!(yes, SignDealResult::Ok(_)), "{yes:?}");
    let held = env.subaccount_balance(&deal);

    env.advance(PAST_DEAL_EXPIRY);
    env.settle_sweeps();
    assert!(!env.process_expired().contains(&deal.id));
    let waiting = env.deal(deal.id);
    assert_eq!(waiting.status, DealStatus::Funded);
    assert_eq!(waiting.dispute, None);
    let since_ns = waiting
        .awaiting_arbitrators_since_ns
        .expect("marked as waiting for arbitrators");
    assert_eq!(waiting.updated_at_ns, Some(since_ns));
    assert_eq!(waiting.updated_by, Some(env.escrow.canister_id()));
    assert_eq!(env.subaccount_balance(&waiting), held, "nothing moves");

    // Later sweeps keep the time of the first attempt.
    env.advance(Duration::from_mins(10));
    env.settle_sweeps();
    env.process_expired();
    assert_eq!(
        env.deal(deal.id).awaiting_arbitrators_since_ns,
        Some(since_ns)
    );

    // Two more arbitrators make five: the next sweep opens the dispute
    // with the panel the deal asked for.
    for arbitrator in spare_arbitrators() {
        env.register_arbitrator(arbitrator);
    }
    assert!(env.process_expired().contains(&deal.id));
    let disputed = env.deal(deal.id);
    assert_eq!(disputed.status, DealStatus::Disputed);
    assert_eq!(disputed.awaiting_arbitrators_since_ns, None);
    let dispute = env.dispute(disputed.dispute.expect("dispute id"));
    assert_eq!(dispute.panel.len(), 5);
}

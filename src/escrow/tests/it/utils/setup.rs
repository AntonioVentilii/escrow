//! What most tests start from: the principals, the canister, the ledger
//! and the arguments of a deal.

use std::sync::Arc;

use candid::Principal;
use escrow::{
    api::deals::{
        params::CreateDealArgs,
        results::{DealView, GetDealResult},
    },
    types::asset::Asset,
};
use pocket_ic::PocketIc;

use super::{
    icrc_ledger::{IcrcLedger, IcrcLedgerBuilder},
    pic_canister::{PicCanister, PicCanisterBuilder, PicCanisterTrait},
};

/// What the payer and the recipient hold on the test ledger at first.
pub const INITIAL_BALANCE: u128 = 1_000_000_000_000;
/// The creation fee on the test ledger: twice its transfer fee, as
/// `DEFAULT_CREATION_FEE_MULTIPLIER` says.
pub const CREATION_FEE: u128 = 20_000;

pub fn user(id: u8) -> Principal {
    Principal::from_slice(&[id])
}

pub fn payer() -> Principal {
    user(1)
}

pub fn recipient() -> Principal {
    user(2)
}

/// Claims tips. Holds nothing at first.
pub fn claimer() -> Principal {
    user(3)
}

/// The controller of the escrow.
pub fn admin() -> Principal {
    user(200)
}

/// The escrow alone, controlled by [`admin`].
pub fn escrow_alone() -> (Arc<PocketIc>, PicCanister) {
    let pic = Arc::new(PocketIc::new());
    let escrow = PicCanisterBuilder::new("escrow")
        .with_controllers(vec![admin()])
        .deploy_to(&pic);
    (pic, escrow)
}

/// The escrow and a ledger it accepts, on which [`payer`] and
/// [`recipient`] hold [`INITIAL_BALANCE`].
pub fn escrow_and_ledger() -> (Arc<PocketIc>, PicCanister, IcrcLedger) {
    let (pic, escrow) = escrow_alone();
    let ledger = IcrcLedgerBuilder::new()
        .with_initial_balance(payer(), INITIAL_BALANCE)
        .with_initial_balance(recipient(), INITIAL_BALANCE)
        .deploy_to(&pic);
    ledger.allow_in(&escrow, admin());
    (pic, escrow, ledger)
}

/// Arguments of a tip on `ledger`: no parties, no texts, every option
/// left to its default. A test overrides what it is about.
pub fn tip_args(ledger: &IcrcLedger, amount: u128, expires_at_ns: u64) -> CreateDealArgs {
    CreateDealArgs {
        amount,
        asset: Asset::Icrc(ledger.principal()),
        expires_at_ns,
        payer: None,
        recipient: None,
        title: None,
        note: None,
        panel_size: None,
        expiry_policy: None,
    }
}

/// Arguments of a deal between [`payer`] and [`recipient`].
pub fn bound_deal_args(ledger: &IcrcLedger, amount: u128, expires_at_ns: u64) -> CreateDealArgs {
    CreateDealArgs {
        payer: Some(payer()),
        recipient: Some(recipient()),
        ..tip_args(ledger, amount, expires_at_ns)
    }
}

/// `get_deal` as `caller`, which must be allowed to read it.
pub fn get_deal(escrow: &PicCanister, caller: Principal, deal_id: u64) -> DealView {
    let result: GetDealResult = escrow
        .query(caller, "get_deal", (deal_id,))
        .expect("get_deal call");
    match result {
        GetDealResult::Ok(view) => *view,
        GetDealResult::Err(e) => panic!("get_deal: {e:?}"),
    }
}

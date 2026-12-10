//! Registers arbitrators. `create_deal` refuses a deal between two
//! parties unless the active arbitrators, the parties excluded, can
//! fill its panel, so every suite that creates one registers some.

use candid::Principal;
use escrow::api::admin::{
    params::AdminRegisterArbitratorArgs, results::AdminRegisterArbitratorResult,
};

use crate::utils::pic_canister::{PicCanister, PicCanisterTrait};

/// Three principals no suite uses as a party, enough for the default
/// panel of 3.
#[must_use]
pub fn default_panel() -> [Principal; 3] {
    [
        Principal::from_slice(&[20]),
        Principal::from_slice(&[21]),
        Principal::from_slice(&[22]),
    ]
}

/// Registers `principal` as an active arbitrator, as `admin`.
pub fn register_arbitrator(escrow: &PicCanister, admin: Principal, principal: Principal) {
    let result: AdminRegisterArbitratorResult = escrow
        .update(
            admin,
            "admin_register_arbitrator",
            (AdminRegisterArbitratorArgs { principal },),
        )
        .expect("admin_register_arbitrator call");
    assert!(
        matches!(result, AdminRegisterArbitratorResult::Ok(_)),
        "{result:?}"
    );
}

/// Registers [`default_panel`], as `admin`.
pub fn register_default_panel(escrow: &PicCanister, admin: Principal) {
    for principal in default_panel() {
        register_arbitrator(escrow, admin, principal);
    }
}

//! Deal service: a deal from its creation to the end of its money, but for
//! the panel, which is in `disputes`.

mod consent;
mod create;
mod expired;
mod fees;
#[cfg(test)]
mod fixtures;
mod payout;
mod queries;
mod signing;
mod termination;

pub(crate) use self::expired::resolve_expired;
pub use self::{
    consent::consent,
    create::create,
    expired::reclaim,
    fees::{compute_deal_fees, load_allowed_ledgers},
    queries::{get, get_claimable, get_escrow_account, list_for_caller},
    signing::{accept, sign},
    termination::{cancel, reject},
};

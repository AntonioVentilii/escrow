//! Dispute service.
//!
//! Owns the full dispute lifecycle: opening, evidence submission,
//! voting, finalize, out-of-band withdrawal, queries, and the
//! auto-finalize sweep that ticks past the voting deadline.

#[cfg(test)]
mod deadline_tests;
mod evidence;
mod fees;
mod finalize;
#[cfg(test)]
mod fixtures;
mod opening;
mod panel;
mod payout;
mod queries;
mod voting;
mod withdrawal;

pub use self::{
    evidence::submit_evidence,
    fees::compute_arbitration_fee,
    finalize::{auto_finalize_due, finalize},
    opening::{load_dispute_config, open},
    queries::{get, get_public, list_for_caller},
    voting::cast_vote,
    withdrawal::withdraw,
};

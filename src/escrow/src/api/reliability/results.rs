use candid::{CandidType, Deserialize};

use crate::services::reliability::ReliabilityScore;

/// Public view of a principal's reliability score.
#[derive(CandidType, Deserialize, Clone, Debug)]
pub struct ReliabilityView {
    /// Reliability percentage (0–100), or `None` when there is not enough
    /// deal history to produce a meaningful score.
    pub score: Option<u32>,
    /// Concluded deals, as payer or recipient, that count in the
    /// principal's favour.
    pub positive: u32,
    /// Concluded deals, as payer or recipient, that count for the
    /// principal: `positive` plus lost disputes and invitations the
    /// counterparty rejected.
    pub concluded: u32,
}

impl From<ReliabilityScore> for ReliabilityView {
    fn from(r: ReliabilityScore) -> Self {
        Self {
            score: r.score,
            positive: r.positive,
            concluded: r.concluded,
        }
    }
}

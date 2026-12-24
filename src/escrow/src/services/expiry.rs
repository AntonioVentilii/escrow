use ic_cdk::api::time;

use super::deals;
use crate::{api::deals::errors::EscrowError, memory::next_expired_batch, types::deal::DealId};

/// Most expired deals one call handles, for the timer and for any caller of
/// `process_expired_deals`: a larger `limit` is lowered to this.
pub const MAX_EXPIRED_BATCH: u32 = 50;

/// Processes up to `limit` (at most [`MAX_EXPIRED_BATCH`]) expired funded
/// deals by dispatching them to the appropriate terminal flow. Each call
/// starts after the last deal of the previous one, so deals whose dispatch
/// keeps failing cannot hold back the others.
///
/// What happens to each deal is decided by [`deals::resolve_expired`].
///
/// Safe to call repeatedly — idempotent and lock-guarded. Returns
/// the list of deal IDs that were successfully dispatched.
pub async fn process_expired(limit: u32) -> Result<Vec<DealId>, EscrowError> {
    let now = time();

    let expired_ids = next_expired_batch(limit.min(MAX_EXPIRED_BATCH), now);

    let mut processed = Vec::new();

    for deal_id in expired_ids {
        if deals::resolve_expired(deal_id, now).await.is_ok() {
            processed.push(deal_id);
        }
    }

    Ok(processed)
}

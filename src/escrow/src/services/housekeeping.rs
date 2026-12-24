use core::{cell::Cell, time::Duration};
use std::thread::LocalKey;

use ic_cdk::{api::time, futures::spawn};
use ic_cdk_timers::set_timer_interval;

use crate::services::{disputes, expiry};

/// How often the automatic expiry sweep runs (5 minutes).
const SWEEP_INTERVAL: Duration = Duration::from_mins(5);

/// How often the dispute auto-finalize sweep runs.
/// Same cadence as the expiry sweep, both operate on time-driven
/// deadlines that don't need sub-minute granularity.
const DISPUTE_SWEEP_INTERVAL: Duration = Duration::from_mins(5);

/// Maximum number of disputes to auto-finalize per sweep cycle.
const DISPUTE_SWEEP_BATCH_LIMIT: u32 = 20;

thread_local! {
    /// Prevents overlapping async sweeps, at most one in-flight at a time.
    static SWEEP_RUNNING: Cell<bool> = const { Cell::new(false) };
    /// Same re-entrancy guard, but for the dispute auto-finalize sweep.
    /// Independent from `SWEEP_RUNNING` so the two sweeps can interleave
    /// (they touch disjoint state: expiry only looks at `Funded` deals;
    /// dispute sweep only at `Disputed`).
    static DISPUTE_SWEEP_RUNNING: Cell<bool> = const { Cell::new(false) };
}

/// Starts a repeating timer that ends expired funded deals, each as its
/// expiry policy says.
///
/// Called once from `#[init]` and `#[post_upgrade]`. The timer fires every
/// [`SWEEP_INTERVAL`]; each cycle processes up to [`expiry::MAX_EXPIRED_BATCH`] deals.
/// A re-entrancy guard ensures at most one sweep is in-flight at a time.
pub fn start_expiry_sweep() {
    set_timer_interval(SWEEP_INTERVAL, || async {
        let Some(guard) = SweepGuard::take(&SWEEP_RUNNING) else {
            return;
        };
        spawn(async move {
            let _guard = guard;
            let _ = expiry::process_expired(expiry::MAX_EXPIRED_BATCH).await;
        });
    });
}

/// Starts the dispute auto-finalize sweep.
///
/// Called once from `#[init]` and `#[post_upgrade]`. The timer fires
/// every [`DISPUTE_SWEEP_INTERVAL`]; each cycle calls
/// [`disputes::auto_finalize_due`] with a per-cycle cap of
/// [`DISPUTE_SWEEP_BATCH_LIMIT`]. The re-entrancy guard
/// [`DISPUTE_SWEEP_RUNNING`] ensures at most one dispute sweep is
/// in-flight at a time. Per-dispute errors inside `auto_finalize_due`
/// are swallowed: they get retried on the next cycle.
pub fn start_dispute_sweep() {
    set_timer_interval(DISPUTE_SWEEP_INTERVAL, || async {
        let Some(guard) = SweepGuard::take(&DISPUTE_SWEEP_RUNNING) else {
            return;
        };
        spawn(async move {
            let _guard = guard;
            let _ = disputes::auto_finalize_due(DISPUTE_SWEEP_BATCH_LIMIT, time()).await;
        });
    });
}

/// Holds the flag of a sweep for as long as it runs, and clears it when
/// dropped, so a sweep whose future is cancelled does not block the next.
struct SweepGuard(&'static LocalKey<Cell<bool>>);

impl SweepGuard {
    /// Takes `running`, or returns `None` when a sweep already holds it.
    fn take(running: &'static LocalKey<Cell<bool>>) -> Option<Self> {
        (!running.replace(true)).then(|| Self(running))
    }
}

impl Drop for SweepGuard {
    fn drop(&mut self) {
        self.0.set(false);
    }
}

#[cfg(test)]
mod tests {
    use super::{SweepGuard, DISPUTE_SWEEP_RUNNING, SWEEP_RUNNING};

    #[test]
    fn a_running_sweep_blocks_the_next_until_it_ends() {
        for _ in 0..2 {
            let running = SweepGuard::take(&SWEEP_RUNNING);
            assert!(running.is_some());
            assert!(SweepGuard::take(&SWEEP_RUNNING).is_none());
            assert!(
                SweepGuard::take(&SWEEP_RUNNING).is_none(),
                "a refused attempt leaves the flag taken"
            );
        }
    }

    #[test]
    fn the_two_sweeps_do_not_block_each_other() {
        let expiry = SweepGuard::take(&SWEEP_RUNNING);
        let disputes = SweepGuard::take(&DISPUTE_SWEEP_RUNNING);
        assert!(expiry.is_some() && disputes.is_some());
    }
}

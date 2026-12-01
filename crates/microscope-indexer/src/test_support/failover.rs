use std::time::{Duration, Instant};

use crate::failover::Failover;

/// Each endpoint starts `ago` in the given state, as seen from `now`.
pub fn failover(active: usize, now: Instant, states: &[Option<(bool, Duration)>]) -> Failover {
    let mut failover = Failover::new(states.len(), active);
    for (index, state) in states.iter().enumerate() {
        if let Some((healthy, ago)) = state {
            failover.record(index, *healthy, now - *ago);
        }
    }
    failover
}

pub const fn healthy(ago: Duration) -> Option<(bool, Duration)> {
    Some((true, ago))
}

pub const fn failing(ago: Duration) -> Option<(bool, Duration)> {
    Some((false, ago))
}

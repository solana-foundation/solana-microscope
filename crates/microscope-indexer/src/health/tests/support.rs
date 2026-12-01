use crate::health::Heartbeat;

pub const STALE_AFTER: u64 = 60;

pub const UNCHECKED: Heartbeat = Heartbeat {
    stale_after_seconds: 0,
    last_unix: 0,
};

pub const fn heartbeat(last_unix: u64) -> Heartbeat {
    Heartbeat {
        stale_after_seconds: STALE_AFTER,
        last_unix,
    }
}

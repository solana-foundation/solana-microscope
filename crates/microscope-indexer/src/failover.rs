//! Failover policy shared by the Yellowstone stream and the RPC poller: which
//! endpoint to use, given how long each has been failing or healthy.

use std::time::{Duration, Instant};

/// How long the active endpoint may fail before the datasource leaves it.
pub(crate) const FAILOVER_AFTER: Duration = Duration::from_secs(60);
/// How long a higher-priority endpoint must stay healthy before the
/// datasource returns to it.
pub(crate) const FAILBACK_AFTER: Duration = Duration::from_secs(300);
/// An endpoint that fails again soon after the datasource returned to it waits
/// twice as long each time, up to this, so a probe that passes while real use
/// fails cannot make the datasource flap every few minutes.
const MAX_FAILBACK_AFTER: Duration = Duration::from_secs(3600);
/// How often a healthy standby is probed while nothing depends on it: often
/// enough to alert on a fallback that died, without paying the full probe rate
/// for an endpoint that may go unused for months.
const IDLE_PROBE_INTERVAL: Duration = Duration::from_secs(300);

/// The host and port only: providers put API keys in the path and query, and
/// the label ends up in metrics and alerts.
pub(crate) fn endpoint_label(url: &str) -> Option<String> {
    let parsed = reqwest::Url::parse(url)
        .ok()
        .filter(|parsed| matches!(parsed.scheme(), "http" | "https"))?;
    let host = parsed.host_str()?;
    Some(match parsed.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_string(),
    })
}

/// The primary and its comma-separated fallbacks in priority order, each with
/// its label. docker-compose passes a variable through even when unset, so an
/// empty list means no fallbacks. The error never echoes a URL, which may hold
/// a key.
pub(crate) fn endpoints<'a>(
    kind: &str,
    primary: &'a str,
    fallbacks: Option<&'a str>,
) -> Result<Vec<(&'a str, String)>, String> {
    let fallbacks = fallbacks
        .filter(|urls| !urls.trim().is_empty())
        .into_iter()
        .flat_map(|urls| urls.split(',').map(str::trim));
    let mut endpoints: Vec<(&str, String)> = Vec::new();
    for url in std::iter::once(primary).chain(fallbacks) {
        let label = endpoint_label(url)
            .ok_or_else(|| format!("every {kind} endpoint must be an HTTP(S) URL naming a host"))?;
        if endpoints.iter().any(|(_, listed)| *listed == label) {
            return Err(format!(
                "{kind} endpoint {label} is listed twice; each endpoint needs its own host"
            ));
        }
        endpoints.push((url, label));
    }
    Ok(endpoints)
}

#[derive(Clone, Copy, Debug, Default)]
struct ProbeHealth {
    failing_since: Option<Instant>,
    healthy_since: Option<Instant>,
}

impl ProbeHealth {
    /// Returns whether this observation changed the endpoint's state.
    fn record(&mut self, healthy: bool, now: Instant) -> bool {
        let (ended, started) = if healthy {
            (&mut self.failing_since, &mut self.healthy_since)
        } else {
            (&mut self.healthy_since, &mut self.failing_since)
        };
        *ended = None;
        let changed = started.is_none();
        started.get_or_insert(now);
        changed
    }
}

#[derive(Debug)]
pub(crate) struct Failover {
    active: usize,
    returned_at: Option<Instant>,
    health: Vec<ProbeHealth>,
    failback_after: Vec<Duration>,
    excluded: Vec<bool>,
    probed_at: Vec<Option<Instant>>,
}

impl Failover {
    pub(crate) fn new(endpoints: usize, active: usize) -> Self {
        Self {
            active,
            returned_at: None,
            health: vec![ProbeHealth::default(); endpoints],
            failback_after: vec![FAILBACK_AFTER; endpoints],
            excluded: vec![false; endpoints],
            probed_at: vec![None; endpoints],
        }
    }

    pub(crate) fn active(&self) -> usize {
        self.active
    }

    /// Returns whether this observation changed the endpoint's state.
    pub(crate) fn record(&mut self, index: usize, healthy: bool, now: Instant) -> bool {
        self.probed_at[index] = Some(now);
        self.health[index].record(healthy, now)
    }

    /// Whether to probe this endpoint on this round. A healthy fallback below
    /// the active endpoint is only needed once the active one fails, and the
    /// failover period then leaves several rounds to check it again, so until
    /// then it is probed rarely. An excluded endpoint is never used again.
    pub(crate) fn probe_due(&self, index: usize, now: Instant) -> bool {
        if self.excluded[index] && index != self.active {
            return false;
        }
        let idle = index > self.active
            && self.health[self.active].failing_since.is_none()
            && self.health[index].healthy_since.is_some();
        !idle
            || self.probed_at[index]
                .is_none_or(|probed| now.duration_since(probed) >= IDLE_PROBE_INTERVAL)
    }

    pub(crate) fn is_usable(&self, index: usize) -> bool {
        !self.excluded[index] && self.health[index].healthy_since.is_some()
    }

    /// Gives up on the active endpoint for good. Returns whether it was still
    /// in use.
    pub(crate) fn exclude_active(&mut self) -> bool {
        !std::mem::replace(&mut self.excluded[self.active], true)
    }

    pub(crate) fn all_excluded(&self) -> bool {
        self.excluded.iter().all(|excluded| *excluded)
    }

    /// Leaves a failing or excluded endpoint for the first usable one in
    /// priority order, and otherwise returns to a higher-priority endpoint
    /// once it has stayed healthy.
    pub(crate) fn next(&self, now: Instant) -> Option<usize> {
        let lasted = |since: Option<Instant>, period: Duration| {
            since.is_some_and(|since| now.duration_since(since) >= period)
        };
        if self.excluded[self.active]
            || lasted(self.health[self.active].failing_since, FAILOVER_AFTER)
        {
            return (0..self.health.len())
                .find(|&index| index != self.active && self.is_usable(index));
        }
        (0..self.active).find(|&index| {
            !self.excluded[index]
                && lasted(self.health[index].healthy_since, self.failback_after[index])
        })
    }

    pub(crate) fn switch_to(&mut self, next: usize, now: Instant) {
        let left = self.active;
        if self.health[left].failing_since.is_some() {
            let waited = self.failback_after[left];
            let failed_early = self
                .returned_at
                .is_some_and(|returned| now.duration_since(returned) < waited);
            self.failback_after[left] = if failed_early {
                (waited * 2).min(MAX_FAILBACK_AFTER)
            } else {
                FAILBACK_AFTER
            };
        }
        self.active = next;
        self.returned_at = Some(now);
    }
}

#[cfg(test)]
mod tests;

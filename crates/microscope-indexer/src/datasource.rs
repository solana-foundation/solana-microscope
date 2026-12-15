use std::{
    collections::HashMap,
    env,
    future::Future,
    time::{Duration, Instant},
};

use async_trait::async_trait;
use carbon_core::{
    datasource::{Datasource, DatasourceDisconnection, DatasourceId, Update, UpdateType},
    error::CarbonResult,
    pipeline::DEFAULT_CHANNEL_BUFFER_SIZE,
};
use carbon_yellowstone_grpc_datasource::{
    YellowstoneGrpcClientConfig, YellowstoneGrpcGeyserClient,
};
use futures::StreamExt;
use solana_pubkey::Pubkey;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use yellowstone_grpc_client::{
    Backoff, GeyserGrpcClient, ReconnectConfig, ReconnectionPolicy, DEFAULT_SLOT_RETENTION,
};
use yellowstone_grpc_proto::geyser::{
    CommitmentLevel, SubscribeRequest, SubscribeRequestFilterTransactions,
};

use crate::{delivered::DeliveredSignatures, failover, health, telemetry};

/// The datasource notifies with `try_send` and discards on a full channel.
const DISCONNECT_NOTIFICATION_BUFFER: usize = 16;
/// The datasource forwards with `try_send`, so anything this cannot hold is
/// discarded rather than awaited. Matching the pipeline channel keeps the relay
/// from being the narrower of the two.
const FORWARDING_BUFFER: usize = DEFAULT_CHANNEL_BUFFER_SIZE;
/// Several attempts have to fit inside the grace window, or a single dropped
/// probe decides readiness on its own.
const PROBE_INTERVAL: Duration = Duration::from_secs(15);
/// How long a probe waits for the endpoint to reject or close a subscription
/// it accepted. Silence past this passes: the probe subscribes to nothing.
const PROBE_REJECTION_GRACE: Duration = Duration::from_secs(2);
/// A reconnect attempt schedule of 1s, 2s, 4s, 8s and 16s. The client replays
/// from the slot it last saw across all of them, so an outage only becomes a
/// gap once the whole budget is spent.
const RECONNECT_INITIAL_INTERVAL: Duration = Duration::from_secs(1);
const RECONNECT_MULTIPLIER: f64 = 2.0;
const RECONNECT_MAX_RETRIES: u32 = 5;
/// Carbon abandons a stream that has been silent this long and resubscribes at
/// the live head, which throws the replay checkpoint away, so it has to outlast
/// the reconnect budget rather than cut it short.
const STREAM_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Clone, Debug, PartialEq, Eq)]
struct Endpoint {
    url: String,
    x_token: Option<String>,
    label: String,
}

/// The reference Yellowstone server configuration's `account_include_max`.
/// Providers set their own cap, so going over it is only a warning.
const REFERENCE_ACCOUNT_INCLUDE_MAX: usize = 10;

fn account_include_warning(monitored_addresses: &[Pubkey]) -> Option<String> {
    (monitored_addresses.len() > REFERENCE_ACCOUNT_INCLUDE_MAX).then(|| {
        format!(
            "the Yellowstone filter includes {} accounts, two per program and one per multisig; \
             an endpoint that keeps the reference cap of {REFERENCE_ACCOUNT_INCLUDE_MAX} \
             refuses the subscription",
            monitored_addresses.len()
        )
    })
}

pub fn yellowstone(monitored_addresses: &[Pubkey]) -> FailoverDatasource {
    if let Some(warning) = account_include_warning(monitored_addresses) {
        log::warn!("{warning}");
    }
    let endpoints = endpoints(
        &env::var("GEYSER_URL").unwrap_or_default(),
        env::var("GEYSER_X_TOKEN").ok().as_deref(),
        env::var("GEYSER_FALLBACK_URLS").ok().as_deref(),
        env::var("GEYSER_FALLBACK_X_TOKENS").ok().as_deref(),
    )
    .unwrap_or_else(|error| panic!("{error}"));
    log::info!(
        "Yellowstone endpoints in priority order: {}",
        endpoints
            .iter()
            .map(|endpoint| endpoint.label.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    );

    health::expect_stream_probe(probe_grace_seconds());
    telemetry::initialize_yellowstone_failovers();
    for endpoint in &endpoints {
        telemetry::initialize_yellowstone_probe(&endpoint.label);
    }
    let clients = endpoints
        .iter()
        .map(|endpoint| client(endpoint, monitored_addresses))
        .collect();
    let datasource = FailoverDatasource { endpoints, clients };
    telemetry::set_yellowstone_active_endpoint(&datasource.labels(), 0);
    datasource
}

/// docker-compose passes unset variables through as empty, so empty means not
/// configured, for the lists as for the single token.
fn endpoints(
    url: &str,
    x_token: Option<&str>,
    fallback_urls: Option<&str>,
    fallback_x_tokens: Option<&str>,
) -> Result<Vec<Endpoint>, String> {
    if url.is_empty() {
        return Err("GEYSER_URL env var must be set to a Yellowstone gRPC endpoint".to_string());
    }
    let urls = failover::endpoints("Yellowstone", url, fallback_urls)?;
    let fallbacks = urls.len() - 1;
    let fallback_x_tokens = match fallback_x_tokens.filter(|tokens| !tokens.is_empty()) {
        None => vec![""; fallbacks],
        Some(tokens) => tokens.split(',').map(str::trim).collect(),
    };
    if fallback_x_tokens.len() != fallbacks {
        return Err(format!(
            "GEYSER_FALLBACK_X_TOKENS lists {} token(s) for {fallbacks} GEYSER_FALLBACK_URLS entries; give one per URL, leaving an entry empty for an endpoint without a token",
            fallback_x_tokens.len()
        ));
    }
    Ok(urls
        .into_iter()
        .zip(std::iter::once(x_token.unwrap_or_default()).chain(fallback_x_tokens))
        .map(|((url, label), x_token)| Endpoint {
            url: url.to_string(),
            x_token: Some(x_token.to_string()).filter(|token| !token.is_empty()),
            label,
        })
        .collect())
}

/// How long the endpoint may fail the probe continuously before `/readyz`
/// reports unready.
fn probe_grace_seconds() -> u64 {
    const DEFAULT: u64 = 90;

    let Some(configured) = env::var("MICROSCOPE_STREAM_STALE_AFTER_SECONDS")
        .ok()
        .filter(|value| !value.is_empty())
    else {
        return DEFAULT;
    };
    configured.parse().unwrap_or_else(|_| {
        panic!("MICROSCOPE_STREAM_STALE_AFTER_SECONDS must be a whole number of seconds, or 0 to disable the check")
    })
}

/// Streams from one endpoint, and from two only while a switch hands over.
/// Carbon retries a dead endpoint forever and never returns, so leaving one is
/// decided here, from the probes.
pub struct FailoverDatasource {
    endpoints: Vec<Endpoint>,
    clients: Vec<YellowstoneGrpcGeyserClient>,
}

impl FailoverDatasource {
    fn labels(&self) -> Vec<String> {
        self.endpoints
            .iter()
            .map(|endpoint| endpoint.label.clone())
            .collect()
    }

    /// Carbon's `consume` dials, spawns the stream and returns, so the token
    /// is the only handle on a running stream.
    async fn open(
        &self,
        index: usize,
        id: &DatasourceId,
        sender: &mpsc::Sender<(Update, DatasourceId)>,
        cancellation_token: &CancellationToken,
    ) -> Option<CancellationToken> {
        let stream = cancellation_token.child_token();
        match self.clients[index]
            .consume(id.clone(), sender.clone(), stream.clone())
            .await
        {
            Ok(()) => Some(stream),
            Err(error) => {
                log::error!(
                    "failed to open the Yellowstone stream to {}: {error}",
                    self.endpoints[index].label
                );
                None
            }
        }
    }

    async fn probe_due(&self, failover: &mut failover::Failover) {
        let started = Instant::now();
        let results = futures::future::join_all(
            self.endpoints
                .iter()
                .enumerate()
                .filter(|(index, _)| failover.probe_due(*index, started))
                .map(|(index, endpoint)| async move { (index, probe_subscribe(endpoint).await) }),
        )
        .await;
        let now = Instant::now();
        for (index, result) in results {
            let endpoint = &self.endpoints[index];
            let changed = failover.record(index, result.is_ok(), now);
            match result {
                Ok(()) => {
                    health::record_stream_probe_success();
                    telemetry::set_yellowstone_probe_healthy(&endpoint.label, true);
                    if changed {
                        log::info!(
                            "the Yellowstone endpoint {} passes its readiness probe",
                            endpoint.label
                        );
                    }
                }
                Err(error) => {
                    telemetry::record_yellowstone_probe_failure(&endpoint.label);
                    if changed {
                        log::warn!(
                            "the Yellowstone endpoint {} failed its readiness probe: {error}",
                            endpoint.label
                        );
                    }
                }
            }
        }
    }
}

/// Opens the new stream before releasing the running one, which the caller
/// cancels once the new subscription has had time to start: the pipeline
/// deduplicates the overlap, while cancel-first drops whatever lands during
/// the dial. A failed dial changes nothing.
async fn move_stream<Opening>(
    failover: &mut failover::Failover,
    stream: &mut Option<CancellationToken>,
    now: Instant,
    open: impl FnOnce(usize) -> Opening,
) -> Option<CancellationToken>
where
    Opening: Future<Output = Option<CancellationToken>>,
{
    let target = failover
        .next(now)
        .or_else(|| stream.is_none().then(|| failover.active()))?;
    let opened = open(target).await?;
    if target != failover.active() {
        failover.switch_to(target, now);
    }
    stream.replace(opened)
}

#[async_trait]
impl Datasource for FailoverDatasource {
    async fn consume(
        &self,
        id: DatasourceId,
        sender: mpsc::Sender<(Update, DatasourceId)>,
        cancellation_token: CancellationToken,
    ) -> CarbonResult<()> {
        let mut failover = failover::Failover::new(self.endpoints.len(), 0);
        let mut stream = self.open(0, &id, &sender, &cancellation_token).await;
        let mut retiring: Option<CancellationToken> = None;
        let mut probes = tokio::time::interval(PROBE_INTERVAL);
        probes.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = cancellation_token.cancelled() => return Ok(()),
                _ = probes.tick() => {}
            }
            if let Some(retired) = retiring.take() {
                retired.cancel();
            }
            tokio::select! {
                _ = cancellation_token.cancelled() => return Ok(()),
                _ = self.probe_due(&mut failover) => {}
            }
            let left = failover.active();
            retiring = move_stream(&mut failover, &mut stream, Instant::now(), |index| {
                self.open(index, &id, &sender, &cancellation_token)
            })
            .await;
            if failover.active() != left {
                log::warn!(
                    "switching the Yellowstone stream from {} to {}",
                    self.endpoints[left].label,
                    self.endpoints[failover.active()].label
                );
                telemetry::record_yellowstone_failover();
                telemetry::set_yellowstone_active_endpoint(&self.labels(), failover.active());
            }
        }
    }

    fn update_types(&self) -> Vec<UpdateType> {
        self.clients[0].update_types()
    }
}

/// Stream silence proves nothing (it only carries the monitored program), and
/// an endpoint can answer unary calls while refusing streams (a quota, a plan
/// without streaming), which Carbon only logs. So the probe dials fresh (DNS,
/// TLS, token) and subscribes. Without filters the endpoint sends only pings,
/// so probing for as long as the indexer runs is never billed as stream data.
async fn probe_subscribe(endpoint: &Endpoint) -> Result<(), String> {
    let builder = GeyserGrpcClient::build_from_shared(endpoint.url.clone())
        .and_then(|builder| builder.x_token(endpoint.x_token.clone()))
        .and_then(|builder| YellowstoneGrpcClientConfig::default().geyser_config_builder(builder))
        .map_err(|error| error.to_string())?;
    let mut connection = builder.connect().await.map_err(|error| error.to_string())?;
    let (_requests, mut updates) = connection
        .subscribe_with_request(Some(SubscribeRequest::default()))
        .await
        .map_err(|error| error.to_string())?;
    match tokio::time::timeout(PROBE_REJECTION_GRACE, updates.next()).await {
        Ok(Some(Err(status))) => Err(status.to_string()),
        Ok(None) => Err("the endpoint closed the subscription as soon as it opened".to_string()),
        Ok(Some(Ok(_))) | Err(_) => Ok(()),
    }
}

fn client(endpoint: &Endpoint, monitored_addresses: &[Pubkey]) -> YellowstoneGrpcGeyserClient {
    let (disconnections, notifications) = mpsc::channel(DISCONNECT_NOTIFICATION_BUFFER);
    telemetry::initialize_yellowstone(&endpoint.label);
    let label = endpoint.label.clone();
    tokio::spawn(record_disconnections(notifications, move |missed_slots| {
        telemetry::record_yellowstone_disconnect(&label, missed_slots)
    }));

    YellowstoneGrpcGeyserClient::new(
        endpoint.url.clone(),
        endpoint.x_token.clone(),
        Some(CommitmentLevel::Confirmed),
        HashMap::new(),
        transaction_filters(monitored_addresses),
        Default::default(),
        YellowstoneGrpcClientConfig::default().with_reconnect(reconnect()),
        Some(disconnections),
        Some(STREAM_TIMEOUT),
    )
}

/// Reconnects inside the stream and replays from the last slot the client saw,
/// deduplicating what the replay repeats. Only what this fails to recover
/// reaches the RPC poller.
fn reconnect() -> ReconnectConfig {
    ReconnectConfig {
        backoff: Backoff::new(
            RECONNECT_INITIAL_INTERVAL,
            RECONNECT_MULTIPLIER,
            RECONNECT_MAX_RETRIES,
        ),
        policy: ReconnectionPolicy::RecoverMissedData {
            slot_retention: DEFAULT_SLOT_RETENTION,
        },
    }
}

/// Records the signatures a datasource delivered, so the RPC poller can skip
/// what has already reached the pipeline instead of re-emitting it.
pub struct RecordingDatasource<D> {
    inner: D,
    delivered: DeliveredSignatures,
}

impl<D> RecordingDatasource<D> {
    pub fn new(inner: D, delivered: DeliveredSignatures) -> Self {
        Self { inner, delivered }
    }
}

#[async_trait]
impl<D: Datasource> Datasource for RecordingDatasource<D> {
    async fn consume(
        &self,
        id: DatasourceId,
        sender: mpsc::Sender<(Update, DatasourceId)>,
        cancellation_token: CancellationToken,
    ) -> CarbonResult<()> {
        let (forwarding_sender, mut forwarding_receiver) = mpsc::channel(FORWARDING_BUFFER);
        let delivered = self.delivered.clone();
        let forwarding = tokio::spawn(async move {
            while let Some((update, source)) = forwarding_receiver.recv().await {
                let delivery = match &update {
                    Update::Transaction(transaction) => {
                        Some((transaction.signature, transaction.slot))
                    }
                    _ => None,
                };
                if sender.send((update, source)).await.is_err() {
                    return;
                }
                // Only after the send: an unqueued update must stay
                // rediscoverable by the poller.
                if let Some((signature, slot)) = delivery {
                    delivered.record(signature, slot);
                }
            }
        });

        let consumed = self
            .inner
            .consume(id, forwarding_sender, cancellation_token)
            .await;
        if let Err(error) = forwarding.await {
            log::error!("the datasource forwarding task failed: {error}");
        }
        consumed
    }

    fn update_types(&self) -> Vec<UpdateType> {
        self.inner.update_types()
    }
}

async fn record_disconnections(
    mut notifications: mpsc::Receiver<DatasourceDisconnection>,
    record: impl Fn(u64),
) {
    while let Some(disconnection) = notifications.recv().await {
        record(disconnection.missed_slots);
    }
}

/// Included accounts are ORed, so every monitored address shares one filter
/// and the subscription stays within endpoints that allow a single one.
fn transaction_filters(
    monitored_addresses: &[Pubkey],
) -> HashMap<String, SubscribeRequestFilterTransactions> {
    HashMap::from([(
        "monitored".to_string(),
        SubscribeRequestFilterTransactions {
            vote: Some(false),
            failed: None,
            signature: None,
            account_include: monitored_addresses
                .iter()
                .map(ToString::to_string)
                .collect(),
            account_exclude: vec![],
            account_required: vec![],
            cuckoo_account_include: None,
            token_accounts: None,
        },
    )])
}

#[cfg(test)]
mod tests;

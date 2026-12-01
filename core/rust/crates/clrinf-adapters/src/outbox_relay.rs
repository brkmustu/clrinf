use async_trait::async_trait;
use clrinf_core::outbox::{OutboxDelivery, OutboxError, OutboxStore};
use serde_json::Value;
use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use uuid::Uuid;

/// Error returned by an [`OutboxPublisher`] delivery attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutboxPublishError {
    /// Retryable failure (e.g., broker timeout or temporary 5xx).
    Transient(String),
    /// Non-retryable failure (e.g., malformed payload or permanent rejection).
    Permanent(String),
}

impl fmt::Display for OutboxPublishError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Transient(msg) => write!(f, "transient publish error: {msg}"),
            Self::Permanent(msg) => write!(f, "permanent publish error: {msg}"),
        }
    }
}

impl std::error::Error for OutboxPublishError {}

/// Downstream transport publisher driven by [`OutboxRelay`].
#[async_trait]
pub trait OutboxPublisher: Send + Sync {
    async fn publish(&self, delivery: &OutboxDelivery) -> Result<(), OutboxPublishError>;
}

/// Configuration for [`OutboxRelay`].
#[derive(Debug, Clone)]
pub struct OutboxRelayConfig {
    pub worker_id: String,
    pub batch_size: usize,
    pub lease_duration: Duration,
    pub poll_interval: Duration,
    pub max_attempts: u32,
    pub base_backoff: Duration,
    pub max_backoff: Duration,
}

impl Default for OutboxRelayConfig {
    fn default() -> Self {
        Self {
            worker_id: format!("relay-{}", Uuid::new_v4()),
            batch_size: 32,
            lease_duration: Duration::from_secs(30),
            poll_interval: Duration::from_millis(250),
            max_attempts: 5,
            base_backoff: Duration::from_millis(500),
            max_backoff: Duration::from_secs(60),
        }
    }
}

impl OutboxRelayConfig {
    pub fn with_worker_id(mut self, worker_id: impl Into<String>) -> Self {
        self.worker_id = worker_id.into();
        self
    }

    pub fn with_batch_size(mut self, batch_size: usize) -> Self {
        self.batch_size = batch_size;
        self
    }

    pub fn with_lease_duration(mut self, lease_duration: Duration) -> Self {
        self.lease_duration = lease_duration;
        self
    }

    pub fn with_poll_interval(mut self, poll_interval: Duration) -> Self {
        self.poll_interval = poll_interval;
        self
    }

    pub fn with_max_attempts(mut self, max_attempts: u32) -> Self {
        self.max_attempts = max_attempts;
        self
    }

    pub fn with_base_backoff(mut self, base_backoff: Duration) -> Self {
        self.base_backoff = base_backoff;
        self
    }

    pub fn with_max_backoff(mut self, max_backoff: Duration) -> Self {
        self.max_backoff = max_backoff;
        self
    }
}

/// Delivery counters reported by [`OutboxRelay::run_once`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RelayBatchStats {
    pub claimed: usize,
    pub acknowledged: usize,
    pub retried: usize,
    pub dead_lettered: usize,
}

/// Background relay worker polling an [`OutboxStore`] and publishing deliveries
/// through an [`OutboxPublisher`] with exponential retry backoff and dead-lettering.
pub struct OutboxRelay<S, P> {
    store: Arc<S>,
    publisher: Arc<P>,
    config: OutboxRelayConfig,
    attempts: Mutex<HashMap<String, u32>>,
}

impl<S, P> OutboxRelay<S, P>
where
    S: OutboxStore,
    P: OutboxPublisher,
{
    pub fn new(store: Arc<S>, publisher: Arc<P>, config: OutboxRelayConfig) -> Self {
        Self {
            store,
            publisher,
            config,
            attempts: Mutex::new(HashMap::new()),
        }
    }

    pub fn config(&self) -> &OutboxRelayConfig {
        &self.config
    }

    fn extract_ids(delivery: &OutboxDelivery) -> (&str, &str, String) {
        let tenant_id = delivery
            .event
            .get("tenant_id")
            .or_else(|| delivery.event.get("tenantid"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let event_id = delivery
            .event
            .get("event_id")
            .or_else(|| delivery.event.get("id"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let tracking_key = if event_id.is_empty() {
            delivery.token.clone()
        } else {
            format!("{tenant_id}:{event_id}")
        };
        (tenant_id, event_id, tracking_key)
    }

    fn compute_backoff_ms(&self, attempt: u32) -> u64 {
        let base_ms = u64::try_from(self.config.base_backoff.as_millis()).unwrap_or(u64::MAX);
        let max_ms = u64::try_from(self.config.max_backoff.as_millis()).unwrap_or(u64::MAX);
        let exp = attempt.saturating_sub(1).min(30);
        let multiplier = 1u64.checked_shl(exp).unwrap_or(u64::MAX);
        base_ms.saturating_mul(multiplier).min(max_ms)
    }

    fn record_attempt(&self, key: &str) -> u32 {
        let mut guard = self
            .attempts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry = guard.entry(key.to_owned()).or_insert(0);
        *entry = entry.saturating_add(1);
        *entry
    }

    fn clear_attempt(&self, key: &str) {
        let mut guard = self
            .attempts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.remove(key);
    }

    /// Claims and processes a single batch of outbox deliveries.
    pub async fn run_once(&self) -> Result<RelayBatchStats, OutboxError> {
        let lease_ms = u64::try_from(self.config.lease_duration.as_millis()).unwrap_or(u64::MAX);
        let deliveries = self.store.claim(self.config.batch_size, lease_ms).await?;
        let mut stats = RelayBatchStats {
            claimed: deliveries.len(),
            ..RelayBatchStats::default()
        };

        for delivery in deliveries {
            let (tenant_id, event_id, tracking_key) = Self::extract_ids(&delivery);
            match self.publisher.publish(&delivery).await {
                Ok(()) => {
                    self.store
                        .acknowledge(tenant_id, event_id, &delivery.token)
                        .await?;
                    self.clear_attempt(&tracking_key);
                    stats.acknowledged += 1;
                    tracing::debug!(
                        worker_id = %self.config.worker_id,
                        tenant_id,
                        event_id,
                        "outbox event acknowledged"
                    );
                }
                Err(OutboxPublishError::Permanent(reason)) => {
                    tracing::warn!(
                        worker_id = %self.config.worker_id,
                        tenant_id,
                        event_id,
                        reason = %reason,
                        "dead-lettering permanently failed outbox event"
                    );
                    self.store
                        .dead_letter(tenant_id, event_id, &delivery.token, &reason)
                        .await?;
                    self.clear_attempt(&tracking_key);
                    stats.dead_lettered += 1;
                }
                Err(OutboxPublishError::Transient(reason)) => {
                    let attempt = self.record_attempt(&tracking_key);
                    if attempt >= self.config.max_attempts {
                        let dl_reason = format!(
                            "max attempts ({}) exceeded: {reason}",
                            self.config.max_attempts
                        );
                        tracing::warn!(
                            worker_id = %self.config.worker_id,
                            tenant_id,
                            event_id,
                            attempt,
                            reason = %dl_reason,
                            "dead-lettering outbox event after exhausting retries"
                        );
                        self.store
                            .dead_letter(tenant_id, event_id, &delivery.token, &dl_reason)
                            .await?;
                        self.clear_attempt(&tracking_key);
                        stats.dead_lettered += 1;
                    } else {
                        let delay_ms = self.compute_backoff_ms(attempt);
                        tracing::debug!(
                            worker_id = %self.config.worker_id,
                            tenant_id,
                            event_id,
                            attempt,
                            delay_ms,
                            reason = %reason,
                            "scheduling outbox retry"
                        );
                        self.store
                            .retry(tenant_id, event_id, &delivery.token, delay_ms)
                            .await?;
                        stats.retried += 1;
                    }
                }
            }
        }

        Ok(stats)
    }

    /// Runs the relay loop until `shutdown` resolves (plugs directly into `graceful_shutdown_signal()`).
    pub async fn run_until(&self, shutdown: impl Future<Output = ()>) -> Result<(), OutboxError> {
        tokio::pin!(shutdown);
        loop {
            tokio::select! {
                biased;
                () = &mut shutdown => {
                    tracing::info!(worker_id = %self.config.worker_id, "outbox relay shutting down");
                    return Ok(());
                }
                res = self.run_once() => {
                    let stats = res?;
                    if self.config.batch_size == 0 || stats.claimed < self.config.batch_size {
                        tokio::select! {
                            biased;
                            () = &mut shutdown => {
                                tracing::info!(worker_id = %self.config.worker_id, "outbox relay shutting down");
                                return Ok(());
                            }
                            () = tokio::time::sleep(self.config.poll_interval) => {}
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clrinf_core::outbox::OutboxResult;
    use serde_json::json;
    use std::collections::VecDeque;
    use std::pin::Pin;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Debug, Clone, PartialEq, Eq)]
    enum EntryStatus {
        Pending,
        Claimed(String),
        Acked,
        DeadLettered(String),
    }

    #[derive(Debug, Clone)]
    struct MockEntry {
        tenant_id: String,
        event_id: String,
        event: Value,
        status: EntryStatus,
    }

    #[derive(Default)]
    struct MockOutboxStore {
        entries: Mutex<Vec<MockEntry>>,
        retry_delays: Mutex<Vec<u64>>,
    }

    impl MockOutboxStore {
        fn status_of(&self, event_id: &str) -> Option<EntryStatus> {
            self.entries
                .lock()
                .unwrap()
                .iter()
                .find(|e| e.event_id == event_id)
                .map(|e| e.status.clone())
        }
    }

    impl OutboxStore for MockOutboxStore {
        fn append(
            &self,
            event: Value,
        ) -> Pin<Box<dyn Future<Output = OutboxResult<()>> + Send + '_>> {
            Box::pin(async move {
                let tenant_id = event["tenant_id"].as_str().unwrap_or("").to_owned();
                let event_id = event["event_id"].as_str().unwrap_or("").to_owned();
                let mut entries = self.entries.lock().unwrap();
                if entries
                    .iter()
                    .any(|e| e.tenant_id == tenant_id && e.event_id == event_id)
                {
                    return Err(OutboxError::Duplicate(event_id));
                }
                entries.push(MockEntry {
                    tenant_id,
                    event_id,
                    event,
                    status: EntryStatus::Pending,
                });
                Ok(())
            })
        }

        fn claim(
            &self,
            limit: usize,
            _lease_ms: u64,
        ) -> Pin<Box<dyn Future<Output = OutboxResult<Vec<OutboxDelivery>>> + Send + '_>> {
            Box::pin(async move {
                let mut entries = self.entries.lock().unwrap();
                let mut out = Vec::new();
                for entry in entries.iter_mut() {
                    if out.len() >= limit {
                        break;
                    }
                    if matches!(entry.status, EntryStatus::Pending) {
                        let token = Uuid::new_v4().to_string();
                        entry.status = EntryStatus::Claimed(token.clone());
                        out.push(OutboxDelivery {
                            event: entry.event.clone(),
                            token,
                        });
                    }
                }
                Ok(out)
            })
        }

        fn acknowledge(
            &self,
            tenant_id: &str,
            event_id: &str,
            token: &str,
        ) -> Pin<Box<dyn Future<Output = OutboxResult<()>> + Send + '_>> {
            let tenant_id = tenant_id.to_owned();
            let event_id = event_id.to_owned();
            let token = token.to_owned();
            Box::pin(async move {
                let mut entries = self.entries.lock().unwrap();
                let entry = entries
                    .iter_mut()
                    .find(|e| {
                        e.tenant_id == tenant_id
                            && e.event_id == event_id
                            && matches!(&e.status, EntryStatus::Claimed(t) if t == &token)
                    })
                    .ok_or_else(|| OutboxError::Other("lease not found".into()))?;
                entry.status = EntryStatus::Acked;
                Ok(())
            })
        }

        fn retry(
            &self,
            tenant_id: &str,
            event_id: &str,
            token: &str,
            delay_ms: u64,
        ) -> Pin<Box<dyn Future<Output = OutboxResult<()>> + Send + '_>> {
            let tenant_id = tenant_id.to_owned();
            let event_id = event_id.to_owned();
            let token = token.to_owned();
            Box::pin(async move {
                let mut entries = self.entries.lock().unwrap();
                let entry = entries
                    .iter_mut()
                    .find(|e| {
                        e.tenant_id == tenant_id
                            && e.event_id == event_id
                            && matches!(&e.status, EntryStatus::Claimed(t) if t == &token)
                    })
                    .ok_or_else(|| OutboxError::Other("lease not found".into()))?;
                entry.status = EntryStatus::Pending;
                self.retry_delays.lock().unwrap().push(delay_ms);
                Ok(())
            })
        }

        fn dead_letter(
            &self,
            tenant_id: &str,
            event_id: &str,
            token: &str,
            reason: &str,
        ) -> Pin<Box<dyn Future<Output = OutboxResult<()>> + Send + '_>> {
            let tenant_id = tenant_id.to_owned();
            let event_id = event_id.to_owned();
            let token = token.to_owned();
            let reason = reason.to_owned();
            Box::pin(async move {
                let mut entries = self.entries.lock().unwrap();
                let entry = entries
                    .iter_mut()
                    .find(|e| {
                        e.tenant_id == tenant_id
                            && e.event_id == event_id
                            && matches!(&e.status, EntryStatus::Claimed(t) if t == &token)
                    })
                    .ok_or_else(|| OutboxError::Other("lease not found".into()))?;
                entry.status = EntryStatus::DeadLettered(reason);
                Ok(())
            })
        }
    }

    struct ScriptedPublisher {
        outcomes: Mutex<VecDeque<Result<(), OutboxPublishError>>>,
        calls: AtomicUsize,
    }

    impl ScriptedPublisher {
        fn new(outcomes: impl IntoIterator<Item = Result<(), OutboxPublishError>>) -> Self {
            Self {
                outcomes: Mutex::new(outcomes.into_iter().collect()),
                calls: AtomicUsize::new(0),
            }
        }
    }

    #[async_trait]
    impl OutboxPublisher for ScriptedPublisher {
        async fn publish(&self, _delivery: &OutboxDelivery) -> Result<(), OutboxPublishError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.outcomes.lock().unwrap().pop_front().unwrap_or(Ok(()))
        }
    }

    #[tokio::test]
    async fn relay_acknowledges_successful_deliveries() {
        let store = Arc::new(MockOutboxStore::default());
        store
            .append(json!({"tenant_id": "t1", "event_id": "e1", "type": "OrderCreated"}))
            .await
            .unwrap();
        let publisher = Arc::new(ScriptedPublisher::new([Ok(())]));
        let relay = OutboxRelay::new(
            Arc::clone(&store),
            Arc::clone(&publisher),
            OutboxRelayConfig::default().with_worker_id("w-ok"),
        );

        let stats = relay.run_once().await.unwrap();
        assert_eq!(
            stats,
            RelayBatchStats {
                claimed: 1,
                acknowledged: 1,
                retried: 0,
                dead_lettered: 0,
            }
        );
        assert_eq!(store.status_of("e1"), Some(EntryStatus::Acked));
        assert_eq!(publisher.calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn relay_retries_transient_errors_with_capped_exponential_backoff() {
        let store = Arc::new(MockOutboxStore::default());
        store
            .append(json!({"tenant_id": "t1", "event_id": "e-retry"}))
            .await
            .unwrap();
        let publisher = Arc::new(ScriptedPublisher::new([
            Err(OutboxPublishError::Transient("timeout 1".into())),
            Err(OutboxPublishError::Transient("timeout 2".into())),
            Err(OutboxPublishError::Transient("timeout 3".into())),
            Ok(()),
        ]));
        let config = OutboxRelayConfig::default()
            .with_max_attempts(5)
            .with_base_backoff(Duration::from_millis(100))
            .with_max_backoff(Duration::from_millis(250));
        let relay = OutboxRelay::new(Arc::clone(&store), Arc::clone(&publisher), config);

        assert_eq!(relay.run_once().await.unwrap().retried, 1);
        assert_eq!(relay.run_once().await.unwrap().retried, 1);
        assert_eq!(relay.run_once().await.unwrap().retried, 1);
        assert_eq!(relay.run_once().await.unwrap().acknowledged, 1);

        assert_eq!(*store.retry_delays.lock().unwrap(), vec![100, 200, 250]);
        assert_eq!(store.status_of("e-retry"), Some(EntryStatus::Acked));
    }

    #[tokio::test]
    async fn relay_dead_letters_permanent_and_max_attempt_failures() {
        let store = Arc::new(MockOutboxStore::default());
        store
            .append(json!({"tenant_id": "t1", "event_id": "e-perm"}))
            .await
            .unwrap();
        let publisher = Arc::new(ScriptedPublisher::new([Err(
            OutboxPublishError::Permanent("invalid schema".into()),
        )]));
        let relay = OutboxRelay::new(
            Arc::clone(&store),
            Arc::clone(&publisher),
            OutboxRelayConfig::default(),
        );

        let stats = relay.run_once().await.unwrap();
        assert_eq!(stats.dead_lettered, 1);
        assert_eq!(
            store.status_of("e-perm"),
            Some(EntryStatus::DeadLettered("invalid schema".into()))
        );

        // Max-attempts exhaustion
        store
            .append(json!({"tenant_id": "t1", "event_id": "e-max"}))
            .await
            .unwrap();
        let publisher2 = Arc::new(ScriptedPublisher::new([
            Err(OutboxPublishError::Transient("down 1".into())),
            Err(OutboxPublishError::Transient("down 2".into())),
        ]));
        let relay2 = OutboxRelay::new(
            Arc::clone(&store),
            Arc::clone(&publisher2),
            OutboxRelayConfig::default()
                .with_max_attempts(2)
                .with_base_backoff(Duration::from_millis(10)),
        );
        assert_eq!(relay2.run_once().await.unwrap().retried, 1);
        assert_eq!(relay2.run_once().await.unwrap().dead_lettered, 1);
        assert!(matches!(
            store.status_of("e-max"),
            Some(EntryStatus::DeadLettered(ref msg)) if msg.contains("max attempts (2) exceeded")
        ));
    }

    #[tokio::test]
    async fn relay_run_until_stops_cleanly_on_shutdown_signal() {
        let store = Arc::new(MockOutboxStore::default());
        store
            .append(json!({"tenant_id": "t1", "event_id": "e-bg"}))
            .await
            .unwrap();
        let publisher = Arc::new(ScriptedPublisher::new([Ok(())]));
        let relay = Arc::new(OutboxRelay::new(
            Arc::clone(&store),
            Arc::clone(&publisher),
            OutboxRelayConfig::default()
                .with_poll_interval(Duration::from_millis(10))
                .with_batch_size(10),
        ));

        let notify = Arc::new(tokio::sync::Notify::new());
        let notify_wait = Arc::clone(&notify);
        let relay_handle = Arc::clone(&relay);
        let task = tokio::spawn(async move {
            relay_handle
                .run_until(async move {
                    notify_wait.notified().await;
                })
                .await
        });

        tokio::time::sleep(Duration::from_millis(30)).await;
        notify.notify_one();
        let res = task.await.unwrap();
        assert!(res.is_ok());
        assert_eq!(store.status_of("e-bg"), Some(EntryStatus::Acked));
    }

    #[cfg(feature = "sqlite")]
    #[tokio::test]
    async fn relay_integrates_with_sqlite_outbox_store_dead_letter() {
        use crate::SqliteOutboxStore;

        let store = Arc::new(SqliteOutboxStore::in_memory("relay_outbox").unwrap());
        store
            .append(json!({"tenant_id": "t1", "event_id": "e-sql"}))
            .await
            .unwrap();
        let publisher = Arc::new(ScriptedPublisher::new([Err(
            OutboxPublishError::Permanent("bad payload".into()),
        )]));
        let relay = OutboxRelay::new(
            Arc::clone(&store),
            Arc::clone(&publisher),
            OutboxRelayConfig::default(),
        );
        let stats = relay.run_once().await.unwrap();
        assert_eq!(stats.dead_lettered, 1);
        assert!(store.claim(10, 5_000).await.unwrap().is_empty());
    }
}

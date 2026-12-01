use clrinf_core::RequestContext;
use serde::{Deserialize, Serialize};
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tracing::Instrument;

/// Point-in-time snapshot of [`QueryMetrics`] counters.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueryMetricsSnapshot {
    pub total_queries: u64,
    pub error_queries: u64,
    pub slow_queries: u64,
    pub total_elapsed_ms: u64,
    pub max_elapsed_ms: u64,
}

/// Lock-free atomic metrics recorder for observed `parsql` queries.
#[derive(Debug, Default)]
pub struct QueryMetrics {
    total_queries: AtomicU64,
    error_queries: AtomicU64,
    slow_queries: AtomicU64,
    total_elapsed_ms: AtomicU64,
    max_elapsed_ms: AtomicU64,
}

impl QueryMetrics {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record(&self, elapsed: Duration, is_error: bool, is_slow: bool) {
        let elapsed_ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
        self.total_queries.fetch_add(1, Ordering::Relaxed);
        if is_error {
            self.error_queries.fetch_add(1, Ordering::Relaxed);
        }
        if is_slow {
            self.slow_queries.fetch_add(1, Ordering::Relaxed);
        }
        self.total_elapsed_ms
            .fetch_add(elapsed_ms, Ordering::Relaxed);
        self.max_elapsed_ms.fetch_max(elapsed_ms, Ordering::Relaxed);
    }

    pub fn snapshot(&self) -> QueryMetricsSnapshot {
        QueryMetricsSnapshot {
            total_queries: self.total_queries.load(Ordering::Relaxed),
            error_queries: self.error_queries.load(Ordering::Relaxed),
            slow_queries: self.slow_queries.load(Ordering::Relaxed),
            total_elapsed_ms: self.total_elapsed_ms.load(Ordering::Relaxed),
            max_elapsed_ms: self.max_elapsed_ms.load(Ordering::Relaxed),
        }
    }

    pub fn reset(&self) {
        self.total_queries.store(0, Ordering::Relaxed);
        self.error_queries.store(0, Ordering::Relaxed);
        self.slow_queries.store(0, Ordering::Relaxed);
        self.total_elapsed_ms.store(0, Ordering::Relaxed);
        self.max_elapsed_ms.store(0, Ordering::Relaxed);
    }
}

/// Observes async persistence operations with structured [`RequestContext`] spans, slow-query
/// warnings when execution exceeds `slow_threshold`, and optional atomic [`QueryMetrics`].
#[derive(Clone, Debug)]
pub struct QueryObserver {
    pub slow_threshold: Duration,
    metrics: Option<Arc<QueryMetrics>>,
}

impl Default for QueryObserver {
    fn default() -> Self {
        Self {
            slow_threshold: Duration::from_millis(200),
            metrics: None,
        }
    }
}

impl QueryObserver {
    pub fn new(slow_threshold: Duration) -> Self {
        Self {
            slow_threshold,
            metrics: None,
        }
    }

    pub fn with_metrics(mut self, metrics: Arc<QueryMetrics>) -> Self {
        self.metrics = Some(metrics);
        self
    }

    pub fn with_new_metrics(mut self) -> Self {
        self.metrics = Some(Arc::new(QueryMetrics::new()));
        self
    }

    pub fn metrics(&self) -> Option<&Arc<QueryMetrics>> {
        self.metrics.as_ref()
    }

    pub fn metrics_snapshot(&self) -> Option<QueryMetricsSnapshot> {
        self.metrics.as_deref().map(QueryMetrics::snapshot)
    }

    pub async fn run<F, T, E>(
        &self,
        ctx: Option<&RequestContext>,
        operation: &str,
        fut: F,
    ) -> Result<T, E>
    where
        F: Future<Output = Result<T, E>>,
    {
        observe_query_inner(
            ctx,
            operation,
            self.slow_threshold,
            self.metrics.as_deref(),
            fut,
        )
        .await
    }
}

async fn observe_query_inner<F, T, E>(
    ctx: Option<&RequestContext>,
    operation: &str,
    slow_threshold: Duration,
    metrics: Option<&QueryMetrics>,
    fut: F,
) -> Result<T, E>
where
    F: Future<Output = Result<T, E>>,
{
    let (tenant_id, correlation_id, causation_id) = match ctx {
        Some(c) => (
            c.tenant_id.as_str(),
            c.correlation_id.as_str(),
            c.causation_id.as_str(),
        ),
        None => ("", "", ""),
    };
    let span = tracing::info_span!(
        "db.query",
        db.op = operation,
        tenant_id = tenant_id,
        correlation_id = correlation_id,
        causation_id = causation_id
    );
    let started = Instant::now();
    let result = fut.instrument(span).await;
    let elapsed = started.elapsed();
    let elapsed_ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
    let is_error = result.is_err();
    let is_slow = elapsed >= slow_threshold;

    if let Some(m) = metrics {
        m.record(elapsed, is_error, is_slow);
    }
    if is_error {
        tracing::debug!(
            db.op = operation,
            elapsed_ms = elapsed_ms,
            tenant_id = tenant_id,
            correlation_id = correlation_id,
            "parsql query failed"
        );
    }
    if is_slow {
        tracing::warn!(
            db.op = operation,
            elapsed_ms = elapsed_ms,
            tenant_id = tenant_id,
            correlation_id = correlation_id,
            "slow parsql query detected"
        );
    }
    result
}

/// Executes `fut` inside a `tracing::info_span!("db.query", ...)` annotated with tenant and
/// correlation IDs, emitting `tracing::warn!` if elapsed time reaches `slow_threshold`.
pub async fn observe_query<F, T, E>(
    ctx: Option<&RequestContext>,
    operation: &str,
    slow_threshold: Duration,
    fut: F,
) -> Result<T, E>
where
    F: Future<Output = Result<T, E>>,
{
    observe_query_inner(ctx, operation, slow_threshold, None, fut).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn query_observer_propagates_ok_and_err_and_records_metrics() {
        let ctx = RequestContext::new("tenant-obs", "corr-1", "caus-1").unwrap();
        let observer = QueryObserver::new(Duration::from_millis(5)).with_new_metrics();
        let ok = observer
            .run(Some(&ctx), "select_user", async { Ok::<_, &str>(42) })
            .await;
        assert_eq!(ok, Ok(42));

        let err = observer
            .run(None, "failing_op", async { Err::<i32, _>("boom") })
            .await;
        assert_eq!(err, Err("boom"));

        let snap = observer.metrics_snapshot().unwrap();
        assert_eq!(snap.total_queries, 2);
        assert_eq!(snap.error_queries, 1);

        // Deterministic slow & max_elapsed_ms recording
        let metrics = observer.metrics().unwrap();
        metrics.record(Duration::from_millis(12), false, true);
        let snap2 = observer.metrics_snapshot().unwrap();
        assert_eq!(snap2.total_queries, 3);
        assert_eq!(snap2.slow_queries, 1);
        assert!(snap2.max_elapsed_ms >= 12);
        assert!(snap2.total_elapsed_ms >= 12);

        metrics.reset();
        assert_eq!(
            observer.metrics_snapshot().unwrap(),
            QueryMetricsSnapshot::default()
        );
    }

    fn assert_send<T: Send>(_: &T) {}

    #[tokio::test]
    async fn observe_query_future_is_send_across_await_and_spawn() {
        let ctx = RequestContext::new("tenant-send", "corr-2", "caus-2").unwrap();
        let shared_metrics = Arc::new(QueryMetrics::new());
        let observer = QueryObserver::new(Duration::from_millis(50)).with_metrics(shared_metrics);
        let fut = observer.run(Some(&ctx), "async_op", async {
            tokio::task::yield_now().await;
            Ok::<_, &str>(99)
        });
        assert_send(&fut);

        let handle = tokio::spawn(async move {
            observe_query(
                None,
                "spawned_op",
                Duration::from_millis(50),
                async {
                    tokio::task::yield_now().await;
                    Ok::<_, &str>(7)
                },
            )
            .await
        });
        assert_eq!(fut.await, Ok(99));
        assert_eq!(handle.await.unwrap(), Ok(7));
    }
}

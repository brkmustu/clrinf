use clrinf_core::RequestContext;
use std::future::Future;
use std::time::{Duration, Instant};

/// Observes async persistence operations with structured [`RequestContext`] spans and slow-query
/// warnings when execution exceeds `slow_threshold`.
#[derive(Clone, Copy, Debug)]
pub struct QueryObserver {
    pub slow_threshold: Duration,
}

impl Default for QueryObserver {
    fn default() -> Self {
        Self {
            slow_threshold: Duration::from_millis(200),
        }
    }
}

impl QueryObserver {
    pub fn new(slow_threshold: Duration) -> Self {
        Self { slow_threshold }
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
        observe_query(ctx, operation, self.slow_threshold, fut).await
    }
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
    let _enter = span.enter();
    let started = Instant::now();
    let result = fut.await;
    let elapsed = started.elapsed();
    if elapsed >= slow_threshold {
        tracing::warn!(
            db.op = operation,
            elapsed_ms = elapsed.as_millis() as u64,
            tenant_id = tenant_id,
            correlation_id = correlation_id,
            "slow parsql query detected"
        );
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn query_observer_propagates_ok_and_err() {
        let ctx = RequestContext::new("tenant-obs", "corr-1", "caus-1").unwrap();
        let observer = QueryObserver::new(Duration::from_millis(1));
        let ok = observer
            .run(Some(&ctx), "select_user", async { Ok::<_, &str>(42) })
            .await;
        assert_eq!(ok, Ok(42));

        let err = observer
            .run(None, "failing_op", async { Err::<i32, _>("boom") })
            .await;
        assert_eq!(err, Err("boom"));
    }
}

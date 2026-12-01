use crate::AppError;
use axum::{
    body::{Body, to_bytes},
    extract::{Request, State},
    http::{HeaderName, HeaderValue, StatusCode, header::CONTENT_TYPE},
    middleware::Next,
    response::{IntoResponse, Response},
};
use clrinf_core::{
    RequestContext,
    idempotency::{IdempotencyClaim, IdempotencyKey, IdempotencyStore},
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// Configuration for [`idempotency_middleware`].
///
/// Record expiration TTL is configured on the underlying [`IdempotencyStore`] implementation
/// (for example via `.with_ttl_ms(...)`).
pub struct IdempotencyConfig<S> {
    pub store: Arc<S>,
    pub header_name: String,
    pub max_response_bytes: usize,
}

impl<S> Clone for IdempotencyConfig<S> {
    fn clone(&self) -> Self {
        Self {
            store: Arc::clone(&self.store),
            header_name: self.header_name.clone(),
            max_response_bytes: self.max_response_bytes,
        }
    }
}

impl<S> IdempotencyConfig<S> {
    pub fn new(store: Arc<S>) -> Self {
        Self {
            store,
            header_name: "idempotency-key".to_string(),
            max_response_bytes: 1024 * 1024,
        }
    }

    pub fn with_header_name(mut self, header_name: impl Into<String>) -> Self {
        self.header_name = header_name.into();
        self
    }

    pub fn with_max_response_bytes(mut self, max_response_bytes: usize) -> Self {
        self.max_response_bytes = max_response_bytes;
        self
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedHttpResponse {
    status: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    content_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    body: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    body_bytes: Option<Vec<u8>>,
}

impl CachedHttpResponse {
    fn from_parts(status: StatusCode, content_type: Option<String>, bytes: &[u8]) -> Self {
        match std::str::from_utf8(bytes) {
            Ok(text) => Self {
                status: status.as_u16(),
                content_type,
                body: Some(text.to_owned()),
                body_bytes: None,
            },
            Err(_) => Self {
                status: status.as_u16(),
                content_type,
                body: None,
                body_bytes: Some(bytes.to_vec()),
            },
        }
    }

    fn into_replayed_response(self) -> Result<Response, AppError> {
        let status = StatusCode::from_u16(self.status)
            .map_err(|_| AppError::Internal("Invalid cached HTTP status code".into()))?;
        let raw_bytes = if let Some(text) = self.body {
            text.into_bytes()
        } else {
            self.body_bytes.unwrap_or_default()
        };
        let mut response = Response::builder().status(status);
        if let Some(ct) = self.content_type
            && let Ok(val) = HeaderValue::from_str(&ct)
        {
            response = response.header(CONTENT_TYPE, val);
        }
        response = response.header("x-idempotent-replayed", HeaderValue::from_static("true"));
        response
            .body(Body::from(raw_bytes))
            .map_err(|e| AppError::Internal(format!("Failed to build replayed response: {e}")))
    }
}

fn extract_idempotency_key(
    req: &Request,
    header_name: &str,
) -> Result<Option<String>, Box<Response>> {
    let Ok(name) = HeaderName::from_bytes(header_name.as_bytes()) else {
        return Err(Box::new(
            AppError::Internal("Invalid configured idempotency header name".into()).into_response(),
        ));
    };
    let mut values = req.headers().get_all(&name).iter();
    let Some(first) = values.next() else {
        return Ok(None);
    };
    if values.next().is_some() {
        return Err(Box::new(
            AppError::bad_request_code(
                "INVALID_IDEMPOTENCY_KEY",
                format!("Duplicate {header_name} header"),
            )
            .into_response(),
        ));
    }
    let Ok(raw) = first.to_str() else {
        return Err(Box::new(
            AppError::bad_request_code(
                "INVALID_IDEMPOTENCY_KEY",
                format!("Invalid UTF-8 in {header_name} header"),
            )
            .into_response(),
        ));
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(Box::new(
            AppError::bad_request_code(
                "INVALID_IDEMPOTENCY_KEY",
                format!("{header_name} header must not be empty"),
            )
            .into_response(),
        ));
    }
    Ok(Some(trimmed.to_owned()))
}

/// Axum middleware providing HTTP idempotency backed by an [`IdempotencyStore`].
pub async fn idempotency_middleware<S: IdempotencyStore>(
    State(config): State<IdempotencyConfig<S>>,
    req: Request,
    next: Next,
) -> Response {
    let idem_key = match extract_idempotency_key(&req, &config.header_name) {
        Ok(Some(k)) => k,
        Ok(None) => return next.run(req).await,
        Err(resp) => return *resp,
    };

    let Some(ctx) = req.extensions().get::<RequestContext>().cloned() else {
        return AppError::bad_request_code(
            "MISSING_CONTEXT",
            "RequestContext is required when idempotency-key is supplied",
        )
        .into_response();
    };

    let operation = format!("{}:{}", req.method().as_str(), req.uri().path());
    let key = IdempotencyKey {
        tenant_id: ctx.tenant_id,
        operation,
        key: idem_key,
    };

    let token = match config.store.claim(&key).await {
        Ok(IdempotencyClaim::Acquired { token }) => token,
        Ok(IdempotencyClaim::Completed { result }) => {
            return match serde_json::from_value::<CachedHttpResponse>(result) {
                Ok(cached) => match cached.into_replayed_response() {
                    Ok(resp) => resp,
                    Err(err) => err.into_response(),
                },
                Err(err) => AppError::Internal(format!(
                    "Failed to decode cached idempotent response: {err}"
                ))
                .into_response(),
            };
        }
        Ok(IdempotencyClaim::Busy) => {
            return AppError::conflict_code(
                "IDEMPOTENCY_IN_PROGRESS",
                "A request with this idempotency key is already in progress",
            )
            .into_response();
        }
        Err(err) => {
            tracing::error!(error = %err, "idempotency claim failed");
            return AppError::Unavailable("Idempotency store unavailable".into()).into_response();
        }
    };

    let response = next.run(req).await;
    if response.status().is_server_error() {
        if let Err(err) = config.store.release(&key, &token).await {
            tracing::warn!(error = %err, "failed to release idempotency claim after 5xx");
        }
        return response;
    }

    let (parts, body) = response.into_parts();
    let bytes = match to_bytes(body, config.max_response_bytes).await {
        Ok(bytes) => bytes,
        Err(err) => {
            if let Err(rel_err) = config.store.release(&key, &token).await {
                tracing::warn!(error = %rel_err, "failed to release idempotency claim");
            }
            return AppError::internal_code(
                "IDEMPOTENCY_BODY_TOO_LARGE",
                format!("Response exceeded idempotency buffer limit: {err}"),
            )
            .into_response();
        }
    };

    let content_type = parts
        .headers
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let cached = CachedHttpResponse::from_parts(parts.status, content_type, &bytes);
    match serde_json::to_value(cached) {
        Ok(value) => {
            if let Err(err) = config.store.complete(&key, &token, value).await {
                tracing::warn!(error = %err, "failed to persist idempotent response");
            }
        }
        Err(err) => {
            tracing::warn!(error = %err, "failed to serialize cached idempotent response");
        }
    }

    Response::from_parts(parts, Body::from(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ContextConfig, context_middleware_with};
    use axum::{Json, Router, http::Request as HttpRequest, middleware, routing::post};
    use clrinf_core::idempotency::{IdempotencyError, IdempotencyResult};
    use serde_json::{Value, json};
    use std::collections::HashMap;
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tower::ServiceExt;
    use uuid::Uuid;

    #[derive(Clone)]
    enum Slot {
        InFlight(String),
        Completed(Value),
    }

    #[derive(Default)]
    struct MockIdempotencyStore {
        slots: Mutex<HashMap<(String, String, String), Slot>>,
    }

    impl MockIdempotencyStore {
        fn insert_in_flight(&self, tenant: &str, op: &str, key: &str, token: &str) {
            self.slots.lock().unwrap().insert(
                (tenant.into(), op.into(), key.into()),
                Slot::InFlight(token.into()),
            );
        }
    }

    impl IdempotencyStore for MockIdempotencyStore {
        fn claim(
            &self,
            key: &IdempotencyKey,
        ) -> Pin<Box<dyn Future<Output = IdempotencyResult<IdempotencyClaim>> + Send + '_>>
        {
            let key = key.clone();
            Box::pin(async move {
                let mut slots = self.slots.lock().unwrap();
                let map_key = (key.tenant_id, key.operation, key.key);
                match slots.get(&map_key) {
                    Some(Slot::Completed(val)) => Ok(IdempotencyClaim::Completed {
                        result: val.clone(),
                    }),
                    Some(Slot::InFlight(_)) => Ok(IdempotencyClaim::Busy),
                    None => {
                        let token = Uuid::new_v4().to_string();
                        slots.insert(map_key, Slot::InFlight(token.clone()));
                        Ok(IdempotencyClaim::Acquired { token })
                    }
                }
            })
        }

        fn complete(
            &self,
            key: &IdempotencyKey,
            token: &str,
            result: Value,
        ) -> Pin<Box<dyn Future<Output = IdempotencyResult<()>> + Send + '_>> {
            let key = key.clone();
            let token = token.to_owned();
            Box::pin(async move {
                let mut slots = self.slots.lock().unwrap();
                let map_key = (key.tenant_id, key.operation, key.key);
                match slots.get_mut(&map_key) {
                    Some(slot @ Slot::InFlight(_)) => {
                        if matches!(slot, Slot::InFlight(t) if t == &token) {
                            *slot = Slot::Completed(result);
                            Ok(())
                        } else {
                            Err(IdempotencyError::NotOwned)
                        }
                    }
                    _ => Err(IdempotencyError::NotOwned),
                }
            })
        }

        fn release(
            &self,
            key: &IdempotencyKey,
            token: &str,
        ) -> Pin<Box<dyn Future<Output = IdempotencyResult<()>> + Send + '_>> {
            let key = key.clone();
            let token = token.to_owned();
            Box::pin(async move {
                let mut slots = self.slots.lock().unwrap();
                let map_key = (key.tenant_id, key.operation, key.key);
                match slots.get(&map_key) {
                    Some(Slot::InFlight(t)) if t == &token => {
                        slots.remove(&map_key);
                        Ok(())
                    }
                    _ => Err(IdempotencyError::NotOwned),
                }
            })
        }
    }

    fn build_router(
        store: Arc<MockIdempotencyStore>,
        calls: Arc<AtomicUsize>,
        with_ctx: bool,
    ) -> Router {
        let cfg = IdempotencyConfig::new(store);
        let base = Router::new()
            .route(
                "/orders",
                post({
                    let calls = Arc::clone(&calls);
                    move || {
                        let calls = Arc::clone(&calls);
                        async move {
                            let n = calls.fetch_add(1, Ordering::SeqCst) + 1;
                            (StatusCode::CREATED, Json(json!({ "order_seq": n })))
                        }
                    }
                }),
            )
            .layer(middleware::from_fn_with_state(cfg, idempotency_middleware));
        if with_ctx {
            base.layer(middleware::from_fn_with_state(
                ContextConfig::strict(),
                context_middleware_with,
            ))
        } else {
            base
        }
    }

    #[tokio::test]
    async fn idempotency_passes_through_without_header() {
        let store = Arc::new(MockIdempotencyStore::default());
        let calls = Arc::new(AtomicUsize::new(0));
        let app = build_router(store, Arc::clone(&calls), false);

        for expected in [1, 2] {
            let req = HttpRequest::builder()
                .method("POST")
                .uri("/orders")
                .body(Body::empty())
                .unwrap();
            let resp = app.clone().oneshot(req).await.unwrap();
            assert_eq!(resp.status(), StatusCode::CREATED);
            assert!(resp.headers().get("x-idempotent-replayed").is_none());
            let body: Value =
                serde_json::from_slice(&to_bytes(resp.into_body(), 4096).await.unwrap()).unwrap();
            assert_eq!(body["order_seq"], expected);
        }
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn idempotency_fails_closed_400_when_context_missing() {
        let store = Arc::new(MockIdempotencyStore::default());
        let calls = Arc::new(AtomicUsize::new(0));
        let app = build_router(store, Arc::clone(&calls), false);

        let req = HttpRequest::builder()
            .method("POST")
            .uri("/orders")
            .header("idempotency-key", "k-missing-ctx")
            .body(Body::empty())
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
        let body: Value =
            serde_json::from_slice(&to_bytes(resp.into_body(), 4096).await.unwrap()).unwrap();
        assert_eq!(body["error_code"], "MISSING_CONTEXT");
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn idempotency_caches_first_response_and_replays_second() {
        let store = Arc::new(MockIdempotencyStore::default());
        let calls = Arc::new(AtomicUsize::new(0));
        let app = build_router(store, Arc::clone(&calls), true);

        let req1 = HttpRequest::builder()
            .method("POST")
            .uri("/orders")
            .header("x-tenant-id", "tenant-1")
            .header("idempotency-key", "order-123")
            .body(Body::empty())
            .unwrap();
        let resp1 = app.clone().oneshot(req1).await.unwrap();
        assert_eq!(resp1.status(), StatusCode::CREATED);
        assert!(resp1.headers().get("x-idempotent-replayed").is_none());
        let body1: Value =
            serde_json::from_slice(&to_bytes(resp1.into_body(), 4096).await.unwrap()).unwrap();
        assert_eq!(body1["order_seq"], 1);

        let req2 = HttpRequest::builder()
            .method("POST")
            .uri("/orders")
            .header("x-tenant-id", "tenant-1")
            .header("idempotency-key", "order-123")
            .body(Body::empty())
            .unwrap();
        let resp2 = app.oneshot(req2).await.unwrap();
        assert_eq!(resp2.status(), StatusCode::CREATED);
        assert_eq!(
            resp2
                .headers()
                .get("x-idempotent-replayed")
                .and_then(|v| v.to_str().ok()),
            Some("true")
        );
        assert_eq!(
            resp2
                .headers()
                .get(CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
            Some("application/json")
        );
        let body2: Value =
            serde_json::from_slice(&to_bytes(resp2.into_body(), 4096).await.unwrap()).unwrap();
        assert_eq!(body2["order_seq"], 1);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn idempotency_returns_409_when_in_progress() {
        let store = Arc::new(MockIdempotencyStore::default());
        store.insert_in_flight("tenant-1", "POST:/orders", "busy-key", "other-worker");
        let calls = Arc::new(AtomicUsize::new(0));
        let app = build_router(store, Arc::clone(&calls), true);

        let req = HttpRequest::builder()
            .method("POST")
            .uri("/orders")
            .header("x-tenant-id", "tenant-1")
            .header("idempotency-key", "busy-key")
            .body(Body::empty())
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::CONFLICT);
        let body: Value =
            serde_json::from_slice(&to_bytes(resp.into_body(), 4096).await.unwrap()).unwrap();
        assert_eq!(body["error_code"], "IDEMPOTENCY_IN_PROGRESS");
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn idempotency_releases_claim_on_5xx_so_retry_succeeds() {
        let store = Arc::new(MockIdempotencyStore::default());
        let calls = Arc::new(AtomicUsize::new(0));
        let cfg = IdempotencyConfig::new(Arc::clone(&store));
        let app = Router::new()
            .route(
                "/flaky",
                post({
                    let calls = Arc::clone(&calls);
                    move || {
                        let calls = Arc::clone(&calls);
                        async move {
                            let n = calls.fetch_add(1, Ordering::SeqCst) + 1;
                            if n == 1 {
                                (
                                    StatusCode::INTERNAL_SERVER_ERROR,
                                    Json(json!({ "err": "boom" })),
                                )
                            } else {
                                (StatusCode::OK, Json(json!({ "attempt": n })))
                            }
                        }
                    }
                }),
            )
            .layer(middleware::from_fn_with_state(cfg, idempotency_middleware))
            .layer(middleware::from_fn_with_state(
                ContextConfig::strict(),
                context_middleware_with,
            ));

        let req1 = HttpRequest::builder()
            .method("POST")
            .uri("/flaky")
            .header("x-tenant-id", "tenant-1")
            .header("idempotency-key", "flaky-1")
            .body(Body::empty())
            .unwrap();
        let resp1 = app.clone().oneshot(req1).await.unwrap();
        assert_eq!(resp1.status(), StatusCode::INTERNAL_SERVER_ERROR);

        let req2 = HttpRequest::builder()
            .method("POST")
            .uri("/flaky")
            .header("x-tenant-id", "tenant-1")
            .header("idempotency-key", "flaky-1")
            .body(Body::empty())
            .unwrap();
        let resp2 = app.oneshot(req2).await.unwrap();
        assert_eq!(resp2.status(), StatusCode::OK);
        let body2: Value =
            serde_json::from_slice(&to_bytes(resp2.into_body(), 4096).await.unwrap()).unwrap();
        assert_eq!(body2["attempt"], 2);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }
}

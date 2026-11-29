use axum::{
    body::{to_bytes, Body},
    http::{Request, StatusCode},
    middleware,
    response::IntoResponse,
    routing::{get, post},
    Json, Router,
};
use clrinf_adapters::{
    context_middleware, context_middleware_with, propagate_context, AppError, ContextConfig,
    ErrorWireFormat,
};
use clrinf_core::{BusinessRuleViolation, ErrorEnvelope, RequestContext};
use serde_json::{json, Value};
use tower::ServiceExt;

fn router() -> Router {
    Router::new()
        .route(
            "/error",
            get(|| async { Err::<(), _>(AppError::Forbidden("Not allowed".into())) }),
        )
        .route(
            "/json",
            post(|Json(value): Json<Value>| async { Json(value) }),
        )
        .layer(middleware::from_fn(context_middleware))
}

#[tokio::test]
async fn contextual_error_is_exact_contract_and_headers_propagate() {
    let mut request = Request::builder()
        .uri("/error")
        .body(Body::empty())
        .unwrap();
    propagate_context(
        request.headers_mut(),
        &RequestContext::new("tenant", "workflow", "cause").unwrap(),
    )
    .unwrap();
    let response = router().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert_eq!(response.headers()["x-tenant-id"], "tenant");
    assert_eq!(response.headers()["x-correlation-id"], "workflow");
    assert_eq!(response.headers()["x-causation-id"], "cause");
    let value: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(
        value,
        json!({"error_code":"FORBIDDEN","message":"Not allowed","correlation_id":"workflow","tenant_id":"tenant","retryable":false})
    );
}

#[tokio::test]
async fn malformed_json_uses_same_error_contract() {
    let request = Request::builder()
        .method("POST")
        .uri("/json")
        .header("x-tenant-id", "tenant")
        .header("content-type", "application/json")
        .body(Body::from("{"))
        .unwrap();
    let response = router().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let value: ErrorEnvelope =
        serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(value.tenant_id, "tenant");
    assert!(!value.correlation_id.is_empty());
    assert!(!value.retryable);
}

#[tokio::test]
async fn absent_malformed_or_duplicate_tenants_are_rejected_without_default() {
    for tenants in [
        vec![],
        vec![""],
        vec!["tenant,other"],
        vec!["tenant", "other"],
    ] {
        let mut builder = Request::builder().uri("/error");
        for tenant in tenants {
            builder = builder.header("x-tenant-id", tenant);
        }
        let response = router()
            .oneshot(builder.body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let value: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
        assert_eq!(value["error_code"], "INVALID_CONTEXT");
        assert_eq!(value["tenant_id"], "");
    }
}

#[tokio::test]
async fn payload_too_large_rate_limit_and_business_rule_errors_work() {
    let custom_format = std::sync::Arc::new(
        |status: StatusCode,
         code: &str,
         msg: &str,
         ctx: Option<&RequestContext>,
         retryable: bool| {
            json!({
                "status": status.as_u16(),
                "error": msg,
                "code": code,
                "tenant": ctx.map(|c| c.tenant_id.as_str()).unwrap_or(""),
                "retryable": retryable,
            })
        },
    );
    let cfg = ContextConfig::permissive("public")
        .with_error_format(ErrorWireFormat::Custom(custom_format));
    let app = Router::new()
        .route(
            "/big",
            get(|| async { Err::<(), _>(AppError::PayloadTooLarge("max 10mb".into())) }),
        )
        .route(
            "/limit",
            get(|| async {
                Err::<(), _>(AppError::TooManyRequests {
                    message: "slow down".into(),
                    retry_after_secs: Some(30),
                })
            }),
        )
        .route(
            "/rule",
            get(|| async {
                Err::<(), _>(AppError::from(BusinessRuleViolation::new(
                    "QUOTA_EXCEEDED",
                    "Quota exceeded",
                )))
            }),
        )
        .layer(axum::middleware::from_fn_with_state(
            cfg,
            context_middleware_with,
        ));

    let big = app
        .clone()
        .oneshot(Request::builder().uri("/big").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(big.status(), StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(big.headers()["x-tenant-id"], "public");

    let limit = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/limit")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(limit.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(limit.headers()["retry-after"], "30");
    let limit_body: Value =
        serde_json::from_slice(&to_bytes(limit.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(limit_body["retryable"], true);
    assert_eq!(limit_body["error"], "slow down");

    let rule = app
        .oneshot(Request::builder().uri("/rule").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(rule.status(), StatusCode::UNPROCESSABLE_ENTITY);
    let rule_body: Value =
        serde_json::from_slice(&to_bytes(rule.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(rule_body["code"], "QUOTA_EXCEEDED");
    assert_eq!(rule_body["tenant"], "public");
}

#[tokio::test]
async fn error_field_with_context_rule_status_override_and_health_passthrough_work() {
    use clrinf_adapters::health_router;
    use clrinf_core::{
        health::{HealthProbe, HealthState, ProbeReport},
        rules::RulePipeline,
    };
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::Arc;

    struct DegradedProbe;
    impl HealthProbe for DegradedProbe {
        fn name(&self) -> &str {
            "db"
        }

        fn check(&self) -> Pin<Box<dyn Future<Output = ProbeReport> + Send + '_>> {
            Box::pin(async {
                ProbeReport {
                    name: "db".into(),
                    state: HealthState::Unhealthy,
                    detail: Some("connection refused".into()),
                    latency_ms: 4,
                }
            })
        }
    }

    assert_eq!(
        AppError::unauthorized_code("TOKEN_REVOKED", "revoked").status(),
        StatusCode::UNAUTHORIZED
    );

    let cfg = ContextConfig::permissive("public")
        .with_error_format(ErrorWireFormat::ErrorFieldWithContext);

    let app = health_router(vec![Arc::new(DegradedProbe)])
        .route(
            "/rule-conflict",
            get(|| async {
                let pipe = RulePipeline::<String>::new().check_with_status(
                    1,
                    409,
                    "ALREADY_EXISTS",
                    |s, _| s != "dup",
                    "Duplicate record",
                );
                let ctx = RequestContext::root("t1").unwrap();
                pipe.evaluate(&"dup".into(), &ctx)
                    .await
                    .map_err(AppError::from)
            }),
        )
        .layer(axum::middleware::from_fn_with_state(
            cfg,
            context_middleware_with,
        ));

    let conflict = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/rule-conflict")
                .header("x-correlation-id", "corr-xyz")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(conflict.status(), StatusCode::CONFLICT);
    let c_body: Value =
        serde_json::from_slice(&to_bytes(conflict.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(c_body["code"], "ALREADY_EXISTS");
    assert_eq!(c_body["error"], "Duplicate record");
    assert_eq!(c_body["correlation_id"], "corr-xyz");
    assert_eq!(c_body["tenant_id"], "public");

    let health = app
        .oneshot(
            Request::builder()
                .uri("/health")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(health.status(), StatusCode::SERVICE_UNAVAILABLE);
    let h_body: Value =
        serde_json::from_slice(&to_bytes(health.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(h_body["status"], "unhealthy");
    assert_eq!(h_body["checks"][0]["name"], "db");

    // Remaining coded constructors: payload_too_large_code, too_many_requests_code, internal_code
    let coded_413 = AppError::payload_too_large_code("BLOB_TOO_LARGE", "Blob limit exceeded");
    assert_eq!(coded_413.status(), StatusCode::PAYLOAD_TOO_LARGE);
    let r_413 = coded_413.into_response();
    let b_413: Value =
        serde_json::from_slice(&to_bytes(r_413.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(b_413["error_code"], "BLOB_TOO_LARGE");

    let coded_429 = AppError::too_many_requests_code("LOGIN_RATE_LIMIT", "Slow down", Some(17));
    assert_eq!(coded_429.status(), StatusCode::TOO_MANY_REQUESTS);
    let r_429 = coded_429.into_response();
    assert_eq!(r_429.headers()["retry-after"], "17");
    let b_429: Value =
        serde_json::from_slice(&to_bytes(r_429.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(b_429["error_code"], "LOGIN_RATE_LIMIT");
    assert_eq!(b_429["retryable"], true);

    let coded_500 = AppError::internal_code("CRYPTO_FAILURE", "Unexpected sealing error");
    assert_eq!(coded_500.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let r_500 = coded_500.into_response();
    let b_500: Value =
        serde_json::from_slice(&to_bytes(r_500.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(b_500["error_code"], "CRYPTO_FAILURE");
    assert_eq!(b_500["message"], "Unexpected sealing error");
}

#[tokio::test]
async fn concurrency_guard_keyed_limiter_and_service_builder_work() {
    use axum::Extension;
    use clrinf_adapters::{ConcurrencyGuard, KeyedConnectionLimiter, ServiceBuilder};
    use clrinf_core::{
        health::{HealthProbe, HealthState, ProbeReport},
        RequestContext,
    };
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::Arc;
    use std::time::Duration;

    let guard = ConcurrencyGuard::new(1)
        .with_wait_timeout(Duration::from_millis(5))
        .with_retry_after_secs(3)
        .with_error_code("ARGON2_BUSY", "Hasher saturated");
    let permit = guard.try_acquire().unwrap();
    let busy = guard.acquire().await.unwrap_err();
    assert_eq!(busy.status(), StatusCode::TOO_MANY_REQUESTS);
    drop(permit);
    assert!(guard.try_acquire().is_ok());

    let limiter = KeyedConnectionLimiter::new();
    let p1 = limiter.try_acquire("user-1", 1).unwrap();
    assert_eq!(limiter.active_count("user-1"), 1);
    assert_eq!(
        limiter.try_acquire("user-1", 1).err().unwrap().status(),
        StatusCode::TOO_MANY_REQUESTS
    );
    drop(p1);
    assert_eq!(limiter.active_count("user-1"), 0);
    assert!(limiter.try_acquire("user-1", 1).is_ok());

    struct OkProbe;
    impl HealthProbe for OkProbe {
        fn name(&self) -> &str {
            "ok"
        }
        fn check(&self) -> Pin<Box<dyn Future<Output = ProbeReport> + Send + '_>> {
            Box::pin(async {
                ProbeReport {
                    name: "ok".into(),
                    state: HealthState::Healthy,
                    detail: None,
                    latency_ms: 1,
                }
            })
        }
    }

    let app = ServiceBuilder::new()
        .with_router(Router::new().route(
            "/ping",
            get(|Extension(ctx): Extension<RequestContext>| async move { ctx.tenant_id }),
        ))
        .with_health_probes(vec![Arc::new(OkProbe)])
        .with_context(ContextConfig::permissive("public"))
        .with_body_limit(1024)
        .with_no_store(true)
        .build();

    let ping = app
        .clone()
        .oneshot(Request::builder().uri("/ping").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(ping.status(), StatusCode::OK);
    assert_eq!(ping.headers()["cache-control"], "no-store");

    let health = app
        .oneshot(
            Request::builder()
                .uri("/health")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(health.status(), StatusCode::OK);
}

#[tokio::test]
async fn tracing_only_context_preserves_plain_errors_and_ignores_bad_headers() {
    let app = Router::new()
        .route(
            "/ctx",
            get(
                |axum::Extension(ctx): axum::Extension<RequestContext>| async move { ctx.tenant_id },
            ),
        )
        .route(
            "/legacy-err",
            get(|| async { (StatusCode::NOT_FOUND, "legacy-404-body") }),
        )
        .layer(middleware::from_fn_with_state(
            ContextConfig::tracing_only("default-tenant"),
            context_middleware_with,
        ));

    let bad_hdr_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/ctx")
                .header("x-tenant-id", "bad,tenant")
                .header("x-correlation-id", "bad corr")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bad_hdr_resp.status(), StatusCode::OK);
    assert!(bad_hdr_resp.headers().get("x-tenant-id").is_none());
    assert_eq!(
        to_bytes(bad_hdr_resp.into_body(), 4096).await.unwrap(),
        &b"default-tenant"[..]
    );

    let legacy_resp = app
        .oneshot(
            Request::builder()
                .uri("/legacy-err")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(legacy_resp.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        to_bytes(legacy_resp.into_body(), 4096).await.unwrap(),
        &b"legacy-404-body"[..]
    );
}

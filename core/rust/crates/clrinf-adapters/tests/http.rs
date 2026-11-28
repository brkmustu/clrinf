use axum::{
    body::{to_bytes, Body},
    http::{Request, StatusCode},
    middleware,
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

use axum::{
    body::{to_bytes, Body},
    http::{Request, StatusCode},
    middleware,
    routing::{get, post},
    Extension, Json, Router,
};
use clrinf_adapters::{
    auth_middleware, context_middleware_with, origin_allowlist_middleware, AuthConfig,
    ContextConfig, ErrorWireFormat, OriginAllowlist,
};
use clrinf_core::{
    auth::{AuthError, AuthResult, Claims, TokenService},
    RequestContext,
};
use serde_json::{json, Value};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use tower::ServiceExt;

struct StubTokenService;

impl TokenService for StubTokenService {
    fn create_token(
        &self,
        claims: &Claims,
    ) -> Pin<Box<dyn Future<Output = AuthResult<String>> + Send + '_>> {
        let token = format!("{}:{}", claims.sub, claims.tenant_id);
        Box::pin(async move { Ok(token) })
    }

    fn verify_token(
        &self,
        token: &str,
    ) -> Pin<Box<dyn Future<Output = AuthResult<Claims>> + Send + '_>> {
        let token = token.to_owned();
        Box::pin(async move {
            if token == "expired" {
                return Err(AuthError::TokenExpired);
            }
            let Some((sub, tenant_id)) = token.split_once(':') else {
                return Err(AuthError::InvalidToken("malformed token".into()));
            };
            Ok(Claims {
                sub: sub.into(),
                tenant_id: tenant_id.into(),
                roles: vec!["member".into()],
                exp: 9_999_999_999,
                iat: 1,
            })
        })
    }
}

#[tokio::test]
async fn origin_allowlist_enforces_exact_origins_and_optional_missing() {
    let allowlist = OriginAllowlist::from_csv("https://app.example.com, https://admin.example.com");
    let app = Router::new()
        .route("/ws", post(|| async { StatusCode::OK }))
        .layer(middleware::from_fn_with_state(
            allowlist,
            origin_allowlist_middleware,
        ));

    let missing_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/ws")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(missing_resp.status(), StatusCode::FORBIDDEN);

    let bad_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/ws")
                .header("origin", "https://evil.example.com")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bad_resp.status(), StatusCode::FORBIDDEN);

    let ok_resp = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/ws")
                .header("origin", "HTTPS://App.Example.com")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ok_resp.status(), StatusCode::OK);
}

#[tokio::test]
async fn auth_middleware_accepts_bearer_or_cookie_and_enriches_permissive_context() {
    let auth_cfg = AuthConfig::new(Arc::new(StubTokenService)).with_cookie_name("clrinf_session");
    let ctx_cfg =
        ContextConfig::permissive("anonymous").with_error_format(ErrorWireFormat::ErrorField);

    let app = Router::new()
        .route(
            "/me",
            get(
                |Extension(ctx): Extension<RequestContext>,
                 Extension(claims): Extension<Claims>| async move {
                    Json(json!({
                        "sub": claims.sub,
                        "ctx_tenant": ctx.tenant_id,
                    }))
                },
            ),
        )
        .layer(middleware::from_fn_with_state(auth_cfg, auth_middleware))
        .layer(middleware::from_fn_with_state(
            ctx_cfg,
            context_middleware_with,
        ));

    // Missing credentials triggers ErrorField wire format.
    let unauth = app
        .clone()
        .oneshot(Request::builder().uri("/me").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);
    let body: Value =
        serde_json::from_slice(&to_bytes(unauth.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(body["code"], "MISSING_CREDENTIALS");
    assert!(body["error"].as_str().is_some());

    // Cookie authentication enriches RequestContext tenant_id and propagates response header.
    let ok = app
        .oneshot(
            Request::builder()
                .uri("/me")
                .header("cookie", "other=1; clrinf_session=user-42:tenant-jwt")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ok.status(), StatusCode::OK);
    assert_eq!(ok.headers()["x-tenant-id"], "tenant-jwt");
    let payload: Value =
        serde_json::from_slice(&to_bytes(ok.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(payload["sub"], "user-42");
    assert_eq!(payload["ctx_tenant"], "tenant-jwt");
}

#[tokio::test]
async fn context_middleware_with_allow_missing_origin_passthrough() {
    let allowlist = OriginAllowlist::new(["https://trusted.local"]).allow_missing_origin(true);
    let app = Router::new()
        .route("/ping", get(|| async { "pong" }))
        .layer(middleware::from_fn_with_state(
            allowlist,
            origin_allowlist_middleware,
        ));
    let resp = app
        .oneshot(Request::builder().uri("/ping").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
}

#[tokio::test]
async fn bearer_extraction_handles_multibyte_utf8_safely_and_cswsh_policy_works() {
    use axum::http::HeaderMap;
    use clrinf_adapters::{
        extract_bearer_token, typed_auth_middleware, MissingOriginPolicy, TypedAuthConfig,
    };
    use clrinf_core::auth::{ClaimsContext, RevocationChecker, TypedTokenService};

    // Previously `trimmed[..7]` panicked on multibyte UTF-8 inside the first 7 bytes.
    let mut headers = HeaderMap::new();
    headers.insert("authorization", "aaaaaa€token".parse().unwrap());
    assert!(extract_bearer_token(&headers).is_none());

    let mut ok_headers = HeaderMap::new();
    ok_headers.insert("authorization", "  bEaReR   abc.def  ".parse().unwrap());
    assert_eq!(extract_bearer_token(&ok_headers), Some("abc.def"));

    // Trailing slash normalization + MissingOriginPolicy::AllowOnlyWithBearerAndNoCookie
    let allowlist = OriginAllowlist::new(["https://app.example.com/"])
        .with_missing_origin_policy(MissingOriginPolicy::AllowOnlyWithBearerAndNoCookie);
    assert!(allowlist.is_allowed("https://app.example.com"));

    let origin_app = Router::new()
        .route("/ws", get(|| async { StatusCode::OK }))
        .layer(middleware::from_fn_with_state(
            allowlist,
            origin_allowlist_middleware,
        ));

    // Missing origin + Cookie -> rejected (CSWSH guard)
    let cookie_no_origin = origin_app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/ws")
                .header("cookie", "sid=1")
                .header("authorization", "Bearer tok")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(cookie_no_origin.status(), StatusCode::FORBIDDEN);

    // Missing origin + Bearer (no cookie) -> allowed
    let bearer_no_origin = origin_app
        .oneshot(
            Request::builder()
                .uri("/ws")
                .header("authorization", "Bearer tok")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bearer_no_origin.status(), StatusCode::OK);

    // Custom typed claims + revocation check
    #[derive(Clone)]
    struct CustomClaims {
        jti: String,
        tenant: String,
    }
    impl ClaimsContext for CustomClaims {
        fn tenant_id(&self) -> Option<&str> {
            Some(&self.tenant)
        }
        fn token_id(&self) -> Option<&str> {
            Some(&self.jti)
        }
    }
    struct CustomVerifier;
    impl TypedTokenService<CustomClaims> for CustomVerifier {
        fn verify_claims(
            &self,
            token: &str,
        ) -> Pin<Box<dyn Future<Output = AuthResult<CustomClaims>> + Send + '_>> {
            let tok = token.to_owned();
            Box::pin(async move {
                Ok(CustomClaims {
                    jti: tok,
                    tenant: "custom-t".into(),
                })
            })
        }
    }
    struct DenyRevoked;
    impl RevocationChecker for DenyRevoked {
        fn is_revoked(
            &self,
            token_id: &str,
        ) -> Pin<Box<dyn Future<Output = AuthResult<bool>> + Send + '_>> {
            let revoked = token_id == "revoked-jti";
            Box::pin(async move { Ok(revoked) })
        }
    }

    let typed_cfg = TypedAuthConfig::new(Arc::new(CustomVerifier))
        .with_revocation_checker(Arc::new(DenyRevoked));
    let authed_app = Router::new()
        .route(
            "/typed",
            get(|Extension(ctx): Extension<RequestContext>| async move { ctx.tenant_id }),
        )
        .layer(middleware::from_fn_with_state(
            typed_cfg,
            typed_auth_middleware,
        ));

    let revoked = authed_app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/typed")
                .header("authorization", "Bearer revoked-jti")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(revoked.status(), StatusCode::UNAUTHORIZED);
    let r_body: Value =
        serde_json::from_slice(&to_bytes(revoked.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(r_body["error_code"], "TOKEN_REVOKED");

    let valid = authed_app
        .oneshot(
            Request::builder()
                .uri("/typed")
                .header("authorization", "Bearer active-jti")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(valid.status(), StatusCode::OK);
    assert_eq!(
        to_bytes(valid.into_body(), 4096).await.unwrap(),
        &b"custom-t"[..]
    );
}

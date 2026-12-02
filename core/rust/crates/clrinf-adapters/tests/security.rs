use axum::{
    Extension, Json, Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode},
    middleware,
    routing::{get, post},
};
use clrinf_adapters::{
    AuthConfig, ContextConfig, ErrorWireFormat, OriginAllowlist, auth_middleware,
    context_middleware_with, origin_allowlist_middleware,
};
use clrinf_core::{
    RequestContext,
    auth::{AuthError, AuthResult, Claims, TokenService},
};
use serde_json::{Value, json};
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
        MissingOriginPolicy, TypedAuthConfig, extract_bearer_token, typed_auth_middleware,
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

#[tokio::test]
async fn validate_headers_rejects_multiple_origins_and_authenticated_extractor_works() {
    use axum::http::HeaderMap;
    use clrinf_adapters::{
        Authenticated, MissingOriginPolicy, TypedAuthConfig, typed_auth_middleware,
    };
    use clrinf_core::auth::{AuthResult, ClaimsContext, TypedTokenService};

    let allowlist = OriginAllowlist::new(["https://trusted.local"])
        .with_missing_origin_policy(MissingOriginPolicy::AllowOnlyWithBearerAndNoCookie);

    let mut multi_headers = HeaderMap::new();
    multi_headers.append("origin", "https://trusted.local".parse().unwrap());
    multi_headers.append("origin", "https://evil.local".parse().unwrap());
    let multi_err = allowlist.validate_headers(&multi_headers).unwrap_err();
    assert_eq!(multi_err.status(), StatusCode::FORBIDDEN);

    let mut bad_headers = HeaderMap::new();
    bad_headers.insert("origin", "https://evil.local".parse().unwrap());
    assert_eq!(
        allowlist
            .validate_headers(&bad_headers)
            .unwrap_err()
            .status(),
        StatusCode::FORBIDDEN
    );

    let mut good_headers = HeaderMap::new();
    good_headers.insert("origin", "https://trusted.local/".parse().unwrap());
    assert!(allowlist.validate_headers(&good_headers).is_ok());

    let mut bearer_headers = HeaderMap::new();
    bearer_headers.insert("authorization", "Bearer ok".parse().unwrap());
    assert!(allowlist.validate_headers(&bearer_headers).is_ok());

    // Authenticated<C> extractor present vs missing
    #[derive(Clone)]
    struct CustomClaims {
        sub: String,
    }
    impl ClaimsContext for CustomClaims {}
    struct StaticVerifier;
    impl TypedTokenService<CustomClaims> for StaticVerifier {
        fn verify_claims(
            &self,
            token: &str,
        ) -> Pin<Box<dyn Future<Output = AuthResult<CustomClaims>> + Send + '_>> {
            let sub = token.to_owned();
            Box::pin(async move { Ok(CustomClaims { sub }) })
        }
    }

    let authed_route = Router::new()
        .route(
            "/who",
            get(|Authenticated(claims): Authenticated<CustomClaims>| async move { claims.sub }),
        )
        .layer(middleware::from_fn_with_state(
            TypedAuthConfig::new(Arc::new(StaticVerifier)),
            typed_auth_middleware,
        ));

    let ok = authed_route
        .oneshot(
            Request::builder()
                .uri("/who")
                .header("authorization", "Bearer alice")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ok.status(), StatusCode::OK);
    assert_eq!(to_bytes(ok.into_body(), 4096).await.unwrap(), &b"alice"[..]);

    let missing_route = Router::new().route(
        "/who",
        get(|Authenticated(claims): Authenticated<CustomClaims>| async move { claims.sub }),
    );
    let missing = missing_route
        .oneshot(Request::builder().uri("/who").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(missing.status(), StatusCode::UNAUTHORIZED);
}

#[cfg(feature = "jwt-ed25519")]
#[tokio::test]
async fn ed25519_token_service_end_to_end_with_typed_auth_and_revocation() {
    use clrinf_adapters::{
        Authenticated, Ed25519TokenService, TypedAuthConfig, typed_auth_middleware,
    };
    use clrinf_core::auth::{AuthError, ClaimsContext, RevocationChecker};
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, Serialize, Deserialize)]
    struct JwtCustomClaims {
        sub: String,
        tenant_id: String,
        jti: String,
        exp: usize,
        iat: usize,
    }

    impl ClaimsContext for JwtCustomClaims {
        fn tenant_id(&self) -> Option<&str> {
            Some(&self.tenant_id)
        }

        fn token_id(&self) -> Option<&str> {
            Some(&self.jti)
        }
    }

    let seed = [7u8; 32];
    let issuer = Ed25519TokenService::<JwtCustomClaims>::from_seed(&seed)
        .unwrap()
        .with_kid("k1")
        .with_issuer("clrinf-auth");
    let pub_bytes = issuer.public_key_der().unwrap().to_vec();
    assert_eq!(pub_bytes.len(), 32);

    let verifier = Arc::new(
        Ed25519TokenService::<JwtCustomClaims>::from_public_der(&pub_bytes)
            .unwrap()
            .with_issuer("clrinf-auth"),
    );

    // Verify-only rejects token issuance
    let now_claims = JwtCustomClaims {
        sub: "u-9".into(),
        tenant_id: "t-ed".into(),
        jti: "jti-ok".into(),
        exp: 4_102_444_800,
        iat: 1_700_000_000,
    };
    assert!(verifier.issue_claims(&now_claims).is_err());

    let token = issuer.issue_claims(&now_claims).unwrap();
    let decoded = verifier.verify_claims_sync(&token).unwrap();
    assert_eq!(decoded.sub, "u-9");

    // Expired token -> AuthError::TokenExpired
    let expired_token = issuer
        .issue_claims(&JwtCustomClaims {
            jti: "jti-exp".into(),
            exp: 100,
            ..now_claims.clone()
        })
        .unwrap();
    assert!(matches!(
        verifier.verify_claims_sync(&expired_token),
        Err(AuthError::TokenExpired)
    ));

    // Wrong key -> AuthError::InvalidToken
    let other_ephemeral = Ed25519TokenService::<JwtCustomClaims>::generate_ephemeral().unwrap();
    assert!(matches!(
        other_ephemeral.verify_claims_sync(&token),
        Err(AuthError::InvalidToken(_))
    ));

    struct RevokeOne;
    impl RevocationChecker for RevokeOne {
        fn is_revoked(
            &self,
            token_id: &str,
        ) -> Pin<Box<dyn Future<Output = clrinf_core::auth::AuthResult<bool>> + Send + '_>>
        {
            let revoked = token_id == "jti-revoked";
            Box::pin(async move { Ok(revoked) })
        }
    }

    let cfg = TypedAuthConfig::new(verifier).with_revocation_checker(Arc::new(RevokeOne));
    let app = Router::new()
        .route(
            "/protected",
            get(
                |Authenticated(claims): Authenticated<JwtCustomClaims>,
                 Extension(ctx): Extension<RequestContext>| async move {
                    format!("{}:{}", claims.sub, ctx.tenant_id)
                },
            ),
        )
        .layer(middleware::from_fn_with_state(cfg, typed_auth_middleware));

    let ok_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/protected")
                .header("authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ok_resp.status(), StatusCode::OK);
    assert_eq!(
        to_bytes(ok_resp.into_body(), 4096).await.unwrap(),
        &b"u-9:t-ed"[..]
    );

    let revoked_tok = issuer
        .issue_claims(&JwtCustomClaims {
            jti: "jti-revoked".into(),
            ..now_claims
        })
        .unwrap();
    let rev_resp = app
        .oneshot(
            Request::builder()
                .uri("/protected")
                .header("authorization", format!("Bearer {revoked_tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(rev_resp.status(), StatusCode::UNAUTHORIZED);
    let rev_body: Value =
        serde_json::from_slice(&to_bytes(rev_resp.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(rev_body["error_code"], "TOKEN_REVOKED");
}

#[tokio::test]
async fn verified_session_requires_validator_and_cookies_no_store_work() {
    use clrinf_adapters::{
        SameSite, SessionCookieBuilder, TypedAuthConfig, VerifiedSession, no_store_middleware,
        typed_auth_middleware,
    };
    use clrinf_core::auth::{
        AuthError, AuthResult, ClaimsContext, SessionValidator, TypedTokenService,
    };

    #[derive(Clone)]
    struct SessClaims {
        sub: String,
        trusted: bool,
    }
    impl ClaimsContext for SessClaims {}

    struct SessParser;
    impl TypedTokenService<SessClaims> for SessParser {
        fn verify_claims(
            &self,
            token: &str,
        ) -> Pin<Box<dyn Future<Output = AuthResult<SessClaims>> + Send + '_>> {
            let trusted = token == "trusted";
            let sub = token.to_owned();
            Box::pin(async move { Ok(SessClaims { sub, trusted }) })
        }
    }

    struct TrustValidator;
    impl SessionValidator<SessClaims> for TrustValidator {
        fn validate_session(
            &self,
            claims: &SessClaims,
        ) -> Pin<Box<dyn Future<Output = AuthResult<()>> + Send + '_>> {
            let trusted = claims.trusted;
            Box::pin(async move {
                if trusted {
                    Ok(())
                } else {
                    Err(AuthError::SessionRevoked)
                }
            })
        }
    }

    // Without any SessionValidator or RevocationChecker -> VerifiedSession fails closed with 500
    let unguarded = Router::new()
        .route(
            "/sess",
            get(|VerifiedSession(c): VerifiedSession<SessClaims>| async move { c.sub }),
        )
        .layer(middleware::from_fn_with_state(
            TypedAuthConfig::new(Arc::new(SessParser)),
            typed_auth_middleware,
        ));
    let unguarded_resp = unguarded
        .oneshot(
            Request::builder()
                .uri("/sess")
                .header("authorization", "Bearer trusted")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(unguarded_resp.status(), StatusCode::INTERNAL_SERVER_ERROR);

    // With SessionValidator -> trusted passes, untrusted returns 401 TOKEN_REVOKED
    let guarded = Router::new()
        .route(
            "/sess",
            get(|VerifiedSession(c): VerifiedSession<SessClaims>| async move { c.sub }),
        )
        .layer(middleware::from_fn_with_state(
            TypedAuthConfig::new(Arc::new(SessParser))
                .with_session_validator(Arc::new(TrustValidator)),
            typed_auth_middleware,
        ))
        .layer(middleware::from_fn(no_store_middleware));

    let ok = guarded
        .clone()
        .oneshot(
            Request::builder()
                .uri("/sess")
                .header("authorization", "Bearer trusted")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ok.status(), StatusCode::OK);
    assert_eq!(ok.headers()["cache-control"], "no-store");
    assert_eq!(ok.headers()["pragma"], "no-cache");
    assert_eq!(ok.headers()["vary"], "Cookie, Authorization");

    let blocked = guarded
        .oneshot(
            Request::builder()
                .uri("/sess")
                .header("authorization", "Bearer untrusted")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(blocked.status(), StatusCode::UNAUTHORIZED);

    // SessionCookieBuilder defaults to HttpOnly; Secure; SameSite=Strict
    let hdr = SessionCookieBuilder::new("sid", "tok123")
        .with_max_age_secs(3600)
        .build_header_value()
        .unwrap();
    let s = hdr.to_str().unwrap();
    assert!(s.contains("sid=tok123"));
    assert!(s.contains("HttpOnly"));
    assert!(s.contains("Secure"));
    assert!(s.contains("SameSite=Strict"));
    assert!(s.contains("Max-Age=3600"));

    let clear = SessionCookieBuilder::new("sid", "tok123")
        .with_same_site(SameSite::Lax)
        .insecure_for_local_dev()
        .build_clear_header_value()
        .unwrap();
    let cs = clear.to_str().unwrap();
    assert!(cs.contains("sid=;"));
    assert!(cs.contains("Max-Age=0"));
    assert!(!cs.contains("Secure"));
    assert!(cs.contains("SameSite=Lax"));
}

#[cfg(feature = "jwt-ed25519-rust-crypto")]
#[tokio::test]
async fn pure_ed25519_token_service_works_with_manual_clock_without_ring() {
    use clrinf_adapters::{
        Authenticated, PureEd25519TokenService, TypedAuthConfig, typed_auth_middleware,
    };
    use clrinf_core::{
        auth::{AuthError, ClaimsContext},
        clock::ManualClock,
    };
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, Serialize, Deserialize)]
    struct PureClaims {
        sub: String,
        tenant_id: String,
        jti: String,
        iss: String,
        aud: String,
        exp: i64,
        iat: i64,
    }
    impl ClaimsContext for PureClaims {
        fn tenant_id(&self) -> Option<&str> {
            Some(&self.tenant_id)
        }
        fn token_id(&self) -> Option<&str> {
            Some(&self.jti)
        }
    }

    let clock = Arc::new(ManualClock::from_secs(1_000));
    let issuer = PureEd25519TokenService::<PureClaims>::from_seed(&[11u8; 32])
        .unwrap()
        .with_kid("pure-k1");
    let pub_key = *issuer.public_key_der();

    let verifier = Arc::new(
        PureEd25519TokenService::<PureClaims>::from_public_der(&pub_key)
            .unwrap()
            .with_issuer("auth-svc")
            .with_audience("api")
            .with_leeway(5)
            .with_clock(Arc::clone(&clock) as Arc<dyn clrinf_core::Clock>),
    );

    let token = issuer
        .issue_claims(&PureClaims {
            sub: "u-pure".into(),
            tenant_id: "t-pure".into(),
            jti: "jti-p1".into(),
            iss: "auth-svc".into(),
            aud: "api".into(),
            exp: 1_060,
            iat: 1_000,
        })
        .unwrap();

    // Valid at t=1000 and within 5s leeway at t=1065
    assert_eq!(verifier.verify_claims_sync(&token).unwrap().sub, "u-pure");
    clock.set_secs(1_065);
    assert_eq!(verifier.verify_claims_sync(&token).unwrap().sub, "u-pure");

    // Expired at t=1066 -> AuthError::TokenExpired
    clock.set_secs(1_066);
    assert!(matches!(
        verifier.verify_claims_sync(&token),
        Err(AuthError::TokenExpired)
    ));

    // Reset clock and test with middleware + Authenticated extractor
    clock.set_secs(1_010);
    let app = Router::new()
        .route(
            "/pure",
            get(|Authenticated(c): Authenticated<PureClaims>| async move { c.tenant_id }),
        )
        .layer(middleware::from_fn_with_state(
            TypedAuthConfig::new(verifier),
            typed_auth_middleware,
        ));
    let res = app
        .oneshot(
            Request::builder()
                .uri("/pure")
                .header("authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(
        to_bytes(res.into_body(), 4096).await.unwrap(),
        &b"t-pure"[..]
    );
}

#[cfg(feature = "jwt-hs256-rust-crypto")]
#[tokio::test]
async fn pure_hs256_token_service_and_optional_extractors_work() {
    use clrinf_adapters::{
        OptionalAuthenticated, OptionalVerifiedSession, PureHs256TokenService, TypedAuthConfig,
        optional_typed_auth_middleware,
    };
    use clrinf_core::ManualClock;
    use clrinf_core::auth::{AuthError, ClaimsContext, RevocationChecker};
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, Serialize, Deserialize)]
    struct HsClaims {
        sub: String,
        tenant_id: String,
        jti: String,
        iss: String,
        aud: String,
        nbf: i64,
        exp: i64,
        iat: i64,
    }
    impl ClaimsContext for HsClaims {
        fn tenant_id(&self) -> Option<&str> {
            Some(&self.tenant_id)
        }
        fn token_id(&self) -> Option<&str> {
            Some(&self.jti)
        }
    }

    let clock = Arc::new(ManualClock::from_secs(2_000));
    let svc = Arc::new(
        PureHs256TokenService::<HsClaims>::from_secret(b"super-secret-hs256-key-at-least-32-bytes")
            .unwrap()
            .with_issuer("korteks")
            .with_audience("korteks-api")
            .with_leeway(30)
            .with_clock(Arc::clone(&clock) as Arc<dyn clrinf_core::Clock>),
    );
    let wrong_svc =
        PureHs256TokenService::<HsClaims>::from_secret(b"different-secret-key-at-least-32-bytes")
            .unwrap()
            .with_issuer("korteks")
            .with_audience("korteks-api")
            .with_clock(Arc::clone(&clock) as Arc<dyn clrinf_core::Clock>);

    let tok = svc
        .issue_claims(&HsClaims {
            sub: "u1".into(),
            tenant_id: "t1".into(),
            jti: "j1".into(),
            iss: "korteks".into(),
            aud: "korteks-api".into(),
            nbf: 1_990,
            exp: 2_060,
            iat: 2_000,
        })
        .unwrap();

    assert_eq!(svc.verify_claims_sync(&tok).unwrap().sub, "u1");
    assert!(matches!(
        wrong_svc.verify_claims_sync(&tok),
        Err(AuthError::InvalidToken(_))
    ));

    clock.set_secs(2_090);
    assert_eq!(svc.verify_claims_sync(&tok).unwrap().sub, "u1");
    clock.set_secs(2_091);
    assert!(matches!(
        svc.verify_claims_sync(&tok),
        Err(AuthError::TokenExpired)
    ));
    clock.set_secs(2_000);

    struct DenyJ2;
    impl RevocationChecker for DenyJ2 {
        fn is_revoked(
            &self,
            token_id: &str,
        ) -> Pin<Box<dyn Future<Output = AuthResult<bool>> + Send + '_>> {
            let rev = token_id == "j2";
            Box::pin(async move { Ok(rev) })
        }
    }

    let rev_tok = svc
        .issue_claims(&HsClaims {
            sub: "u2".into(),
            tenant_id: "t1".into(),
            jti: "j2".into(),
            iss: "korteks".into(),
            aud: "korteks-api".into(),
            nbf: 1_990,
            exp: 2_060,
            iat: 2_000,
        })
        .unwrap();

    let app = Router::new()
        .route(
            "/pub",
            get(
                |OptionalAuthenticated(opt): OptionalAuthenticated<HsClaims>,
                 OptionalVerifiedSession(ver): OptionalVerifiedSession<HsClaims>| async move {
                    format!(
                        "{}:{}",
                        opt.map(|c| c.sub).unwrap_or_else(|| "anon".into()),
                        ver.map(|c| c.jti).unwrap_or_else(|| "none".into())
                    )
                },
            ),
        )
        .layer(middleware::from_fn_with_state(
            TypedAuthConfig::new(svc).with_revocation_checker(Arc::new(DenyJ2)),
            optional_typed_auth_middleware,
        ));

    let anon = app
        .clone()
        .oneshot(Request::builder().uri("/pub").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(anon.status(), StatusCode::OK);
    assert_eq!(
        to_bytes(anon.into_body(), 4096).await.unwrap(),
        &b"anon:none"[..]
    );

    let revoked = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/pub")
                .header("authorization", format!("Bearer {rev_tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(revoked.status(), StatusCode::OK);
    assert_eq!(
        to_bytes(revoked.into_body(), 4096).await.unwrap(),
        &b"anon:none"[..]
    );

    let authed = app
        .oneshot(
            Request::builder()
                .uri("/pub")
                .header("authorization", format!("Bearer {tok}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(authed.status(), StatusCode::OK);
    assert_eq!(
        to_bytes(authed.into_body(), 4096).await.unwrap(),
        &b"u1:j1"[..]
    );
}

#[test]
fn cidr_allowlist_ip_normalization_and_constant_time_primitives_work() {
    use clrinf_adapters::security::{
        CidrAllowlist, EMPTY_SHA256_HEX, constant_time_eq, is_valid_sha256_hex, normalize_ip,
        normalize_ip_str,
    };
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

    // IPv4-mapped IPv6 canonicalization
    let mapped: IpAddr = "::ffff:10.10.0.2".parse().unwrap();
    assert_eq!(
        normalize_ip(mapped),
        IpAddr::V4(Ipv4Addr::new(10, 10, 0, 2))
    );
    assert_eq!(normalize_ip_str(mapped), "10.10.0.2");
    let pure_v6: IpAddr = "2001:db8::1".parse().unwrap();
    assert_eq!(normalize_ip(pure_v6), pure_v6);
    assert_eq!(normalize_ip_str(pure_v6), "2001:db8::1");

    // Empty & invalid-only allowlists fail closed
    let empty = CidrAllowlist::from_patterns(&[
        "",
        "   ",
        "not-an-ip",
        "10.0.0.1/33",
        "10.0.0.1/abc",
        "10.0.0.1/",
        "/24",
        "10.0.0.1/+24",
        "10.0.0.1/-1",
        "10.0.0.1/24/8",
        "2001:db8::/129",
    ]);
    assert!(empty.is_empty());
    assert!(!empty.is_allowed_str("10.0.0.1"));
    assert!(!empty.is_allowed_ip(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1))));

    // Mixed valid + invalid patterns covering exact IPs, mapped IPs, /24, /32, /64, /128
    let allowlist = CidrAllowlist::from_patterns(&[
        " 10.20.0.0/24 ",
        "192.168.1.50/32",
        "::ffff:10.10.0.2",
        "::ffff:172.16.4.0/120",
        "2001:db8:abcd::/64",
        "2001:db8:9999::1/128",
        "invalid/999",
    ]);
    assert!(!allowlist.is_empty());

    assert!(allowlist.is_allowed_str("10.20.0.42"));
    assert!(allowlist.is_allowed_str("::ffff:10.20.0.42"));
    assert!(!allowlist.is_allowed_str("10.20.1.42"));

    assert!(allowlist.is_allowed_str("192.168.1.50"));
    assert!(!allowlist.is_allowed_str("192.168.1.51"));

    assert!(allowlist.is_allowed_str("10.10.0.2"));
    assert!(allowlist.is_allowed_str("::ffff:10.10.0.2"));
    assert!(!allowlist.is_allowed_str("10.10.0.3"));

    assert!(allowlist.is_allowed_str("172.16.4.99"));
    assert!(allowlist.is_allowed_str("::ffff:172.16.4.99"));
    assert!(!allowlist.is_allowed_str("172.16.5.99"));

    assert!(allowlist.is_allowed_str("2001:db8:abcd::dead:beef"));
    assert!(!allowlist.is_allowed_str("2001:db8:abce::1"));

    assert!(allowlist.is_allowed_str("2001:db8:9999::1"));
    assert!(!allowlist.is_allowed_str("2001:db8:9999::2"));
    assert!(!allowlist.is_allowed_str("10.20.0.1:8080"));
    assert!(!allowlist.is_allowed_str("not-an-ip"));

    // /0 edge cases (must not panic on bit shift)
    let all_v4 = CidrAllowlist::from_patterns(&["0.0.0.0/0"]);
    assert!(all_v4.is_allowed_ip(IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8))));
    assert!(all_v4.is_allowed_str("::ffff:1.2.3.4"));
    assert!(!all_v4.is_allowed_ip(IpAddr::V6(Ipv6Addr::LOCALHOST)));

    let all_v6 = CidrAllowlist::from_patterns(&["::/0"]);
    assert!(all_v6.is_allowed_ip(IpAddr::V6(Ipv6Addr::LOCALHOST)));
    assert!(!all_v6.is_allowed_ip(IpAddr::V4(Ipv4Addr::LOCALHOST)));

    // SHA-256 hex validation & constant-time comparison
    assert_eq!(EMPTY_SHA256_HEX.len(), 64);
    assert!(is_valid_sha256_hex(EMPTY_SHA256_HEX));
    assert!(is_valid_sha256_hex(&EMPTY_SHA256_HEX.to_ascii_uppercase()));
    assert!(!is_valid_sha256_hex("short"));
    assert!(!is_valid_sha256_hex(&format!(
        "{}z",
        &EMPTY_SHA256_HEX[..63]
    )));

    assert!(constant_time_eq(b"secret-mac", b"secret-mac"));
    assert!(!constant_time_eq(b"secret-mac", b"secret-mad"));
    assert!(!constant_time_eq(b"secret-mac", b"secret"));
}

#[cfg(feature = "hmac-auth")]
#[test]
fn hmac_request_auth_canonical_signing_verification_and_edge_cases() {
    use clrinf_adapters::security::{EMPTY_SHA256_HEX, HmacRequestAuth, canonical_signing_string};
    use clrinf_core::{auth::AuthError, clock::ManualClock};

    assert!(HmacRequestAuth::new(b"").is_err());
    assert!(HmacRequestAuth::new(b"   \t\n").is_err());

    let canonical = canonical_signing_string(
        "post",
        "/internal/v1/transfers?dry_run=true",
        1_700_000_100,
        "  nonce-abc  ",
        &format!("  {}  ", EMPTY_SHA256_HEX.to_ascii_uppercase()),
        "  svc-payments  ",
    );
    assert_eq!(
        canonical,
        format!(
            "POST\n/internal/v1/transfers?dry_run=true\n1700000100\nnonce-abc\n{EMPTY_SHA256_HEX}\nsvc-payments"
        )
    );

    let clock = Arc::new(ManualClock::from_secs(1_700_000_100));
    let auth = HmacRequestAuth::new(b"internal-service-shared-secret-key")
        .unwrap()
        .with_max_clock_skew_secs(60)
        .with_max_nonce_len(32)
        .with_clock(Arc::clone(&clock) as Arc<dyn clrinf_core::Clock>);

    let sig = auth
        .sign_hex(
            "post",
            "/internal/v1/orders?limit=10",
            1_700_000_100,
            "n-1001",
            &EMPTY_SHA256_HEX.to_ascii_uppercase(),
            "svc-billing",
        )
        .unwrap();
    assert_eq!(sig.len(), 64);

    // Valid at +0 and +59, valid at +60, expired at +61 and -61
    let verified_sha = auth
        .verify_hex(
            "POST",
            "/internal/v1/orders?limit=10",
            "svc-billing",
            "1700000100",
            "n-1001",
            &EMPTY_SHA256_HEX.to_ascii_uppercase(),
            &sig,
        )
        .unwrap();
    assert_eq!(verified_sha, EMPTY_SHA256_HEX);

    assert!(
        auth.verify_hex_at(
            "POST",
            "/internal/v1/orders?limit=10",
            "svc-billing",
            "1700000100",
            "n-1001",
            EMPTY_SHA256_HEX,
            &sig,
            1_700_000_159,
        )
        .is_ok()
    );
    assert!(
        auth.verify_hex_at(
            "POST",
            "/internal/v1/orders?limit=10",
            "svc-billing",
            "1700000100",
            "n-1001",
            EMPTY_SHA256_HEX,
            &sig,
            1_700_000_160,
        )
        .is_ok()
    );
    assert!(matches!(
        auth.verify_hex_at(
            "POST",
            "/internal/v1/orders?limit=10",
            "svc-billing",
            "1700000100",
            "n-1001",
            EMPTY_SHA256_HEX,
            &sig,
            1_700_000_161,
        ),
        Err(AuthError::TokenExpired)
    ));
    assert!(matches!(
        auth.verify_hex_at(
            "POST",
            "/internal/v1/orders?limit=10",
            "svc-billing",
            "1700000100",
            "n-1001",
            EMPTY_SHA256_HEX,
            &sig,
            1_700_000_039,
        ),
        Err(AuthError::TokenExpired)
    ));

    // Tampered path -> InvalidToken
    assert!(matches!(
        auth.verify_hex_at(
            "POST",
            "/internal/v1/orders?limit=99",
            "svc-billing",
            "1700000100",
            "n-1001",
            EMPTY_SHA256_HEX,
            &sig,
            1_700_000_100,
        ),
        Err(AuthError::InvalidToken(_))
    ));

    // Wrong secret -> InvalidToken
    let wrong = HmacRequestAuth::new(b"other-shared-secret").unwrap();
    assert!(matches!(
        wrong.verify_hex_at(
            "POST",
            "/internal/v1/orders?limit=10",
            "svc-billing",
            "1700000100",
            "n-1001",
            EMPTY_SHA256_HEX,
            &sig,
            1_700_000_100,
        ),
        Err(AuthError::InvalidToken(_))
    ));

    // Invalid timestamp, nonce, sha256, signature hex
    assert!(matches!(
        auth.verify_hex_at(
            "POST",
            "/internal/v1/orders?limit=10",
            "svc-billing",
            "not-a-ts",
            "n-1001",
            EMPTY_SHA256_HEX,
            &sig,
            1_700_000_100,
        ),
        Err(AuthError::InvalidToken(_))
    ));
    for bad_nonce in [
        "",
        "   ",
        "bad nonce",
        "bad\nnonce",
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", // 33 > max_nonce_len(32)
    ] {
        let bad_sig = auth
            .sign_hex(
                "POST",
                "/internal/v1/orders?limit=10",
                1_700_000_100,
                bad_nonce,
                EMPTY_SHA256_HEX,
                "svc-billing",
            )
            .unwrap();
        assert!(matches!(
            auth.verify_hex_at(
                "POST",
                "/internal/v1/orders?limit=10",
                "svc-billing",
                "1700000100",
                bad_nonce,
                EMPTY_SHA256_HEX,
                &bad_sig,
                1_700_000_100,
            ),
            Err(AuthError::InvalidToken(_))
        ));
    }
    assert!(matches!(
        auth.verify_hex_at(
            "POST",
            "/internal/v1/orders?limit=10",
            "svc-billing",
            "1700000100",
            "n-1001",
            "deadbeef",
            &sig,
            1_700_000_100,
        ),
        Err(AuthError::InvalidToken(_))
    ));
    assert!(matches!(
        auth.verify_hex_at(
            "POST",
            "/internal/v1/orders?limit=10",
            "svc-billing",
            "1700000100",
            "n-1001",
            EMPTY_SHA256_HEX,
            "not-hex",
            1_700_000_100,
        ),
        Err(AuthError::InvalidToken(_))
    ));
    assert!(matches!(
        auth.verify_hex_at(
            "POST",
            "/internal/v1/orders?limit=10",
            "svc-billing",
            "1700000100",
            "n-1001",
            EMPTY_SHA256_HEX,
            &format!("{}g", &sig[..63]),
            1_700_000_100,
        ),
        Err(AuthError::InvalidToken(_))
    ));
}

#[test]
fn origin_allowlist_subdomains_and_is_empty_work() {
    use axum::http::HeaderMap;

    let empty = OriginAllowlist::from_csv(" ,  ");
    assert!(empty.is_empty());
    assert!(
        !empty
            .allow_subdomains(true)
            .is_allowed("https://korteks.space")
    );

    // Default allow_subdomains == false preserves exact matching
    let exact_only = OriginAllowlist::from_csv("https://korteks.space");
    assert!(!exact_only.is_empty());
    assert!(exact_only.is_allowed("https://korteks.space"));
    assert!(!exact_only.is_allowed("https://alice.korteks.space"));

    // Multi-tenant subdomain matching
    let multi = OriginAllowlist::from_csv("https://korteks.space, https://www.other.example")
        .allow_subdomains(true);
    assert!(multi.is_allowed("https://korteks.space"));
    assert!(multi.is_allowed("https://alice.korteks.space"));
    assert!(multi.is_allowed("HTTPS://ALICE.KORTEKS.SPACE/"));
    assert!(multi.is_allowed("https://a.b.korteks.space"));

    // www. configured root allows exact match only, never subdomain fallback
    assert!(multi.is_allowed("https://www.other.example"));
    assert!(!multi.is_allowed("https://sub.www.other.example"));
    assert!(!multi.is_allowed("https://sub.other.example"));

    // Scheme mismatch, suffix trap, path/userinfo/query/fragment/whitespace/empty subdomain rejections
    assert!(!multi.is_allowed("http://alice.korteks.space"));
    assert!(!multi.is_allowed("https://notkorteks.space"));
    assert!(!multi.is_allowed("https://.korteks.space"));
    assert!(!multi.is_allowed("https://alice.korteks.space/evil"));
    assert!(!multi.is_allowed("https://evil.com/alice.korteks.space"));
    assert!(!multi.is_allowed("https://evil.com@alice.korteks.space"));
    assert!(!multi.is_allowed("https://evil.com?alice.korteks.space"));
    assert!(!multi.is_allowed("https://evil.com#alice.korteks.space"));
    assert!(!multi.is_allowed("https://alice .korteks.space"));

    // Empty host in allowlist never matches
    let malformed = OriginAllowlist::new(["https://"]).allow_subdomains(true);
    assert!(!malformed.is_allowed("https://foo."));

    // Works through validate_headers as well
    let mut hdrs = HeaderMap::new();
    hdrs.insert("origin", "https://tenant1.korteks.space".parse().unwrap());
    assert!(multi.validate_headers(&hdrs).is_ok());
}

#[test]
fn multi_source_token_extraction_helpers_work() {
    use axum::http::{HeaderMap, HeaderValue};
    use clrinf_adapters::security::{
        extract_header_token, extract_query_param, extract_strict_bearer_token,
    };
    use clrinf_core::auth::AuthError;

    // extract_header_token
    let mut headers = HeaderMap::new();
    assert_eq!(extract_header_token(&headers, "x-api-key"), None);

    headers.insert("x-api-key", HeaderValue::from_static("   "));
    assert_eq!(extract_header_token(&headers, "x-api-key"), None);

    headers.insert("x-bad-utf8", HeaderValue::from_bytes(b"tok\xff").unwrap());
    assert_eq!(extract_header_token(&headers, "x-bad-utf8"), None);

    headers.insert("x-api-key", HeaderValue::from_static("  secret-123  "));
    assert_eq!(
        extract_header_token(&headers, "X-Api-Key"),
        Some("secret-123")
    );

    // extract_strict_bearer_token
    let empty_headers = HeaderMap::new();
    assert!(matches!(
        extract_strict_bearer_token(&empty_headers),
        Ok(None)
    ));

    let mut non_utf8 = HeaderMap::new();
    non_utf8.insert(
        "authorization",
        HeaderValue::from_bytes(b"Bearer \xff").unwrap(),
    );
    assert!(matches!(
        extract_strict_bearer_token(&non_utf8),
        Err(AuthError::InvalidToken(_))
    ));

    for bad_header in ["Basic dXNlcjpwYXNz", "bearer abc", "Bearer", "Bearer   "] {
        let mut h = HeaderMap::new();
        h.insert("authorization", bad_header.parse().unwrap());
        assert!(
            matches!(
                extract_strict_bearer_token(&h),
                Err(AuthError::InvalidToken(_))
            ),
            "expected InvalidToken for {bad_header:?}"
        );
    }

    let mut valid_bearer = HeaderMap::new();
    valid_bearer.insert("authorization", "Bearer  tok.123  ".parse().unwrap());
    assert_eq!(
        extract_strict_bearer_token(&valid_bearer).unwrap(),
        Some("tok.123")
    );

    // extract_query_param
    assert_eq!(extract_query_param("", &["token"]), None);
    assert_eq!(extract_query_param("a=1&b=2", &["token"]), None);
    assert_eq!(
        extract_query_param("other_token=x&token_id=y&token=real-tok", &["token"]),
        Some("real-tok")
    );
    assert_eq!(
        extract_query_param("foo=1&access_token=abc==&bar=2", &["token", "access_token"]),
        Some("abc==")
    );
    assert_eq!(
        extract_query_param(
            "token=first&access_token=second",
            &["access_token", "token"]
        ),
        Some("first")
    );
}

#[cfg(feature = "signed-token")]
#[test]
fn signed_payload_token_roundtrip_domain_separation_and_tampering() {
    use clrinf_adapters::SignedPayloadToken;
    use clrinf_core::auth::AuthError;

    assert!(SignedPayloadToken::from_secret(b"").is_err());
    assert!(SignedPayloadToken::from_derived_key(b"", b"session-cookie").is_err());
    assert!(SignedPayloadToken::from_derived_key(b"master-secret", b"").is_err());

    // Short, 32-byte, and >64-byte secrets all sign & verify cleanly without panicking
    for secret in [
        b"short-key".as_slice(),
        b"exact-32-byte-secret-key-0123456".as_slice(),
        b"very-long-secret-exceeding-sha256-64-byte-block-size-0123456789abcdef0123456789abcdef"
            .as_slice(),
    ] {
        let signer = SignedPayloadToken::from_secret(secret).unwrap();
        let debug_str = format!("{signer:?}");
        assert!(!debug_str.contains("short-key"));
        assert!(!debug_str.contains("exact-32-byte"));

        for payload in [
            b"".as_slice(),
            b"{\"uid\":42,\"role\":\"admin\"}".as_slice(),
        ] {
            let tok = signer.sign_bytes(payload);
            let decoded = signer.verify_bytes(&tok).unwrap();
            assert_eq!(decoded, payload);

            let hex_sig = signer.sign_mac_hex(payload);
            assert_eq!(hex_sig.len(), 64);
            assert!(signer.verify_mac_hex(payload, &hex_sig).is_ok());
            assert!(
                signer
                    .verify_mac_hex(payload, &hex_sig.to_ascii_uppercase())
                    .is_ok()
            );
        }
    }

    // Domain separation between derived keys and raw secret
    let master = b"shared-master-secret-for-key-derivation";
    let raw = SignedPayloadToken::from_secret(master).unwrap();
    let domain_a = SignedPayloadToken::from_derived_key(master, b"ws-ticket").unwrap();
    let domain_a_same = SignedPayloadToken::from_derived_key(master, b"ws-ticket").unwrap();
    let domain_b = SignedPayloadToken::from_derived_key(master, b"csrf-token").unwrap();

    let ticket = domain_a.sign_bytes(b"user:99");
    assert_eq!(domain_a_same.verify_bytes(&ticket).unwrap(), b"user:99");
    assert!(matches!(
        domain_b.verify_bytes(&ticket),
        Err(AuthError::InvalidToken(_))
    ));
    assert!(matches!(
        raw.verify_bytes(&ticket),
        Err(AuthError::InvalidToken(_))
    ));

    let mac_a = domain_a.sign_mac_hex(b"user:99");
    assert!(domain_a_same.verify_mac_hex(b"user:99", &mac_a).is_ok());
    assert!(matches!(
        domain_b.verify_mac_hex(b"user:99", &mac_a),
        Err(AuthError::InvalidToken(_))
    ));

    // Malformed & tampered tokens fail closed
    for bad_tok in ["nodot", "a.b.c", "!!!.aaa", "YQ.!!!", "YQ.AAAA"] {
        assert!(matches!(
            domain_a.verify_bytes(bad_tok),
            Err(AuthError::InvalidToken(_))
        ));
    }
    let (p_b64, s_b64) = ticket.split_once('.').unwrap();
    let tampered_payload = format!("dXNlcjo5OA.{s_b64}"); // "user:98"
    assert!(matches!(
        domain_a.verify_bytes(&tampered_payload),
        Err(AuthError::InvalidToken(_))
    ));
    let mut sig_chars: Vec<char> = s_b64.chars().collect();
    sig_chars[0] = if sig_chars[0] == 'A' { 'B' } else { 'A' };
    let tampered_sig = format!("{p_b64}.{}", sig_chars.into_iter().collect::<String>());
    assert!(matches!(
        domain_a.verify_bytes(&tampered_sig),
        Err(AuthError::InvalidToken(_))
    ));

    // Tampered hex MACs
    assert!(matches!(
        domain_a.verify_mac_hex(b"user:98", &mac_a),
        Err(AuthError::InvalidToken(_))
    ));
    assert!(matches!(
        domain_a.verify_mac_hex(b"user:99", "deadbeef"),
        Err(AuthError::InvalidToken(_))
    ));
    assert!(matches!(
        domain_a.verify_mac_hex(b"user:99", &format!("{}g", &mac_a[..63])),
        Err(AuthError::InvalidToken(_))
    ));
}

#[test]
fn bounded_nonce_cache_replay_expiry_scope_clock_and_flood_eviction() {
    use clrinf_adapters::BoundedNonceCache;
    use clrinf_core::{Clock, ManualClock};

    // Capacity 0 clamps to >= 1
    let tiny = BoundedNonceCache::new(0);
    assert!(tiny.is_empty());
    assert_eq!(tiny.len(), 0);
    assert!(tiny.check_and_record_at("s", "n1", 100, 10));
    assert_eq!(tiny.len(), 1);
    assert!(tiny.check_and_record_at("s", "n2", 100, 10));
    assert_eq!(tiny.len(), 1);

    // Validation: empty/whitespace nonce & non-positive TTL rejected; empty scope allowed
    let cache = BoundedNonceCache::new(4);
    assert!(!cache.check_and_record_at("w1", "", 1_000, 30));
    assert!(!cache.check_and_record_at("w1", "   \t\n", 1_000, 30));
    assert!(!cache.check_and_record_at("w1", "valid-nonce", 1_000, 0));
    assert!(!cache.check_and_record_at("w1", "valid-nonce", 1_000, -5));
    assert!(cache.is_empty());
    assert!(cache.check_and_record_at("", "empty-scope-nonce", 1_000, 30));
    assert!(!cache.check_and_record_at("", "empty-scope-nonce", 1_029, 30));
    assert!(cache.check_and_record_at("", "empty-scope-nonce", 1_030, 30));

    // Fresh accepted, replay rejected within TTL, re-use accepted at/after expires_at
    let scoped = BoundedNonceCache::new(8);
    assert!(scoped.check_and_record_at("w1", "n1", 500, 60)); // expires at 560
    assert!(!scoped.check_and_record_at("w1", "n1", 500, 60));
    assert!(!scoped.check_and_record_at("w1", "n1", 559, 60));
    assert!(scoped.check_and_record_at("w1", "n1", 560, 60));

    // Scope isolation & delimiter-collision immunity
    assert!(scoped.check_and_record_at("w2", "n1", 561, 60));
    assert!(scoped.check_and_record_at("a:b", "c", 561, 60));
    assert!(scoped.check_and_record_at("a", "b:c", 561, 60));
    assert!(!scoped.check_and_record_at("a:b", "c", 562, 60));
    assert!(!scoped.check_and_record_at("a", "b:c", 562, 60));

    // Custom ManualClock via with_clock
    let clock = Arc::new(ManualClock::from_secs(2_000));
    let clocked = BoundedNonceCache::with_clock(4, Arc::clone(&clock) as Arc<dyn Clock>);
    assert!(clocked.check_and_record("worker-1", "nonce-clk", 30));
    assert!(!clocked.check_and_record("worker-1", "nonce-clk", 30));
    clock.advance_secs(29);
    assert!(!clocked.check_and_record("worker-1", "nonce-clk", 30));
    clock.advance_secs(1);
    assert!(clocked.check_and_record("worker-1", "nonce-clk", 30));
    assert!(format!("{clocked:?}").contains("BoundedNonceCache"));

    // Prunes expired entries before evicting active entries, and evicts earliest-expiring active
    let evict_cache = BoundedNonceCache::new(2);
    assert!(evict_cache.check_and_record_at("s", "short", 100, 10)); // exp 110
    assert!(evict_cache.check_and_record_at("s", "long", 100, 100)); // exp 200
    assert!(evict_cache.check_and_record_at("s", "new", 105, 50)); // exp 155; evicts "short" (exp 110)
    assert_eq!(evict_cache.len(), 2);
    assert!(!evict_cache.check_and_record_at("s", "long", 106, 50)); // "long" still protected
    assert!(!evict_cache.check_and_record_at("s", "new", 106, 50)); // "new" still protected
    assert!(evict_cache.check_and_record_at("s", "short", 106, 50)); // "short" was evicted

    // Flood eviction test: inserting 3 * max_entries distinct nonces within TTL keeps len <= max_entries
    let max_entries = 16;
    let flood = BoundedNonceCache::new(max_entries);
    for i in 0..(3 * max_entries) {
        assert!(flood.check_and_record_at("flood", &format!("nonce-{i}"), 10_000, 300));
        assert!(
            flood.len() <= max_entries,
            "cache length {} exceeded max_entries {} at step {i}",
            flood.len(),
            max_entries
        );
    }
    assert_eq!(flood.len(), max_entries);
}

#[tokio::test]
async fn typed_auth_config_with_session_check_gates_verified_session() {
    use clrinf_adapters::{TypedAuthConfig, VerifiedSession, typed_auth_middleware};
    use clrinf_core::auth::{AuthError, AuthResult, ClaimsContext, TypedTokenService};

    #[derive(Clone)]
    struct CheckClaims {
        sub: String,
        state: String,
    }
    impl ClaimsContext for CheckClaims {}

    struct CheckVerifier;
    impl TypedTokenService<CheckClaims> for CheckVerifier {
        fn verify_claims(
            &self,
            token: &str,
        ) -> Pin<Box<dyn Future<Output = AuthResult<CheckClaims>> + Send + '_>> {
            let state = token.to_owned();
            Box::pin(async move {
                Ok(CheckClaims {
                    sub: "user-1".into(),
                    state,
                })
            })
        }
    }

    let cfg = TypedAuthConfig::new(Arc::new(CheckVerifier)).with_session_check(
        |claims: CheckClaims| async move {
            match claims.state.as_str() {
                "active" => Ok(()),
                "revoked" => Err(AuthError::SessionRevoked),
                _ => Err(AuthError::Forbidden("Device trust required".into())),
            }
        },
    );

    let app = Router::new()
        .route(
            "/check",
            get(|VerifiedSession(c): VerifiedSession<CheckClaims>| async move { c.sub }),
        )
        .layer(middleware::from_fn_with_state(cfg, typed_auth_middleware));

    // Valid session -> 200 OK
    let ok = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/check")
                .header("authorization", "Bearer active")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(ok.status(), StatusCode::OK);
    assert_eq!(
        to_bytes(ok.into_body(), 4096).await.unwrap(),
        &b"user-1"[..]
    );

    // AuthError::SessionRevoked -> 401 TOKEN_REVOKED
    let revoked = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/check")
                .header("authorization", "Bearer revoked")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(revoked.status(), StatusCode::UNAUTHORIZED);
    let rev_body: Value =
        serde_json::from_slice(&to_bytes(revoked.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(rev_body["error_code"], "TOKEN_REVOKED");

    // AuthError::Forbidden("...") -> 403 FORBIDDEN
    let forbidden = app
        .oneshot(
            Request::builder()
                .uri("/check")
                .header("authorization", "Bearer untrusted-device")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(forbidden.status(), StatusCode::FORBIDDEN);
    let forb_body: Value =
        serde_json::from_slice(&to_bytes(forbidden.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(forb_body["error_code"], "FORBIDDEN");
    assert_eq!(forb_body["message"], "Device trust required");
}

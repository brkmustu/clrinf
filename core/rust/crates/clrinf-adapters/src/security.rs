use crate::AppError;
use axum::{
    extract::{Request, State},
    http::{header::ORIGIN, HeaderMap},
    middleware::Next,
    response::{IntoResponse, Response},
};
use clrinf_core::{
    auth::{AuthError, TokenService},
    RequestContext,
};
use std::collections::HashSet;
use std::sync::Arc;

/// Exact origin allowlist for browser and WebSocket (CSWSH) request validation.
#[derive(Clone, Debug, Default)]
pub struct OriginAllowlist {
    origins: HashSet<String>,
    allow_missing_origin: bool,
}

impl OriginAllowlist {
    pub fn new<I, S>(origins: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let normalized = origins
            .into_iter()
            .map(|o| o.as_ref().trim().to_ascii_lowercase())
            .filter(|o| !o.is_empty())
            .collect();
        Self {
            origins: normalized,
            allow_missing_origin: false,
        }
    }

    pub fn from_csv(raw: &str) -> Self {
        Self::new(raw.split(','))
    }

    /// Configures whether requests without an `Origin` header (for example, curl or
    /// service-to-service clients) are permitted. Defaults to `false`.
    pub fn allow_missing_origin(mut self, allow: bool) -> Self {
        self.allow_missing_origin = allow;
        self
    }

    pub fn is_allowed(&self, origin: &str) -> bool {
        let normalized = origin.trim().to_ascii_lowercase();
        !normalized.is_empty() && self.origins.contains(&normalized)
    }
}

/// Rejects requests whose `Origin` header is missing (unless `allow_missing_origin` is set)
/// or not present in [`OriginAllowlist`].
pub async fn origin_allowlist_middleware(
    State(allowlist): State<OriginAllowlist>,
    req: Request,
    next: Next,
) -> Response {
    let origin_header = match req.headers().get(ORIGIN) {
        Some(value) => match value.to_str() {
            Ok(s) => Some(s),
            Err(_) => return AppError::Forbidden("Invalid Origin header".into()).into_response(),
        },
        None => None,
    };

    match origin_header {
        None if allowlist.allow_missing_origin => next.run(req).await,
        None => AppError::Forbidden("Origin header is required".into()).into_response(),
        Some(origin) if allowlist.is_allowed(origin) => next.run(req).await,
        Some(origin) => {
            AppError::Forbidden(format!("Origin '{origin}' is not allowed")).into_response()
        }
    }
}

/// Extracts a bearer token from the `Authorization` header.
pub fn extract_bearer_token(headers: &HeaderMap) -> Option<&str> {
    let raw = headers
        .get(axum::http::header::AUTHORIZATION)?
        .to_str()
        .ok()?;
    let trimmed = raw.trim();
    if trimmed.len() >= 7 && trimmed[..7].eq_ignore_ascii_case("bearer ") {
        let token = trimmed[7..].trim();
        if !token.is_empty() {
            return Some(token);
        }
    }
    None
}

/// Extracts a named cookie value from request `Cookie` headers.
pub fn extract_cookie_token<'a>(headers: &'a HeaderMap, cookie_name: &str) -> Option<&'a str> {
    for value in headers.get_all(axum::http::header::COOKIE) {
        let Ok(raw) = value.to_str() else {
            continue;
        };
        for pair in raw.split(';') {
            let mut parts = pair.trim().splitn(2, '=');
            let name = parts.next()?.trim();
            let val = parts.next()?.trim();
            if name == cookie_name && !val.is_empty() {
                return Some(val);
            }
        }
    }
    None
}

/// Extracts a credential from `Authorization: Bearer <token>`, falling back to the
/// configured cookie name when provided.
pub fn extract_bearer_or_cookie(headers: &HeaderMap, cookie_name: Option<&str>) -> Option<String> {
    if let Some(bearer) = extract_bearer_token(headers) {
        return Some(bearer.to_owned());
    }
    cookie_name
        .and_then(|name| extract_cookie_token(headers, name))
        .map(str::to_owned)
}

/// Configuration for [`auth_middleware`].
pub struct AuthConfig<T: TokenService> {
    pub token_service: Arc<T>,
    pub cookie_name: Option<String>,
    pub enrich_context_tenant: bool,
}

impl<T: TokenService> Clone for AuthConfig<T> {
    fn clone(&self) -> Self {
        Self {
            token_service: Arc::clone(&self.token_service),
            cookie_name: self.cookie_name.clone(),
            enrich_context_tenant: self.enrich_context_tenant,
        }
    }
}

impl<T: TokenService> AuthConfig<T> {
    pub fn new(token_service: Arc<T>) -> Self {
        Self {
            token_service,
            cookie_name: None,
            enrich_context_tenant: true,
        }
    }

    pub fn with_cookie_name(mut self, name: impl Into<String>) -> Self {
        self.cookie_name = Some(name.into());
        self
    }

    /// When enabled (default), updates any [`RequestContext`] request extension using the
    /// verified token's `tenant_id` claim if non-empty.
    pub fn with_enrich_context_tenant(mut self, enabled: bool) -> Self {
        self.enrich_context_tenant = enabled;
        self
    }
}

/// Verifies Bearer or Cookie tokens with [`TokenService`], attaches [`clrinf_core::auth::Claims`]
/// as a request extension, and optionally enriches [`RequestContext`] with the claim's tenant ID.
pub async fn auth_middleware<T: TokenService + 'static>(
    State(cfg): State<AuthConfig<T>>,
    mut req: Request,
    next: Next,
) -> Response {
    let Some(token) = extract_bearer_or_cookie(req.headers(), cfg.cookie_name.as_deref()) else {
        return AppError::Unauthorized("Missing authentication credentials".into()).into_response();
    };

    let claims = match cfg.token_service.verify_token(&token).await {
        Ok(claims) => claims,
        Err(AuthError::TokenExpired) => {
            return AppError::Unauthorized("Authentication token expired".into()).into_response()
        }
        Err(AuthError::InvalidToken(_)) | Err(AuthError::MissingCredentials) => {
            return AppError::Unauthorized("Invalid authentication token".into()).into_response()
        }
        Err(AuthError::Other(msg)) => return AppError::Internal(msg).into_response(),
    };

    let mut enriched_ctx: Option<RequestContext> = None;
    if cfg.enrich_context_tenant && !claims.tenant_id.is_empty() {
        let updated_ctx = match req.extensions().get::<RequestContext>() {
            Some(existing) => existing.with_tenant(&claims.tenant_id),
            None => RequestContext::root(&claims.tenant_id),
        };
        match updated_ctx {
            Ok(ctx) => {
                enriched_ctx = Some(ctx.clone());
                req.extensions_mut().insert(ctx);
            }
            Err(err) => {
                return AppError::Unauthorized(format!("Invalid tenant claim: {err}"))
                    .into_response()
            }
        }
    }

    req.extensions_mut().insert(claims);
    let mut response = next.run(req).await;
    if let Some(ctx) = enriched_ctx {
        response.extensions_mut().insert(ctx);
    }
    response
}

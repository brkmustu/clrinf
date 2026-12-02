use crate::AppError;
use axum::{
    extract::{FromRequestParts, Request, State},
    http::{
        HeaderMap, HeaderValue,
        header::{CACHE_CONTROL, COOKIE, ORIGIN, PRAGMA, VARY},
        request::Parts,
    },
    middleware::Next,
    response::{IntoResponse, Response},
};
use clrinf_core::{
    RequestContext,
    auth::{
        AuthError, Claims, ClaimsContext, RevocationChecker, SessionValidator, TypedTokenService,
    },
};
use std::collections::{HashMap, HashSet};
use std::marker::PhantomData;
use std::sync::{Arc, Mutex};

/// Policy controlling requests that do not carry an `Origin` HTTP header.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MissingOriginPolicy {
    /// Reject any request missing the `Origin` header (strictest CSWSH protection).
    #[default]
    Deny,
    /// Permit all requests missing `Origin` (for internal or non-browser services).
    AllowAll,
    /// Permit missing `Origin` only when a `Bearer` token is present AND no `Cookie`
    /// header is sent (protects browser cookie sessions from CSWSH while allowing API/mobile Bearer clients).
    AllowOnlyWithBearerAndNoCookie,
}

/// Exact or subdomain-aware origin allowlist for browser and WebSocket (CSWSH) request validation.
#[derive(Clone, Debug, Default)]
pub struct OriginAllowlist {
    origins: HashSet<String>,
    missing_origin_policy: MissingOriginPolicy,
    allow_subdomains: bool,
}

fn normalize_origin(origin: &str) -> String {
    origin.trim().trim_end_matches('/').to_ascii_lowercase()
}

fn split_scheme_host(origin: &str) -> Option<(&'static str, &str)> {
    if let Some(host) = origin.strip_prefix("https://") {
        Some(("https://", host))
    } else if let Some(host) = origin.strip_prefix("http://") {
        Some(("http://", host))
    } else {
        None
    }
}

fn has_invalid_subdomain_chars(s: &str) -> bool {
    s.chars()
        .any(|c| matches!(c, '/' | '@' | '?' | '#') || c.is_whitespace())
}

impl OriginAllowlist {
    pub fn new<I, S>(origins: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let normalized = origins
            .into_iter()
            .map(|o| normalize_origin(o.as_ref()))
            .filter(|o| !o.is_empty())
            .collect();
        Self {
            origins: normalized,
            missing_origin_policy: MissingOriginPolicy::Deny,
            allow_subdomains: false,
        }
    }

    pub fn from_csv(raw: &str) -> Self {
        Self::new(raw.split(','))
    }

    /// Returns `true` when no origins are configured in the allowlist.
    pub fn is_empty(&self) -> bool {
        self.origins.is_empty()
    }

    /// Configures whether subdomains of non-`www.` configured origins are permitted when exact
    /// matching fails.
    pub fn allow_subdomains(mut self, allow: bool) -> Self {
        self.allow_subdomains = allow;
        self
    }

    /// Configures whether requests without an `Origin` header are permitted.
    pub fn allow_missing_origin(mut self, allow: bool) -> Self {
        self.missing_origin_policy = if allow {
            MissingOriginPolicy::AllowAll
        } else {
            MissingOriginPolicy::Deny
        };
        self
    }

    /// Sets an explicit [`MissingOriginPolicy`] for requests without an `Origin` header.
    pub fn with_missing_origin_policy(mut self, policy: MissingOriginPolicy) -> Self {
        self.missing_origin_policy = policy;
        self
    }

    pub fn is_allowed(&self, origin: &str) -> bool {
        let normalized = normalize_origin(origin);
        if normalized.is_empty() {
            return false;
        }
        if self.origins.contains(&normalized) {
            return true;
        }
        if !self.allow_subdomains {
            return false;
        }
        for allowed in &self.origins {
            let Some((scheme, root_host)) = split_scheme_host(allowed) else {
                continue;
            };
            if root_host.is_empty()
                || root_host.starts_with("www.")
                || has_invalid_subdomain_chars(root_host)
            {
                continue;
            }
            let Some(rest) = normalized.strip_prefix(scheme) else {
                continue;
            };
            let suffix = format!(".{root_host}");
            let Some(sub) = rest.strip_suffix(&suffix) else {
                continue;
            };
            if !sub.is_empty() && !has_invalid_subdomain_chars(sub) {
                return true;
            }
        }
        false
    }

    /// Validates `Origin` (and `Authorization` / `Cookie` under [`MissingOriginPolicy`])
    /// headers against the configured allowlist, failing closed when multiple `Origin` headers
    /// are supplied.
    pub fn validate_headers(&self, headers: &HeaderMap) -> Result<(), AppError> {
        let mut origins = headers.get_all(ORIGIN).iter();
        match (origins.next(), origins.next()) {
            (Some(_), Some(_)) => Err(AppError::forbidden_code(
                "MULTIPLE_ORIGINS",
                "Multiple Origin headers are not allowed",
            )),
            (Some(value), None) => {
                let origin = value.to_str().map_err(|_| {
                    AppError::forbidden_code("INVALID_ORIGIN", "Invalid Origin header")
                })?;
                if self.is_allowed(origin) {
                    Ok(())
                } else {
                    Err(AppError::forbidden_code(
                        "ORIGIN_NOT_ALLOWED",
                        format!("Origin '{origin}' is not allowed"),
                    ))
                }
            }
            (None, _) => match self.missing_origin_policy {
                MissingOriginPolicy::AllowAll => Ok(()),
                MissingOriginPolicy::AllowOnlyWithBearerAndNoCookie
                    if extract_bearer_token(headers).is_some() && headers.get(COOKIE).is_none() =>
                {
                    Ok(())
                }
                MissingOriginPolicy::AllowOnlyWithBearerAndNoCookie => {
                    Err(AppError::forbidden_code(
                        "ORIGIN_REQUIRED",
                        "Origin header is required unless using Bearer auth without cookies",
                    ))
                }
                MissingOriginPolicy::Deny => Err(AppError::forbidden_code(
                    "ORIGIN_REQUIRED",
                    "Origin header is required",
                )),
            },
        }
    }
}

/// Rejects requests whose `Origin` violates [`OriginAllowlist`] and [`MissingOriginPolicy`].
pub async fn origin_allowlist_middleware(
    State(allowlist): State<OriginAllowlist>,
    req: Request,
    next: Next,
) -> Response {
    match allowlist.validate_headers(req.headers()) {
        Ok(()) => next.run(req).await,
        Err(err) => err.into_response(),
    }
}

/// Extracts a bearer token from the `Authorization` header without panicking on UTF-8 boundaries.
pub fn extract_bearer_token(headers: &HeaderMap) -> Option<&str> {
    let raw = headers
        .get(axum::http::header::AUTHORIZATION)?
        .to_str()
        .ok()?;
    let trimmed = raw.trim();
    let prefix = trimmed.get(..7)?;
    if prefix.eq_ignore_ascii_case("bearer ") {
        let token = trimmed.get(7..)?.trim();
        if !token.is_empty() {
            return Some(token);
        }
    }
    None
}

/// Extracts a named cookie value from request `Cookie` headers.
pub fn extract_cookie_token<'a>(headers: &'a HeaderMap, cookie_name: &str) -> Option<&'a str> {
    for value in headers.get_all(COOKIE) {
        let Ok(raw) = value.to_str() else {
            continue;
        };
        for pair in raw.split(';') {
            let Some((name, val)) = pair.split_once('=') else {
                continue;
            };
            let name = name.trim();
            let val = val.trim();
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

/// Extracts a non-empty trimmed token from the named HTTP header without panicking.
pub fn extract_header_token<'a>(headers: &'a HeaderMap, header_name: &str) -> Option<&'a str> {
    let raw = headers.get(header_name)?.to_str().ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

/// Strictly extracts a Bearer token from the `Authorization` header.
///
/// Returns `Ok(None)` when `Authorization` is absent, `Ok(Some(token))` when the exact
/// `"Bearer "` prefix is present with a non-empty token, and `Err(AuthError::InvalidToken(_))`
/// when the header is non-UTF-8, malformed, or empty.
pub fn extract_strict_bearer_token(headers: &HeaderMap) -> Result<Option<&str>, AuthError> {
    let Some(value) = headers.get(axum::http::header::AUTHORIZATION) else {
        return Ok(None);
    };
    let raw = value
        .to_str()
        .map_err(|_| AuthError::InvalidToken("Invalid Authorization header".into()))?;
    let Some(token) = raw.strip_prefix("Bearer ") else {
        return Err(AuthError::InvalidToken(
            "Invalid Bearer header format".into(),
        ));
    };
    let trimmed = token.trim();
    if trimmed.is_empty() {
        return Err(AuthError::InvalidToken(
            "Invalid Bearer header format".into(),
        ));
    }
    Ok(Some(trimmed))
}

/// Extracts the value of the first matching key from a URL query string without percent-decoding.
pub fn extract_query_param<'a>(query: &'a str, keys: &[&str]) -> Option<&'a str> {
    for pair in query.split('&') {
        for &key in keys {
            if key.is_empty() {
                continue;
            }
            if let Some(val) = pair
                .strip_prefix(key)
                .and_then(|rest| rest.strip_prefix('='))
            {
                return Some(val);
            }
        }
    }
    None
}

/// Generic configuration for [`typed_auth_middleware`] supporting custom claim types,
/// optional token revocation checks, and active-session validation.
pub struct TypedAuthConfig<T, C = Claims> {
    pub token_service: Arc<T>,
    pub cookie_name: Option<String>,
    pub enrich_context_tenant: bool,
    pub revocation_checker: Option<Arc<dyn RevocationChecker>>,
    pub session_validator: Option<Arc<dyn SessionValidator<C>>>,
    _marker: PhantomData<fn() -> C>,
}

/// Backwards-compatible alias for [`TypedAuthConfig`] using standard [`Claims`].
pub type AuthConfig<T> = TypedAuthConfig<T, Claims>;

impl<T, C> Clone for TypedAuthConfig<T, C> {
    fn clone(&self) -> Self {
        Self {
            token_service: Arc::clone(&self.token_service),
            cookie_name: self.cookie_name.clone(),
            enrich_context_tenant: self.enrich_context_tenant,
            revocation_checker: self.revocation_checker.clone(),
            session_validator: self.session_validator.clone(),
            _marker: PhantomData,
        }
    }
}

impl<T, C> TypedAuthConfig<T, C> {
    pub fn new(token_service: Arc<T>) -> Self {
        Self {
            token_service,
            cookie_name: None,
            enrich_context_tenant: true,
            revocation_checker: None,
            session_validator: None,
            _marker: PhantomData,
        }
    }

    pub fn with_cookie_name(mut self, name: impl Into<String>) -> Self {
        self.cookie_name = Some(name.into());
        self
    }

    /// When enabled (default), updates any [`RequestContext`] request extension using the
    /// verified claim's `tenant_id()` if present.
    pub fn with_enrich_context_tenant(mut self, enabled: bool) -> Self {
        self.enrich_context_tenant = enabled;
        self
    }

    /// Attaches an optional [`RevocationChecker`] invoked whenever [`ClaimsContext::token_id`]
    /// returns `Some(jti)`.
    pub fn with_revocation_checker(mut self, checker: Arc<dyn RevocationChecker>) -> Self {
        self.revocation_checker = Some(checker);
        self
    }

    /// Attaches a stateful [`SessionValidator`] executed after cryptographic token verification,
    /// enabling handlers to require [`VerifiedSession<C>`].
    pub fn with_session_validator(mut self, validator: Arc<dyn SessionValidator<C>>) -> Self {
        self.session_validator = Some(validator);
        self
    }
}

impl<T, C> TypedAuthConfig<T, C>
where
    C: Clone + Send + Sync + 'static,
{
    /// Attaches an async closure as a stateful [`SessionValidator`], avoiding manual
    /// `Pin<Box<dyn Future>>` trait implementation boilerplate.
    pub fn with_session_check<F, Fut>(self, f: F) -> Self
    where
        F: Fn(C) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = clrinf_core::auth::AuthResult<()>> + Send + 'static,
    {
        self.with_session_validator(Arc::new(clrinf_core::auth::session_validator_fn(f)))
    }
}

#[derive(Clone)]
struct VerifiedSessionMarker<C>(C);

fn map_auth_error(err: AuthError) -> AppError {
    match err {
        AuthError::TokenExpired => {
            AppError::unauthorized_code("TOKEN_EXPIRED", "Authentication token expired")
        }
        AuthError::SessionRevoked => {
            AppError::unauthorized_code("TOKEN_REVOKED", "Authentication session has been revoked")
        }
        AuthError::Forbidden(msg) => AppError::forbidden_code("FORBIDDEN", msg),
        AuthError::InvalidToken(_) | AuthError::MissingCredentials => {
            AppError::unauthorized_code("INVALID_TOKEN", "Invalid authentication token")
        }
        AuthError::Other(msg) => AppError::Internal(msg),
    }
}

async fn run_typed_auth<T, C>(
    cfg: TypedAuthConfig<T, C>,
    mut req: Request,
    next: Next,
    required: bool,
) -> Response
where
    T: TypedTokenService<C>,
    C: ClaimsContext + Clone + Send + Sync + 'static,
{
    let Some(token) = extract_bearer_or_cookie(req.headers(), cfg.cookie_name.as_deref()) else {
        if !required {
            return next.run(req).await;
        }
        return AppError::unauthorized_code(
            "MISSING_CREDENTIALS",
            "Missing authentication credentials",
        )
        .into_response();
    };

    let claims = match cfg.token_service.verify_claims(&token).await {
        Ok(claims) => claims,
        Err(err) => {
            if !required {
                return next.run(req).await;
            }
            return map_auth_error(err).into_response();
        }
    };

    let mut session_verified_statefully = false;
    if let (Some(checker), Some(token_id)) = (&cfg.revocation_checker, claims.token_id()) {
        match checker.is_revoked(token_id).await {
            Ok(true) => {
                if !required {
                    return next.run(req).await;
                }
                return AppError::unauthorized_code(
                    "TOKEN_REVOKED",
                    "Authentication token has been revoked",
                )
                .into_response();
            }
            Ok(false) => {
                session_verified_statefully = true;
            }
            Err(err) => {
                if !required {
                    return next.run(req).await;
                }
                return map_auth_error(err).into_response();
            }
        }
    }

    if let Some(validator) = &cfg.session_validator {
        if let Err(err) = validator.validate_session(&claims).await {
            if !required {
                return next.run(req).await;
            }
            return map_auth_error(err).into_response();
        }
        session_verified_statefully = true;
    }

    let mut enriched_ctx: Option<RequestContext> = None;
    if cfg.enrich_context_tenant
        && let Some(tenant_id) = claims.tenant_id().filter(|t| !t.is_empty())
    {
        let updated_ctx = match req.extensions().get::<RequestContext>() {
            Some(existing) => existing.with_tenant(tenant_id),
            None => RequestContext::root(tenant_id),
        };
        match updated_ctx {
            Ok(ctx) => {
                enriched_ctx = Some(ctx.clone());
                req.extensions_mut().insert(ctx);
            }
            Err(err) => {
                if !required {
                    return next.run(req).await;
                }
                return AppError::unauthorized_code(
                    "INVALID_TENANT_CLAIM",
                    format!("Invalid tenant claim: {err}"),
                )
                .into_response();
            }
        }
    }

    if session_verified_statefully {
        req.extensions_mut()
            .insert(VerifiedSessionMarker(claims.clone()));
    }
    req.extensions_mut().insert(claims);
    let mut response = next.run(req).await;
    if let Some(ctx) = enriched_ctx {
        response.extensions_mut().insert(ctx);
    }
    response
}

/// Verifies custom claim tokens with [`TypedTokenService`], checks optional revocation,
/// attaches `C` as a request extension, and optionally enriches [`RequestContext`].
pub async fn typed_auth_middleware<T, C>(
    State(cfg): State<TypedAuthConfig<T, C>>,
    req: Request,
    next: Next,
) -> Response
where
    T: TypedTokenService<C>,
    C: ClaimsContext + Clone + Send + Sync + 'static,
{
    run_typed_auth(cfg, req, next, true).await
}

/// Optional authentication middleware for public/hybrid endpoints: verifies credentials when
/// present, degrades cleanly to anonymous (`None` in [`OptionalAuthenticated<C>`] /
/// [`OptionalVerifiedSession<C>`]) when absent, malformed, or revoked.
pub async fn optional_typed_auth_middleware<T, C>(
    State(cfg): State<TypedAuthConfig<T, C>>,
    req: Request,
    next: Next,
) -> Response
where
    T: TypedTokenService<C>,
    C: ClaimsContext + Clone + Send + Sync + 'static,
{
    run_typed_auth(cfg, req, next, false).await
}

/// Verifies Bearer or Cookie tokens with any [`TypedTokenService<Claims>`] (including any
/// [`clrinf_core::auth::TokenService`]), attaches [`Claims`] as a request extension, and
/// optionally enriches [`RequestContext`] with the claim's tenant ID.
pub async fn auth_middleware<T: TypedTokenService<Claims> + 'static>(
    State(cfg): State<AuthConfig<T>>,
    req: Request,
    next: Next,
) -> Response {
    run_typed_auth(cfg, req, next, true).await
}

/// Axum request-parts extractor yielding verified authentication claims `C` inserted by
/// [`auth_middleware`] or [`typed_auth_middleware`].
#[derive(Clone, Debug)]
pub struct Authenticated<C>(pub C);

impl<C> Authenticated<C> {
    pub fn into_inner(self) -> C {
        self.0
    }
}

impl<C> std::ops::Deref for Authenticated<C> {
    type Target = C;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<S, C> FromRequestParts<S> for Authenticated<C>
where
    S: Send + Sync,
    C: Clone + Send + Sync + 'static,
{
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        parts
            .extensions
            .get::<C>()
            .cloned()
            .map(Self)
            .ok_or_else(|| {
                AppError::unauthorized_code("MISSING_CREDENTIALS", "Missing authenticated claims")
            })
    }
}

/// Fail-closed Axum extractor guaranteeing both cryptographic token verification AND stateful
/// [`SessionValidator<C>`] / [`RevocationChecker`] validation have passed before the handler runs.
///
/// If the auth middleware was configured without any stateful session validator or revocation check,
/// extraction fails closed with `500 SESSION_VALIDATOR_UNCONFIGURED`.
#[derive(Clone, Debug)]
pub struct VerifiedSession<C>(pub C);

impl<C> VerifiedSession<C> {
    pub fn into_inner(self) -> C {
        self.0
    }
}

impl<C> std::ops::Deref for VerifiedSession<C> {
    type Target = C;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<S, C> FromRequestParts<S> for VerifiedSession<C>
where
    S: Send + Sync,
    C: Clone + Send + Sync + 'static,
{
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        if let Some(verified) = parts.extensions.get::<VerifiedSessionMarker<C>>() {
            return Ok(Self(verified.0.clone()));
        }
        if parts.extensions.get::<C>().is_some() {
            return Err(AppError::internal_code(
                "SESSION_VALIDATOR_UNCONFIGURED",
                "VerifiedSession requires SessionValidator or RevocationChecker in auth middleware",
            ));
        }
        Err(AppError::unauthorized_code(
            "MISSING_CREDENTIALS",
            "Missing verified authentication session",
        ))
    }
}

/// Optional Axum extractor yielding verified authentication claims `Option<C>` on public or
/// hybrid endpoints protected by [`optional_typed_auth_middleware`].
#[derive(Clone, Debug)]
pub struct OptionalAuthenticated<C>(pub Option<C>);

impl<C> OptionalAuthenticated<C> {
    pub fn into_inner(self) -> Option<C> {
        self.0
    }
}

impl<S, C> FromRequestParts<S> for OptionalAuthenticated<C>
where
    S: Send + Sync,
    C: Clone + Send + Sync + 'static,
{
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        Ok(Self(parts.extensions.get::<C>().cloned()))
    }
}

/// Optional Axum extractor yielding `Some(C)` only when both token verification AND stateful
/// [`SessionValidator<C>`] / [`RevocationChecker`] validation succeeded.
#[derive(Clone, Debug)]
pub struct OptionalVerifiedSession<C>(pub Option<C>);

impl<C> OptionalVerifiedSession<C> {
    pub fn into_inner(self) -> Option<C> {
        self.0
    }
}

impl<S, C> FromRequestParts<S> for OptionalVerifiedSession<C>
where
    S: Send + Sync,
    C: Clone + Send + Sync + 'static,
{
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        Ok(Self(
            parts
                .extensions
                .get::<VerifiedSessionMarker<C>>()
                .map(|m| m.0.clone()),
        ))
    }
}

/// `SameSite` policy for [`SessionCookieBuilder`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SameSite {
    #[default]
    Strict,
    Lax,
    None,
}

impl SameSite {
    fn as_str(self) -> &'static str {
        match self {
            Self::Strict => "Strict",
            Self::Lax => "Lax",
            Self::None => "None",
        }
    }
}

/// Builder for secure `Set-Cookie` session headers (`HttpOnly`, `Secure`, and `SameSite=Strict`
/// enabled by default).
#[derive(Clone, Debug)]
pub struct SessionCookieBuilder {
    name: String,
    value: String,
    http_only: bool,
    secure: bool,
    same_site: SameSite,
    path: String,
    domain: Option<String>,
    max_age_secs: Option<i64>,
}

impl SessionCookieBuilder {
    pub fn new(name: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            value: value.into(),
            http_only: true,
            secure: true,
            same_site: SameSite::Strict,
            path: "/".into(),
            domain: None,
            max_age_secs: None,
        }
    }

    pub fn with_same_site(mut self, same_site: SameSite) -> Self {
        self.same_site = same_site;
        self
    }

    pub fn with_path(mut self, path: impl Into<String>) -> Self {
        self.path = path.into();
        self
    }

    pub fn with_domain(mut self, domain: impl Into<String>) -> Self {
        self.domain = Some(domain.into());
        self
    }

    pub fn with_max_age_secs(mut self, max_age_secs: i64) -> Self {
        self.max_age_secs = Some(max_age_secs);
        self
    }

    /// Explicit opt-out for plain HTTP local development (`http://localhost`).
    pub fn insecure_for_local_dev(mut self) -> Self {
        self.secure = false;
        self
    }

    fn format_header_string(
        &self,
        value_override: Option<&str>,
        max_age_override: Option<i64>,
    ) -> String {
        let value = value_override.unwrap_or(&self.value);
        let mut attrs = vec![format!("{}={value}", self.name)];
        attrs.push(format!("Path={}", self.path));
        if let Some(domain) = &self.domain {
            attrs.push(format!("Domain={domain}"));
        }
        if self.http_only {
            attrs.push("HttpOnly".into());
        }
        if self.secure {
            attrs.push("Secure".into());
        }
        attrs.push(format!("SameSite={}", self.same_site.as_str()));
        if let Some(max_age) = max_age_override.or(self.max_age_secs) {
            attrs.push(format!("Max-Age={max_age}"));
        }
        attrs.join("; ")
    }

    pub fn build_header_value(&self) -> Result<HeaderValue, AppError> {
        HeaderValue::from_str(&self.format_header_string(None, None))
            .map_err(|_| AppError::internal_code("INVALID_COOKIE_HEADER", "Invalid cookie header"))
    }

    /// Emits an expiration `Set-Cookie` header clearing the cookie immediately (`Max-Age=0`).
    pub fn build_clear_header_value(&self) -> Result<HeaderValue, AppError> {
        HeaderValue::from_str(&self.format_header_string(Some(""), Some(0)))
            .map_err(|_| AppError::internal_code("INVALID_COOKIE_HEADER", "Invalid cookie header"))
    }
}

/// Applies `Cache-Control: no-store`, `Pragma: no-cache`, and `Vary: Cookie, Authorization` to headers.
pub fn apply_no_store_headers(headers: &mut HeaderMap) {
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(PRAGMA, HeaderValue::from_static("no-cache"));
    headers.insert(VARY, HeaderValue::from_static("Cookie, Authorization"));
}

/// Attaches `no-store` / `Pragma: no-cache` headers to an Axum [`Response`].
pub fn with_no_store(mut response: Response) -> Response {
    apply_no_store_headers(response.headers_mut());
    response
}

/// Middleware marking all responses on a router with `Cache-Control: no-store`, `Pragma: no-cache`,
/// and `Vary: Cookie, Authorization`.
pub async fn no_store_middleware(req: Request, next: Next) -> Response {
    with_no_store(next.run(req).await)
}

/// SHA-256 hex digest of an empty request body (`""`).
pub const EMPTY_SHA256_HEX: &str =
    "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

/// Normalizes an IP address by unwrapping IPv4-mapped IPv6 addresses (`::ffff:a.b.c.d`)
/// into their canonical IPv4 form.
pub fn normalize_ip(ip: std::net::IpAddr) -> std::net::IpAddr {
    ip.to_canonical()
}

/// Normalizes an IP address via [`normalize_ip`] and formats it as a canonical string.
pub fn normalize_ip_str(ip: std::net::IpAddr) -> String {
    normalize_ip(ip).to_string()
}

/// Returns `true` when `raw` is a 64-character ASCII hexadecimal SHA-256 digest string.
pub fn is_valid_sha256_hex(raw: &str) -> bool {
    raw.len() == 64 && raw.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Compares two byte slices in constant time with respect to their contents when lengths match.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    std::hint::black_box(diff) == 0
}

fn ipv4_netmask(prefix: u8) -> u32 {
    if prefix == 0 {
        0
    } else {
        u32::MAX << (32 - prefix)
    }
}

fn ipv6_netmask(prefix: u8) -> u128 {
    if prefix == 0 {
        0
    } else {
        u128::MAX << (128 - prefix)
    }
}

/// IPv4/IPv6 CIDR and exact-IP allowlist that canonicalizes IPv4-mapped IPv6 addresses
/// (`::ffff:a.b.c.d`) and ignores malformed or out-of-range patterns without panicking.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CidrAllowlist {
    v4: Vec<(u32, u32)>,
    v6: Vec<(u128, u128)>,
}

impl CidrAllowlist {
    /// Parses exact IPv4/IPv6 addresses and `ip/prefix` CIDR patterns, safely ignoring empty,
    /// malformed, or out-of-range patterns.
    pub fn from_patterns<S: AsRef<str>>(patterns: &[S]) -> Self {
        let mut allowlist = Self::default();
        for raw in patterns {
            let trimmed = raw.as_ref().trim();
            if trimmed.is_empty() {
                continue;
            }
            if let Some((ip_part, prefix_part)) = trimmed.split_once('/') {
                if prefix_part.is_empty() || !prefix_part.bytes().all(|b| b.is_ascii_digit()) {
                    continue;
                }
                let Ok(prefix) = prefix_part.parse::<u8>() else {
                    continue;
                };
                let Ok(ip) = ip_part.parse::<std::net::IpAddr>() else {
                    continue;
                };
                match ip {
                    std::net::IpAddr::V4(v4) if prefix <= 32 => {
                        let mask = ipv4_netmask(prefix);
                        allowlist.v4.push((u32::from(v4) & mask, mask));
                    }
                    std::net::IpAddr::V6(v6) if prefix <= 128 => {
                        if let Some(mapped_v4) = v6.to_ipv4_mapped()
                            && prefix >= 96
                        {
                            let mask = ipv4_netmask(prefix - 96);
                            allowlist.v4.push((u32::from(mapped_v4) & mask, mask));
                            continue;
                        }
                        let mask = ipv6_netmask(prefix);
                        allowlist.v6.push((u128::from(v6) & mask, mask));
                    }
                    _ => {}
                }
            } else if let Ok(ip) = trimmed.parse::<std::net::IpAddr>() {
                match normalize_ip(ip) {
                    std::net::IpAddr::V4(v4) => allowlist.v4.push((u32::from(v4), u32::MAX)),
                    std::net::IpAddr::V6(v6) => allowlist.v6.push((u128::from(v6), u128::MAX)),
                }
            }
        }
        allowlist
    }

    /// Returns `true` if no valid IP or CIDR rules were configured.
    pub fn is_empty(&self) -> bool {
        self.v4.is_empty() && self.v6.is_empty()
    }

    /// Returns `true` if `ip` (after IPv4-mapped IPv6 canonicalization) matches any configured rule.
    pub fn is_allowed_ip(&self, ip: std::net::IpAddr) -> bool {
        match normalize_ip(ip) {
            std::net::IpAddr::V4(v4) => {
                let bits = u32::from(v4);
                self.v4.iter().any(|&(net, mask)| (bits & mask) == net)
            }
            std::net::IpAddr::V6(v6) => {
                let bits = u128::from(v6);
                self.v6.iter().any(|&(net, mask)| (bits & mask) == net)
            }
        }
    }

    /// Parses `raw` as an IP address and checks [`Self::is_allowed_ip`].
    pub fn is_allowed_str(&self, raw: &str) -> bool {
        raw.trim()
            .parse::<std::net::IpAddr>()
            .map(|ip| self.is_allowed_ip(ip))
            .unwrap_or(false)
    }
}

/// Bounded in-memory nonce replay-protection cache keyed by `(scope, nonce)` with TTL
/// expiration and deterministic earliest-expiry eviction under flood conditions.
#[derive(Clone)]
pub struct BoundedNonceCache {
    entries: Arc<Mutex<HashMap<(String, String), i64>>>,
    max_entries: usize,
    clock: Arc<dyn clrinf_core::Clock>,
}

impl std::fmt::Debug for BoundedNonceCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let len = self.entries.lock().unwrap_or_else(|e| e.into_inner()).len();
        f.debug_struct("BoundedNonceCache")
            .field("max_entries", &self.max_entries)
            .field("len", &len)
            .finish_non_exhaustive()
    }
}

impl BoundedNonceCache {
    /// Creates a [`BoundedNonceCache`] backed by [`clrinf_core::SystemClock`] with capacity
    /// clamped to at least `1`.
    pub fn new(max_entries: usize) -> Self {
        Self::with_clock(max_entries, Arc::new(clrinf_core::SystemClock))
    }

    /// Creates a [`BoundedNonceCache`] using an explicit [`clrinf_core::Clock`] implementation
    /// (for deterministic testing) with capacity clamped to at least `1`.
    pub fn with_clock(max_entries: usize, clock: Arc<dyn clrinf_core::Clock>) -> Self {
        Self {
            entries: Arc::new(Mutex::new(HashMap::new())),
            max_entries: max_entries.max(1),
            clock,
        }
    }

    /// Checks whether `(scope, nonce)` is fresh at the configured clock's current second,
    /// recording it until `now_secs + ttl_secs` when accepted.
    pub fn check_and_record(&self, scope: &str, nonce: &str, ttl_secs: i64) -> bool {
        self.check_and_record_at(scope, nonce, self.clock.now_secs(), ttl_secs)
    }

    /// Deterministic replay check at explicit Unix timestamp `now_secs` (seconds).
    ///
    /// Rejects empty/whitespace-only `nonce` or `ttl_secs <= 0`, rejects active replays
    /// (`expires_at > now_secs`), prunes expired entries before evicting earliest-expiring
    /// entries under flood conditions, and never exceeds `max_entries`.
    pub fn check_and_record_at(
        &self,
        scope: &str,
        nonce: &str,
        now_secs: i64,
        ttl_secs: i64,
    ) -> bool {
        if nonce.trim().is_empty() || ttl_secs <= 0 {
            return false;
        }

        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let key = (scope.to_owned(), nonce.to_owned());
        if entries
            .get(&key)
            .is_some_and(|&expires_at| expires_at > now_secs)
        {
            return false;
        }

        if entries.len() >= self.max_entries {
            entries.retain(|_, exp| *exp > now_secs);
            while entries.len() >= self.max_entries {
                let Some(evict_key) = entries
                    .iter()
                    .min_by(|(k_a, exp_a), (k_b, exp_b)| {
                        exp_a.cmp(exp_b).then_with(|| k_a.cmp(k_b))
                    })
                    .map(|(k, _)| k.clone())
                else {
                    break;
                };
                entries.remove(&evict_key);
            }
        }

        entries.insert(key, now_secs.saturating_add(ttl_secs));
        true
    }

    /// Returns the current number of stored nonce entries (including any unpruned expired ones).
    pub fn len(&self) -> usize {
        self.entries.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    /// Returns `true` when no entries are currently stored.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[cfg(feature = "hmac-auth")]
mod hmac_auth_impl {
    use super::{Arc, AuthError, is_valid_sha256_hex};
    use clrinf_core::{
        auth::AuthResult,
        clock::{Clock, SystemClock},
    };
    use hmac::{Hmac, KeyInit, Mac};
    use sha2::Sha256;
    use std::fmt;

    pub(super) type HmacSha256 = Hmac<Sha256>;

    pub(super) fn scrub_bytes(bytes: &mut [u8]) {
        for b in bytes {
            // Volatile write prevents dead-store elimination on drop without requiring `zeroize`.
            unsafe { std::ptr::write_volatile(b, 0) };
        }
        std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
    }

    #[derive(Clone)]
    pub(crate) struct SecretBytes(Vec<u8>);

    impl SecretBytes {
        pub(crate) fn new(bytes: Vec<u8>) -> Self {
            Self(bytes)
        }

        pub(crate) fn as_slice(&self) -> &[u8] {
            &self.0
        }
    }

    impl Drop for SecretBytes {
        fn drop(&mut self) {
            scrub_bytes(&mut self.0);
        }
    }

    pub(super) fn hex_encode_lower(bytes: &[u8]) -> String {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut out = String::with_capacity(bytes.len() * 2);
        for &b in bytes {
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
        out
    }

    fn hex_nibble(b: u8) -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    }

    pub(super) fn hex_decode_32(raw: &str) -> Option<[u8; 32]> {
        let bytes = raw.as_bytes();
        if bytes.len() != 64 {
            return None;
        }
        let mut out = [0u8; 32];
        let (pairs, _) = bytes.as_chunks::<2>();
        for (dst, pair) in out.iter_mut().zip(pairs) {
            let hi = hex_nibble(pair[0])?;
            let lo = hex_nibble(pair[1])?;
            *dst = (hi << 4) | lo;
        }
        Some(out)
    }

    /// Formats the canonical multi-line signing string for internal-service HMAC-SHA256 request authentication:
    /// `{METHOD_UPPER}\n{path_and_query}\n{timestamp}\n{nonce_trimmed}\n{sha256_trimmed_lower}\n{subject_id_trimmed}`.
    pub fn canonical_signing_string(
        method: &str,
        path_and_query: &str,
        timestamp: i64,
        nonce: &str,
        content_sha256_hex: &str,
        subject_id: &str,
    ) -> String {
        format!(
            "{}\n{}\n{}\n{}\n{}\n{}",
            method.trim().to_ascii_uppercase(),
            path_and_query,
            timestamp,
            nonce.trim(),
            content_sha256_hex.trim().to_ascii_lowercase(),
            subject_id.trim(),
        )
    }

    /// Internal-service HMAC-SHA256 request signer and verifier with configurable clock skew,
    /// nonce constraints, and injectable [`Clock`].
    #[derive(Clone)]
    pub struct HmacRequestAuth {
        secret: SecretBytes,
        max_clock_skew_secs: i64,
        max_nonce_len: usize,
        clock: Arc<dyn Clock>,
    }

    impl fmt::Debug for HmacRequestAuth {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.debug_struct("HmacRequestAuth")
                .field("max_clock_skew_secs", &self.max_clock_skew_secs)
                .field("max_nonce_len", &self.max_nonce_len)
                .finish_non_exhaustive()
        }
    }

    impl HmacRequestAuth {
        /// Creates a new [`HmacRequestAuth`] instance using the supplied shared secret.
        ///
        /// Rejects empty or ASCII-whitespace-only secrets; stores non-empty secret bytes verbatim
        /// and scrubs them on drop. Defaults to `max_clock_skew_secs = 60`, `max_nonce_len = 128`,
        /// and [`SystemClock`].
        pub fn new(secret: impl AsRef<[u8]>) -> AuthResult<Self> {
            let raw = secret.as_ref();
            if raw.is_empty() || raw.iter().all(|b| b.is_ascii_whitespace()) {
                return Err(AuthError::Other(
                    "HMAC request auth secret must not be empty or whitespace-only".into(),
                ));
            }
            Ok(Self {
                secret: SecretBytes::new(raw.to_vec()),
                max_clock_skew_secs: 60,
                max_nonce_len: 128,
                clock: Arc::new(SystemClock),
            })
        }

        pub fn with_max_clock_skew_secs(mut self, secs: i64) -> Self {
            self.max_clock_skew_secs = secs;
            self
        }

        pub fn with_max_nonce_len(mut self, len: usize) -> Self {
            self.max_nonce_len = len;
            self
        }

        pub fn with_clock(mut self, clock: Arc<dyn Clock>) -> Self {
            self.clock = clock;
            self
        }

        /// Computes the lowercase 64-char hex HMAC-SHA256 signature for [`canonical_signing_string`].
        pub fn sign_hex(
            &self,
            method: &str,
            path_and_query: &str,
            timestamp: i64,
            nonce: &str,
            content_sha256_hex: &str,
            subject_id: &str,
        ) -> AuthResult<String> {
            let canonical = canonical_signing_string(
                method,
                path_and_query,
                timestamp,
                nonce,
                content_sha256_hex,
                subject_id,
            );
            let mut mac = HmacSha256::new_from_slice(self.secret.as_slice())
                .map_err(|e| AuthError::Other(format!("Invalid HMAC secret: {e}")))?;
            mac.update(canonical.as_bytes());
            Ok(hex_encode_lower(&mac.finalize().into_bytes()))
        }

        /// Verifies an HMAC-signed request at the explicit Unix timestamp `now_ts` (in seconds),
        /// returning the normalized lowercase SHA-256 hex digest on success.
        #[allow(clippy::too_many_arguments)]
        pub fn verify_hex_at(
            &self,
            method: &str,
            path_and_query: &str,
            subject_id: &str,
            timestamp_raw: &str,
            nonce: &str,
            content_sha256_raw: &str,
            signature_hex: &str,
            now_ts: i64,
        ) -> AuthResult<String> {
            let nonce_trimmed = nonce.trim();
            if nonce_trimmed.is_empty()
                || nonce_trimmed.len() > self.max_nonce_len
                || nonce_trimmed
                    .chars()
                    .any(|c| c.is_control() || c.is_whitespace())
            {
                return Err(AuthError::InvalidToken("Invalid request nonce".into()));
            }

            let ts: i64 = timestamp_raw
                .trim()
                .parse()
                .map_err(|_| AuthError::InvalidToken("Invalid request timestamp".into()))?;
            if now_ts
                .checked_sub(ts)
                .and_then(|d| d.checked_abs())
                .is_none_or(|d| d > self.max_clock_skew_secs)
            {
                return Err(AuthError::TokenExpired);
            }

            let sha_trimmed = content_sha256_raw.trim();
            if !is_valid_sha256_hex(sha_trimmed) {
                return Err(AuthError::InvalidToken(
                    "Invalid content SHA-256 hex digest".into(),
                ));
            }
            let sha_lower = sha_trimmed.to_ascii_lowercase();

            let sig_bytes = hex_decode_32(signature_hex.trim())
                .ok_or_else(|| AuthError::InvalidToken("Invalid request signature hex".into()))?;

            let canonical = canonical_signing_string(
                method,
                path_and_query,
                ts,
                nonce_trimmed,
                &sha_lower,
                subject_id,
            );
            let mut mac = HmacSha256::new_from_slice(self.secret.as_slice())
                .map_err(|e| AuthError::Other(format!("Invalid HMAC secret: {e}")))?;
            mac.update(canonical.as_bytes());
            mac.verify_slice(&sig_bytes)
                .map_err(|_| AuthError::InvalidToken("Invalid request HMAC signature".into()))?;

            Ok(sha_lower)
        }

        /// Verifies an HMAC-signed request against the configured [`Clock`], returning the
        /// normalized lowercase SHA-256 hex digest on success.
        #[allow(clippy::too_many_arguments)]
        pub fn verify_hex(
            &self,
            method: &str,
            path_and_query: &str,
            subject_id: &str,
            timestamp_raw: &str,
            nonce: &str,
            content_sha256_raw: &str,
            signature_hex: &str,
        ) -> AuthResult<String> {
            self.verify_hex_at(
                method,
                path_and_query,
                subject_id,
                timestamp_raw,
                nonce,
                content_sha256_raw,
                signature_hex,
                self.clock.now_secs(),
            )
        }
    }
}

#[cfg(feature = "signed-token")]
mod signed_token_impl {
    use super::hmac_auth_impl::{
        HmacSha256, SecretBytes, hex_decode_32, hex_encode_lower, scrub_bytes,
    };
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    use clrinf_core::auth::{AuthError, AuthResult};
    use hmac::{KeyInit, Mac};
    use sha2::{Digest, Sha256};
    use std::fmt;

    /// Zero-panic HMAC-SHA256 payload signer and verifier backed by volatile-scrubbed key bytes.
    #[derive(Clone)]
    pub struct SignedPayloadToken {
        key: SecretBytes,
    }

    impl fmt::Debug for SignedPayloadToken {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.debug_struct("SignedPayloadToken").finish_non_exhaustive()
        }
    }

    impl SignedPayloadToken {
        /// Creates a [`SignedPayloadToken`] directly from non-empty secret bytes.
        pub fn from_secret(secret: impl AsRef<[u8]>) -> AuthResult<Self> {
            let raw = secret.as_ref();
            if raw.is_empty() {
                return Err(AuthError::Other(
                    "Signed token secret must not be empty".into(),
                ));
            }
            Ok(Self {
                key: SecretBytes::new(raw.to_vec()),
            })
        }

        /// Derives a domain-separated 32-byte key via `HMAC-SHA256(secret, domain_label)`.
        pub fn from_derived_key(secret: impl AsRef<[u8]>, domain_label: &[u8]) -> AuthResult<Self> {
            let raw = secret.as_ref();
            if raw.is_empty() || domain_label.is_empty() {
                return Err(AuthError::Other(
                    "Signed token secret and domain label must not be empty".into(),
                ));
            }
            let mut mac = HmacSha256::new_from_slice(raw)
                .map_err(|e| AuthError::Other(format!("Invalid HMAC secret: {e}")))?;
            mac.update(domain_label);
            let derived = mac.finalize().into_bytes();
            Ok(Self {
                key: SecretBytes::new(derived.to_vec()),
            })
        }

        fn new_mac(&self) -> HmacSha256 {
            let mut block_key = hmac::digest::Key::<HmacSha256>::default();
            let raw = self.key.as_slice();
            if raw.len() <= block_key.len() {
                block_key[..raw.len()].copy_from_slice(raw);
            } else {
                let hashed = Sha256::digest(raw);
                block_key[..hashed.len()].copy_from_slice(&hashed);
            }
            let mac = HmacSha256::new(&block_key);
            scrub_bytes(block_key.as_mut_slice());
            mac
        }

        fn compute_mac(&self, payload: &[u8]) -> [u8; 32] {
            let mut mac = self.new_mac();
            mac.update(payload);
            mac.finalize().into_bytes().into()
        }

        /// Signs `payload` and returns `"{base64url_no_pad(payload)}.{base64url_no_pad(mac)}"`.
        pub fn sign_bytes(&self, payload: &[u8]) -> String {
            let tag = self.compute_mac(payload);
            format!(
                "{}.{}",
                URL_SAFE_NO_PAD.encode(payload),
                URL_SAFE_NO_PAD.encode(tag)
            )
        }

        /// Verifies a signed token produced by [`Self::sign_bytes`] and returns the decoded payload.
        pub fn verify_bytes(&self, token: &str) -> AuthResult<Vec<u8>> {
            let (payload_b64, sig_b64) = token
                .split_once('.')
                .ok_or_else(|| AuthError::InvalidToken("Malformed signed token".into()))?;
            let payload = URL_SAFE_NO_PAD
                .decode(payload_b64.as_bytes())
                .map_err(|_| {
                    AuthError::InvalidToken("Invalid signed token payload encoding".into())
                })?;
            let sig = URL_SAFE_NO_PAD.decode(sig_b64.as_bytes()).map_err(|_| {
                AuthError::InvalidToken("Invalid signed token signature encoding".into())
            })?;
            let mut mac = self.new_mac();
            mac.update(&payload);
            mac.verify_slice(&sig)
                .map_err(|_| AuthError::InvalidToken("Invalid signed token signature".into()))?;
            Ok(payload)
        }

        /// Computes `HMAC-SHA256(key, payload)` and returns a 64-char lowercase hex string.
        pub fn sign_mac_hex(&self, payload: &[u8]) -> String {
            let tag = self.compute_mac(payload);
            hex_encode_lower(&tag)
        }

        /// Verifies a 64-character hex HMAC-SHA256 signature over `payload`.
        pub fn verify_mac_hex(&self, payload: &[u8], sig_hex: &str) -> AuthResult<()> {
            let sig_bytes = hex_decode_32(sig_hex.trim()).ok_or_else(|| {
                AuthError::InvalidToken("Invalid signed token signature hex".into())
            })?;
            let mut mac = self.new_mac();
            mac.update(payload);
            mac.verify_slice(&sig_bytes)
                .map_err(|_| AuthError::InvalidToken("Invalid signed token signature".into()))
        }
    }
}

#[cfg(feature = "jwt-hs256-rust-crypto")]
pub(crate) use hmac_auth_impl::SecretBytes;
#[cfg(feature = "hmac-auth")]
pub use hmac_auth_impl::{HmacRequestAuth, canonical_signing_string};
#[cfg(feature = "signed-token")]
pub use signed_token_impl::SignedPayloadToken;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_cookie_token_handles_malformed_segments_trailing_semicolons_and_flags() {
        let mut h1 = HeaderMap::new();
        h1.insert(COOKIE, "clrinf_session=tok123; ".parse().unwrap());
        assert_eq!(extract_cookie_token(&h1, "clrinf_session"), Some("tok123"));

        let mut h2 = HeaderMap::new();
        h2.insert(
            COOKIE,
            "HttpOnly; Secure; ; clrinf_session=tok456".parse().unwrap(),
        );
        assert_eq!(extract_cookie_token(&h2, "clrinf_session"), Some("tok456"));

        let mut h3 = HeaderMap::new();
        h3.insert(
            COOKIE,
            "prefs=dark; flagonly; empty=; clrinf_session=tok=789; tail"
                .parse()
                .unwrap(),
        );
        assert_eq!(extract_cookie_token(&h3, "clrinf_session"), Some("tok=789"));
        assert_eq!(extract_cookie_token(&h3, "empty"), None);
        assert_eq!(extract_cookie_token(&h3, "missing"), None);
    }
}

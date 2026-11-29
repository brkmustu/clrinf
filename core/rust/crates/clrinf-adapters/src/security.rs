use crate::AppError;
use axum::{
    extract::{FromRequestParts, Request, State},
    http::{
        header::{CACHE_CONTROL, COOKIE, ORIGIN, PRAGMA, VARY},
        request::Parts,
        HeaderMap, HeaderValue,
    },
    middleware::Next,
    response::{IntoResponse, Response},
};
use clrinf_core::{
    auth::{
        AuthError, Claims, ClaimsContext, RevocationChecker, SessionValidator, TypedTokenService,
    },
    RequestContext,
};
use std::collections::HashSet;
use std::marker::PhantomData;
use std::sync::Arc;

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

/// Exact origin allowlist for browser and WebSocket (CSWSH) request validation.
#[derive(Clone, Debug, Default)]
pub struct OriginAllowlist {
    origins: HashSet<String>,
    missing_origin_policy: MissingOriginPolicy,
}

fn normalize_origin(origin: &str) -> String {
    origin.trim().trim_end_matches('/').to_ascii_lowercase()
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
        }
    }

    pub fn from_csv(raw: &str) -> Self {
        Self::new(raw.split(','))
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
        !normalized.is_empty() && self.origins.contains(&normalized)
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
    if cfg.enrich_context_tenant {
        if let Some(tenant_id) = claims.tenant_id().filter(|t| !t.is_empty()) {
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

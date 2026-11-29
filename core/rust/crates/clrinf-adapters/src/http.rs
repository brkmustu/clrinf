use axum::{
    extract::{Request, State},
    http::{header::RETRY_AFTER, HeaderMap, HeaderValue, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
    Json,
};
use clrinf_core::{BusinessRuleViolation, ErrorEnvelope, RequestContext, ValidationError};
use serde_json::{json, Value};
use std::fmt;
use std::sync::Arc;
use uuid::Uuid;

#[derive(Clone, Debug)]
pub enum AppError {
    Unauthorized(String),
    Forbidden(String),
    BadRequest(String),
    NotFound(String),
    Conflict(String),
    PayloadTooLarge(String),
    TooManyRequests {
        message: String,
        retry_after_secs: Option<u64>,
    },
    RateLimited {
        code: String,
        message: String,
        retry_after_secs: Option<u64>,
    },
    Unavailable(String),
    Internal(String),
    Custom {
        status: StatusCode,
        code: String,
        message: String,
        retryable: bool,
    },
}

impl From<BusinessRuleViolation> for AppError {
    fn from(value: BusinessRuleViolation) -> Self {
        let status = value
            .status_hint
            .and_then(|s| StatusCode::from_u16(s).ok())
            .unwrap_or(StatusCode::UNPROCESSABLE_ENTITY);
        Self::Custom {
            status,
            code: value.error_code,
            message: value.message,
            retryable: status == StatusCode::SERVICE_UNAVAILABLE
                || status == StatusCode::TOO_MANY_REQUESTS,
        }
    }
}

impl AppError {
    pub fn custom(status: StatusCode, code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::Custom {
            status,
            code: code.into(),
            message: message.into(),
            retryable: status == StatusCode::SERVICE_UNAVAILABLE
                || status == StatusCode::TOO_MANY_REQUESTS,
        }
    }

    pub fn unauthorized_code(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::custom(StatusCode::UNAUTHORIZED, code, message)
    }

    pub fn forbidden_code(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::custom(StatusCode::FORBIDDEN, code, message)
    }

    pub fn bad_request_code(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::custom(StatusCode::BAD_REQUEST, code, message)
    }

    pub fn not_found_code(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::custom(StatusCode::NOT_FOUND, code, message)
    }

    pub fn conflict_code(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::custom(StatusCode::CONFLICT, code, message)
    }

    pub fn unavailable_code(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::custom(StatusCode::SERVICE_UNAVAILABLE, code, message)
    }

    pub fn payload_too_large_code(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::custom(StatusCode::PAYLOAD_TOO_LARGE, code, message)
    }

    pub fn too_many_requests_code(
        code: impl Into<String>,
        message: impl Into<String>,
        retry_after_secs: Option<u64>,
    ) -> Self {
        Self::RateLimited {
            code: code.into(),
            message: message.into(),
            retry_after_secs,
        }
    }

    pub fn internal_code(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::custom(StatusCode::INTERNAL_SERVER_ERROR, code, message)
    }

    /// Returns the HTTP [`StatusCode`] mapped by this error.
    pub fn status(&self) -> StatusCode {
        match self {
            Self::Unauthorized(_) => StatusCode::UNAUTHORIZED,
            Self::Forbidden(_) => StatusCode::FORBIDDEN,
            Self::BadRequest(_) => StatusCode::BAD_REQUEST,
            Self::NotFound(_) => StatusCode::NOT_FOUND,
            Self::Conflict(_) => StatusCode::CONFLICT,
            Self::PayloadTooLarge(_) => StatusCode::PAYLOAD_TOO_LARGE,
            Self::TooManyRequests { .. } | Self::RateLimited { .. } => {
                StatusCode::TOO_MANY_REQUESTS
            }
            Self::Unavailable(_) => StatusCode::SERVICE_UNAVAILABLE,
            Self::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
            Self::Custom { status, .. } => *status,
        }
    }

    fn parts(&self) -> (StatusCode, String, String, bool, Option<u64>) {
        match self {
            Self::Unauthorized(message) => (
                StatusCode::UNAUTHORIZED,
                "UNAUTHORIZED".into(),
                message.clone(),
                false,
                None,
            ),
            Self::Forbidden(message) => (
                StatusCode::FORBIDDEN,
                "FORBIDDEN".into(),
                message.clone(),
                false,
                None,
            ),
            Self::BadRequest(message) => (
                StatusCode::BAD_REQUEST,
                "BAD_REQUEST".into(),
                message.clone(),
                false,
                None,
            ),
            Self::NotFound(message) => (
                StatusCode::NOT_FOUND,
                "NOT_FOUND".into(),
                message.clone(),
                false,
                None,
            ),
            Self::Conflict(message) => (
                StatusCode::CONFLICT,
                "CONFLICT".into(),
                message.clone(),
                false,
                None,
            ),
            Self::PayloadTooLarge(message) => (
                StatusCode::PAYLOAD_TOO_LARGE,
                "PAYLOAD_TOO_LARGE".into(),
                message.clone(),
                false,
                None,
            ),
            Self::TooManyRequests {
                message,
                retry_after_secs,
            } => (
                StatusCode::TOO_MANY_REQUESTS,
                "TOO_MANY_REQUESTS".into(),
                message.clone(),
                true,
                *retry_after_secs,
            ),
            Self::RateLimited {
                code,
                message,
                retry_after_secs,
            } => (
                StatusCode::TOO_MANY_REQUESTS,
                code.clone(),
                message.clone(),
                true,
                *retry_after_secs,
            ),
            Self::Unavailable(message) => (
                StatusCode::SERVICE_UNAVAILABLE,
                "UNAVAILABLE".into(),
                message.clone(),
                true,
                None,
            ),
            Self::Internal(message) => {
                tracing::error!(error = %message, "request failed");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "INTERNAL_ERROR".into(),
                    "Internal server error".into(),
                    false,
                    None,
                )
            }
            Self::Custom {
                status,
                code,
                message,
                retryable,
            } => (*status, code.clone(), message.clone(), *retryable, None),
        }
    }
}

/// Custom error body formatter signature for [`ErrorWireFormat::Custom`].
pub type CustomErrorFormatter =
    Arc<dyn Fn(StatusCode, &str, &str, Option<&RequestContext>, bool) -> Value + Send + Sync>;

/// Selects the JSON wire schema serialized for [`AppError`] and framework rejections.
#[derive(Clone, Default)]
pub enum ErrorWireFormat {
    /// Standard [`ErrorEnvelope`] (`error_code`, `message`, `correlation_id`, `tenant_id`, `retryable`).
    #[default]
    Canonical,
    /// Compact envelope (`{ "error": message, "code": error_code }`).
    ErrorField,
    /// Compact `error` envelope enriched with trace/context fields (`error`, `code`, `correlation_id`, `tenant_id`, `retryable`).
    ErrorFieldWithContext,
    /// Caller-provided formatter producing any JSON payload.
    Custom(CustomErrorFormatter),
}

impl fmt::Debug for ErrorWireFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Canonical => f.write_str("Canonical"),
            Self::ErrorField => f.write_str("ErrorField"),
            Self::ErrorFieldWithContext => f.write_str("ErrorFieldWithContext"),
            Self::Custom(_) => f.write_str("Custom(..)"),
        }
    }
}

/// Marker extension instructing [`context_middleware_with`] to preserve an explicit
/// error/status JSON body (for example, structured `/health` `503` readiness payloads).
#[derive(Clone, Copy, Debug)]
pub struct PreserveErrorBody;

/// Attaches [`PreserveErrorBody`] to a response so middleware passes its body through intact.
pub fn preserve_error_body(mut response: Response) -> Response {
    response.extensions_mut().insert(PreserveErrorBody);
    response
}

/// Request context extraction mode used by [`context_middleware_with`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ContextMode {
    /// Strict service-mesh mode: `x-tenant-id` header is mandatory.
    #[default]
    Strict,
    /// Gateway/public mode: falls back to `default_tenant` if `x-tenant-id` is absent and
    /// generates correlation/causation IDs automatically.
    Permissive { default_tenant: String },
    /// Brownfield non-intrusive mode: extracts or generates [`RequestContext`] softly
    /// without rejecting malformed headers (`400`) or altering existing error payloads.
    TracingOnly { default_tenant: String },
}

/// Configuration for [`context_middleware_with`].
#[derive(Clone, Debug)]
pub struct ContextConfig {
    pub mode: ContextMode,
    pub error_format: ErrorWireFormat,
    pub propagate_headers: bool,
    pub passthrough_json_errors: bool,
    pub passthrough_all_errors: bool,
}

impl Default for ContextConfig {
    fn default() -> Self {
        Self {
            mode: ContextMode::Strict,
            error_format: ErrorWireFormat::Canonical,
            propagate_headers: true,
            passthrough_json_errors: false,
            passthrough_all_errors: false,
        }
    }
}

impl ContextConfig {
    pub fn strict() -> Self {
        Self::default()
    }

    pub fn permissive(default_tenant: impl Into<String>) -> Self {
        Self {
            mode: ContextMode::Permissive {
                default_tenant: default_tenant.into(),
            },
            ..Self::default()
        }
    }

    /// Brownfield tracing-only configuration: attaches a [`RequestContext`] request extension
    /// softly without propagating response headers or rewriting any existing error responses.
    pub fn tracing_only(default_tenant: impl Into<String>) -> Self {
        Self {
            mode: ContextMode::TracingOnly {
                default_tenant: default_tenant.into(),
            },
            error_format: ErrorWireFormat::Canonical,
            propagate_headers: false,
            passthrough_json_errors: true,
            passthrough_all_errors: true,
        }
    }

    pub fn with_error_format(mut self, format: ErrorWireFormat) -> Self {
        self.error_format = format;
        self
    }

    pub fn with_propagate_headers(mut self, enabled: bool) -> Self {
        self.propagate_headers = enabled;
        self
    }

    /// When enabled, preserves non-`AppError` `4xx`/`5xx` JSON responses instead of wrapping
    /// them into the generic HTTP error envelope (useful for custom `/health` payloads).
    pub fn with_passthrough_json_errors(mut self, enabled: bool) -> Self {
        self.passthrough_json_errors = enabled;
        self
    }

    /// When enabled, passes all non-`AppError` `4xx`/`5xx` responses (including plain-text or
    /// Axum extractor rejections) through unmodified for brownfield HTTP compatibility.
    pub fn with_passthrough_all_errors(mut self, enabled: bool) -> Self {
        self.passthrough_all_errors = enabled;
        self
    }
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        let (status, code, message, retryable, retry_after) = self.parts();
        // Outside middleware there is no trusted request identity.
        let mut response = error_response_with(
            status,
            &code,
            message,
            None,
            retryable,
            retry_after,
            &ErrorWireFormat::Canonical,
        );
        response.extensions_mut().insert(self);
        response
    }
}

fn error_response_with(
    status: StatusCode,
    code: &str,
    message: String,
    context: Option<&RequestContext>,
    retryable: bool,
    retry_after: Option<u64>,
    format: &ErrorWireFormat,
) -> Response {
    let mut response = match format {
        ErrorWireFormat::Canonical => {
            let error = ErrorEnvelope {
                error_code: code.into(),
                message,
                correlation_id: context
                    .map(|c| c.correlation_id.clone())
                    .unwrap_or_default(),
                tenant_id: context.map(|c| c.tenant_id.clone()).unwrap_or_default(),
                retryable,
                details: None,
            };
            (status, Json(error)).into_response()
        }
        ErrorWireFormat::ErrorField => {
            let payload = json!({
                "error": message,
                "code": code,
            });
            (status, Json(payload)).into_response()
        }
        ErrorWireFormat::ErrorFieldWithContext => {
            let payload = json!({
                "error": message,
                "code": code,
                "correlation_id": context
                    .map(|c| c.correlation_id.as_str())
                    .unwrap_or(""),
                "tenant_id": context.map(|c| c.tenant_id.as_str()).unwrap_or(""),
                "retryable": retryable,
            });
            (status, Json(payload)).into_response()
        }
        ErrorWireFormat::Custom(formatter) => {
            let payload = formatter(status, code, &message, context, retryable);
            (status, Json(payload)).into_response()
        }
    };
    if let Some(secs) = retry_after {
        if let Ok(val) = HeaderValue::from_str(&secs.to_string()) {
            response.headers_mut().insert(RETRY_AFTER, val);
        }
    }
    response
}

fn header(headers: &HeaderMap, name: &'static str) -> Result<Option<String>, ValidationError> {
    let mut values = headers.get_all(name).iter();
    let value = values.next();
    if values.next().is_some() {
        return Err(ValidationError(format!("duplicate {name}")));
    }
    value
        .map(|v| {
            v.to_str()
                .map(str::to_owned)
                .map_err(|_| ValidationError(format!("invalid {name}")))
        })
        .transpose()
}

pub fn extract_context(headers: &HeaderMap) -> Result<RequestContext, ValidationError> {
    RequestContext::new(
        header(headers, "x-tenant-id")?
            .ok_or_else(|| ValidationError("x-tenant-id is required".into()))?,
        header(headers, "x-correlation-id")?.unwrap_or_else(|| Uuid::new_v4().to_string()),
        header(headers, "x-causation-id")?.unwrap_or_else(|| Uuid::new_v4().to_string()),
    )
}

pub fn propagate_context(
    headers: &mut HeaderMap,
    context: &RequestContext,
) -> Result<(), ValidationError> {
    context.validate()?;
    for (name, value) in [
        ("x-tenant-id", &context.tenant_id),
        ("x-correlation-id", &context.correlation_id),
        ("x-causation-id", &context.causation_id),
    ] {
        headers.insert(
            name,
            HeaderValue::from_str(value).map_err(|_| ValidationError(format!("invalid {name}")))?,
        );
    }
    Ok(())
}

pub async fn context_middleware(req: Request, next: Next) -> Response {
    context_middleware_with(State(ContextConfig::default()), req, next).await
}

pub async fn context_middleware_with(
    State(config): State<ContextConfig>,
    mut req: Request,
    next: Next,
) -> Response {
    let context_result = match &config.mode {
        ContextMode::Strict => extract_context(req.headers()),
        ContextMode::Permissive { default_tenant } => header(req.headers(), "x-tenant-id")
            .and_then(|maybe_tenant| {
                let tenant = maybe_tenant.unwrap_or_else(|| default_tenant.clone());
                let corr = header(req.headers(), "x-correlation-id")?
                    .unwrap_or_else(|| Uuid::new_v4().to_string());
                let caus = header(req.headers(), "x-causation-id")?
                    .unwrap_or_else(|| Uuid::new_v4().to_string());
                RequestContext::new(tenant, corr, caus)
            }),
        ContextMode::TracingOnly { default_tenant } => {
            let valid_part = |name: &'static str| -> Option<String> {
                header(req.headers(), name)
                    .ok()
                    .flatten()
                    .filter(|s| RequestContext::new(s, "c1", "c2").is_ok())
            };
            let tenant = valid_part("x-tenant-id")
                .or_else(|| {
                    RequestContext::root(default_tenant)
                        .ok()
                        .map(|c| c.tenant_id)
                })
                .unwrap_or_else(|| "default".to_string());
            let corr = valid_part("x-correlation-id").unwrap_or_else(|| Uuid::new_v4().to_string());
            let caus = valid_part("x-causation-id").unwrap_or_else(|| Uuid::new_v4().to_string());
            Ok(RequestContext::new(tenant, corr, caus).unwrap_or_else(|_| {
                RequestContext::new(
                    "default",
                    Uuid::new_v4().to_string(),
                    Uuid::new_v4().to_string(),
                )
                .expect("static 'default' RequestContext is always valid")
            }))
        }
    };

    let context = match context_result {
        Ok(context) => context,
        Err(error) => {
            return error_response_with(
                StatusCode::BAD_REQUEST,
                "INVALID_CONTEXT",
                error.to_string(),
                None,
                false,
                None,
                &config.error_format,
            )
        }
    };
    req.extensions_mut().insert(context.clone());
    let mut response = next.run(req).await;
    let final_context = response
        .extensions_mut()
        .remove::<RequestContext>()
        .unwrap_or(context);

    if let Some(error) = response.extensions_mut().remove::<AppError>() {
        let (status, code, message, retryable, retry_after) = error.parts();
        response = error_response_with(
            status,
            &code,
            message,
            Some(&final_context),
            retryable,
            retry_after,
            &config.error_format,
        );
    } else if response.status().is_client_error() || response.status().is_server_error() {
        let should_preserve = config.passthrough_all_errors
            || response
                .extensions_mut()
                .remove::<PreserveErrorBody>()
                .is_some()
            || (config.passthrough_json_errors
                && response
                    .headers()
                    .get(axum::http::header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|ct| ct.contains("application/json")));
        if !should_preserve {
            let status = response.status();
            // Extractor, routing and other framework rejections must use the wire contract too.
            let retryable = status == StatusCode::SERVICE_UNAVAILABLE
                || status == StatusCode::TOO_MANY_REQUESTS;
            response = error_response_with(
                status,
                status
                    .canonical_reason()
                    .unwrap_or("HTTP_ERROR")
                    .to_ascii_uppercase()
                    .replace(' ', "_")
                    .as_str(),
                status.canonical_reason().unwrap_or("HTTP error").into(),
                Some(&final_context),
                retryable,
                None,
                &config.error_format,
            );
        }
    }
    if config.propagate_headers {
        if let Err(error) = propagate_context(response.headers_mut(), &final_context) {
            return AppError::Internal(error.to_string()).into_response();
        }
    }
    response
}

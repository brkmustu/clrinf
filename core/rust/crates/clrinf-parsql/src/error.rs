#[cfg(feature = "http")]
use clrinf_adapters::AppError;
use clrinf_core::{crud::CrudError, outbox::OutboxError, replay::ReplayError};
use parsql_core::error::{DbErrorKind, ParsqlError};

fn is_unique_violation(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    lower.contains("unique constraint")
        || lower.contains("duplicate key")
        || lower.contains("23505")
}

#[cfg(feature = "http")]
fn is_unique_error(err: &ParsqlError) -> bool {
    match err {
        ParsqlError::Constraint { kind, .. } => {
            matches!(kind, DbErrorKind::UniqueViolation | DbErrorKind::Conflict)
        }
        ParsqlError::Conflict(_) => true,
        ParsqlError::Database(msg) => is_unique_violation(msg),
        _ => false,
    }
}

#[cfg(feature = "http")]
fn is_validation_error(err: &ParsqlError) -> bool {
    match err {
        ParsqlError::Constraint { kind, .. } => matches!(
            kind,
            DbErrorKind::ForeignKeyViolation
                | DbErrorKind::NotNullViolation
                | DbErrorKind::CheckViolation
        ),
        ParsqlError::Serialization(_)
        | ParsqlError::InvalidQuery(_)
        | ParsqlError::InvalidIdentifier(_)
        | ParsqlError::InvalidOrderBy { .. } => true,
        _ => false,
    }
}

#[cfg(feature = "http")]
fn is_unavailable_error(err: &ParsqlError) -> bool {
    match err {
        ParsqlError::ConnectionPool(_) => true,
        ParsqlError::Constraint { kind, .. } => {
            matches!(kind, DbErrorKind::Busy | DbErrorKind::SerializationFailure)
        }
        _ => false,
    }
}

/// Converts a [`ParsqlError`] into a safe, non-leaking HTTP [`AppError`] while logging
/// internal database diagnostics with `tracing::error!`.
#[cfg(feature = "http")]
pub fn parsql_to_app_error(err: ParsqlError) -> AppError {
    if matches!(err, ParsqlError::NotFound) {
        return AppError::NotFound("Requested record was not found".into());
    }
    if is_unique_error(&err) {
        tracing::warn!(error = %err, "parsql conflict");
        return AppError::Conflict("Resource conflict".into());
    }
    if is_validation_error(&err) {
        tracing::debug!(error = %err, "parsql validation failure");
        return AppError::BadRequest("Invalid request parameters".into());
    }
    if is_unavailable_error(&err) {
        tracing::error!(error = %err, "parsql backend unavailable");
        return AppError::Unavailable("Database temporarily unavailable".into());
    }
    tracing::error!(error = %err, "parsql operation failed");
    AppError::Internal("Database operation failed".into())
}

/// Converts a [`ParsqlError`] into an HTTP [`AppError`] including raw database details
/// (intended only for opt-in development/internal diagnostics).
#[cfg(feature = "http")]
pub fn parsql_to_app_error_detailed(err: ParsqlError) -> AppError {
    match err {
        ParsqlError::NotFound => AppError::NotFound("Requested record was not found".into()),
        ParsqlError::Conflict(msg) => AppError::Conflict(msg),
        ParsqlError::Constraint { kind, message, .. } => match kind {
            DbErrorKind::UniqueViolation | DbErrorKind::Conflict => AppError::Conflict(message),
            DbErrorKind::ForeignKeyViolation
            | DbErrorKind::NotNullViolation
            | DbErrorKind::CheckViolation => AppError::BadRequest(message),
            DbErrorKind::SerializationFailure | DbErrorKind::Busy => AppError::Unavailable(message),
            DbErrorKind::Other => AppError::Internal(message),
        },
        ParsqlError::Serialization(msg)
        | ParsqlError::InvalidQuery(msg)
        | ParsqlError::InvalidIdentifier(msg) => AppError::BadRequest(msg),
        ParsqlError::InvalidOrderBy { column } => {
            AppError::BadRequest(format!("Invalid sort column '{column}'"))
        }
        ParsqlError::ConnectionPool(msg) => AppError::Unavailable(msg),
        ParsqlError::Database(ref msg) if is_unique_violation(msg) => {
            AppError::Conflict(msg.clone())
        }
        other => AppError::Internal(other.to_string()),
    }
}

/// Converts a [`ParsqlError`] into a [`CrudError`].
pub fn parsql_to_crud_error(err: ParsqlError) -> CrudError {
    match err {
        ParsqlError::NotFound => CrudError::NotFound("Requested record was not found".into()),
        ParsqlError::Conflict(msg) => CrudError::Conflict(msg),
        ParsqlError::Constraint { kind, message, .. } => match kind {
            DbErrorKind::UniqueViolation | DbErrorKind::Conflict => CrudError::Conflict(message),
            DbErrorKind::ForeignKeyViolation
            | DbErrorKind::NotNullViolation
            | DbErrorKind::CheckViolation => CrudError::Validation(message),
            DbErrorKind::SerializationFailure | DbErrorKind::Busy | DbErrorKind::Other => {
                CrudError::Storage(message)
            }
        },
        ParsqlError::Serialization(msg)
        | ParsqlError::InvalidQuery(msg)
        | ParsqlError::InvalidIdentifier(msg) => CrudError::Validation(msg),
        ParsqlError::InvalidOrderBy { column } => {
            CrudError::Validation(format!("Invalid sort column '{column}'"))
        }
        ParsqlError::Database(ref msg) if is_unique_violation(msg) => {
            CrudError::Conflict(msg.clone())
        }
        other => CrudError::Storage(other.to_string()),
    }
}

/// Converts a [`ParsqlError`] into a structured [`OutboxError::Database`] preserving
/// driver SQLSTATE codes and retryability semantics.
pub fn parsql_to_outbox_error(err: ParsqlError) -> OutboxError {
    let sqlstate = err.sqlstate().map(str::to_owned);
    let retryable = err.is_retryable() || matches!(err, ParsqlError::ConnectionPool(_));
    OutboxError::Database {
        message: err.to_string(),
        sqlstate,
        retryable,
    }
}

#[cfg(feature = "postgres")]
pub(crate) fn pg_pool_to_outbox_error(err: impl std::fmt::Display) -> OutboxError {
    OutboxError::Database {
        message: format!("PostgreSQL pool error: {err}"),
        sqlstate: None,
        retryable: true,
    }
}

#[cfg(feature = "postgres")]
pub(crate) fn pg_to_outbox_error(err: tokio_postgres::Error) -> OutboxError {
    if let Some(db) = err.as_db_error() {
        let code = db.code().code().to_string();
        let parsed = ParsqlError::from_pg_sqlstate(&code, db.constraint(), err.to_string());
        OutboxError::Database {
            message: err.to_string(),
            sqlstate: Some(code),
            retryable: parsed.is_retryable(),
        }
    } else {
        OutboxError::Database {
            message: err.to_string(),
            sqlstate: None,
            retryable: true,
        }
    }
}

#[cfg(feature = "sqlite")]
pub(crate) fn sqlite_to_outbox_error(err: rusqlite::Error) -> OutboxError {
    match &err {
        rusqlite::Error::SqliteFailure(ffi_err, _) => OutboxError::Database {
            message: err.to_string(),
            sqlstate: Some(ffi_err.extended_code.to_string()),
            retryable: matches!(
                ffi_err.code,
                rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked
            ),
        },
        _ => OutboxError::Database {
            message: err.to_string(),
            sqlstate: None,
            retryable: false,
        },
    }
}

/// Lossless conversion from [`ReplayError`] into [`ParsqlError`], preserving SQLSTATE codes,
/// constraint kinds, and retryable/pool availability semantics instead of flattening to strings.
pub fn replay_to_parsql_error(err: ReplayError) -> ParsqlError {
    match err {
        ReplayError::Unavailable(msg) => ParsqlError::ConnectionPool(msg),
        ReplayError::Database {
            message,
            sqlstate,
            retryable,
        } => match sqlstate.as_deref() {
            Some("23505" | "1555" | "2067") => ParsqlError::Constraint {
                kind: DbErrorKind::UniqueViolation,
                sqlstate,
                constraint: None,
                message,
            },
            Some("40001" | "40P01") => ParsqlError::Constraint {
                kind: DbErrorKind::SerializationFailure,
                sqlstate,
                constraint: None,
                message,
            },
            Some("55P03" | "5" | "6") => ParsqlError::Constraint {
                kind: DbErrorKind::Busy,
                sqlstate,
                constraint: None,
                message,
            },
            _ if retryable => ParsqlError::ConnectionPool(message),
            _ => ParsqlError::Database(message),
        },
        ReplayError::Other(msg) => ParsqlError::Database(msg),
    }
}

/// Converts a [`ReplayError`] cleanly into an [`AppError`] without leaking raw SQL internals.
#[cfg(feature = "http")]
pub fn replay_to_app_error(err: ReplayError) -> AppError {
    parsql_to_app_error(replay_to_parsql_error(err))
}

/// Extension helpers for `ReplayResult<T>` to preserve structured error semantics into [`ParsqlError`]
/// and [`AppError`].
pub trait ReplayResultExt<T> {
    fn into_parsql_error(self) -> Result<T, ParsqlError>;
    #[cfg(feature = "http")]
    fn into_app_error(self) -> Result<T, AppError>;
}

impl<T> ReplayResultExt<T> for Result<T, ReplayError> {
    fn into_parsql_error(self) -> Result<T, ParsqlError> {
        self.map_err(replay_to_parsql_error)
    }

    #[cfg(feature = "http")]
    fn into_app_error(self) -> Result<T, AppError> {
        self.map_err(replay_to_app_error)
    }
}

#[cfg(feature = "http")]
#[derive(Default)]
struct ErrorOverrides {
    conflict: Option<(String, String)>,
    not_found: Option<(String, String)>,
    validation: Option<(String, String)>,
    unavailable: Option<(String, String)>,
}

#[cfg(feature = "http")]
impl ErrorOverrides {
    fn apply(self, err: ParsqlError) -> AppError {
        if matches!(err, ParsqlError::NotFound)
            && let Some((code, msg)) = self.not_found
        {
            return AppError::not_found_code(code, msg);
        }
        if is_unique_error(&err)
            && let Some((code, msg)) = self.conflict
        {
            tracing::warn!(error = %err, code = %code, "parsql conflict");
            return AppError::conflict_code(code, msg);
        }
        if is_validation_error(&err)
            && let Some((code, msg)) = self.validation
        {
            tracing::debug!(error = %err, code = %code, "parsql validation failure");
            return AppError::bad_request_code(code, msg);
        }
        if (matches!(
            err,
            ParsqlError::ConnectionPool(_)
                | ParsqlError::Transaction(_)
                | ParsqlError::Database(_)
                | ParsqlError::Other(_)
        ) || is_unavailable_error(&err))
            && let Some((code, msg)) = self.unavailable
        {
            tracing::error!(error = %err, code = %code, "parsql database unavailable");
            return AppError::unavailable_code(code, msg);
        }
        parsql_to_app_error(err)
    }
}

/// Value-based fluent builder for converting a [`ParsqlError`] into a domain-coded [`AppError`].
#[cfg(feature = "http")]
pub struct ParsqlErrorBuilder {
    err: ParsqlError,
    overrides: ErrorOverrides,
}

#[cfg(feature = "http")]
impl ParsqlErrorBuilder {
    pub fn new(err: ParsqlError) -> Self {
        Self {
            err,
            overrides: ErrorOverrides::default(),
        }
    }

    pub fn unique_conflict(mut self, code: impl Into<String>, message: impl Into<String>) -> Self {
        self.overrides.conflict = Some((code.into(), message.into()));
        self
    }

    pub fn not_found(mut self, code: impl Into<String>, message: impl Into<String>) -> Self {
        self.overrides.not_found = Some((code.into(), message.into()));
        self
    }

    pub fn validation(mut self, code: impl Into<String>, message: impl Into<String>) -> Self {
        self.overrides.validation = Some((code.into(), message.into()));
        self
    }

    pub fn unavailable(mut self, code: impl Into<String>, message: impl Into<String>) -> Self {
        self.overrides.unavailable = Some((code.into(), message.into()));
        self
    }

    pub fn build(self) -> AppError {
        self.overrides.apply(self.err)
    }

    pub fn into_app_error(self) -> AppError {
        self.build()
    }
}

/// Fluent mapper for turning `Result<T, ParsqlError>` into domain-coded HTTP [`AppError`]
/// without repeating `map_db_err` helpers in every service.
#[cfg(feature = "http")]
pub struct ParsqlErrorMapper<T> {
    result: Result<T, ParsqlError>,
    overrides: ErrorOverrides,
}

#[cfg(feature = "http")]
impl<T> ParsqlErrorMapper<T> {
    pub fn new(result: Result<T, ParsqlError>) -> Self {
        Self {
            result,
            overrides: ErrorOverrides::default(),
        }
    }

    pub fn unique_conflict(mut self, code: impl Into<String>, message: impl Into<String>) -> Self {
        self.overrides.conflict = Some((code.into(), message.into()));
        self
    }

    pub fn not_found(mut self, code: impl Into<String>, message: impl Into<String>) -> Self {
        self.overrides.not_found = Some((code.into(), message.into()));
        self
    }

    pub fn validation(mut self, code: impl Into<String>, message: impl Into<String>) -> Self {
        self.overrides.validation = Some((code.into(), message.into()));
        self
    }

    pub fn unavailable(mut self, code: impl Into<String>, message: impl Into<String>) -> Self {
        self.overrides.unavailable = Some((code.into(), message.into()));
        self
    }

    pub fn into_app_error(self) -> Result<T, AppError> {
        let overrides = self.overrides;
        self.result.map_err(|err| overrides.apply(err))
    }
}

/// Value-level extension trait for mapping [`ParsqlError`] directly into `clrinf` errors.
pub trait ParsqlErrorExt {
    #[cfg(feature = "http")]
    fn into_app_error(self) -> AppError;
    #[cfg(feature = "http")]
    fn into_app_error_detailed(self) -> AppError;
    fn into_crud_error(self) -> CrudError;
    #[cfg(feature = "http")]
    fn into_app_error_builder(self) -> ParsqlErrorBuilder;
}

impl ParsqlErrorExt for ParsqlError {
    #[cfg(feature = "http")]
    fn into_app_error(self) -> AppError {
        parsql_to_app_error(self)
    }

    #[cfg(feature = "http")]
    fn into_app_error_detailed(self) -> AppError {
        parsql_to_app_error_detailed(self)
    }

    fn into_crud_error(self) -> CrudError {
        parsql_to_crud_error(self)
    }

    #[cfg(feature = "http")]
    fn into_app_error_builder(self) -> ParsqlErrorBuilder {
        ParsqlErrorBuilder::new(self)
    }
}

/// Extension trait for mapping `parsql_core::error::ParsqlResult<T>` directly into `clrinf` errors.
pub trait ParsqlResultExt<T> {
    #[cfg(feature = "http")]
    fn into_app_error(self) -> Result<T, AppError>;
    #[cfg(feature = "http")]
    fn into_app_error_detailed(self) -> Result<T, AppError>;
    fn into_crud_error(self) -> Result<T, CrudError>;
    #[cfg(feature = "http")]
    fn map_parsql_err(self) -> ParsqlErrorMapper<T>;
}

impl<T> ParsqlResultExt<T> for Result<T, ParsqlError> {
    #[cfg(feature = "http")]
    fn into_app_error(self) -> Result<T, AppError> {
        self.map_err(parsql_to_app_error)
    }

    #[cfg(feature = "http")]
    fn into_app_error_detailed(self) -> Result<T, AppError> {
        self.map_err(parsql_to_app_error_detailed)
    }

    fn into_crud_error(self) -> Result<T, CrudError> {
        self.map_err(parsql_to_crud_error)
    }

    #[cfg(feature = "http")]
    fn map_parsql_err(self) -> ParsqlErrorMapper<T> {
        ParsqlErrorMapper::new(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lossless_replay_error_preserves_sqlstate_and_retryability() {
        let ser_err = ReplayError::database("deadlock", Some("40001".into()), true);
        let mapped = Err::<(), _>(ser_err).into_parsql_error().unwrap_err();
        assert!(matches!(
            mapped,
            ParsqlError::Constraint {
                kind: DbErrorKind::SerializationFailure,
                ..
            }
        ));

        let uniq = ReplayError::database("dup key", Some("23505".into()), false);
        assert!(matches!(
            replay_to_parsql_error(uniq),
            ParsqlError::Constraint {
                kind: DbErrorKind::UniqueViolation,
                ..
            }
        ));

        let unavail = ReplayError::Unavailable("pool exhausted".into());
        assert!(matches!(
            replay_to_parsql_error(unavail),
            ParsqlError::ConnectionPool(_)
        ));
    }

    #[test]
    fn parsql_to_outbox_error_preserves_sqlstate_and_retryability() {
        let deadlock = ParsqlError::from_pg_sqlstate("40001", None, "serialization failure");
        let mapped_deadlock = parsql_to_outbox_error(deadlock);
        assert!(mapped_deadlock.is_retryable());
        assert_eq!(mapped_deadlock.sqlstate(), Some("40001"));
        assert!(matches!(
            mapped_deadlock,
            OutboxError::Database {
                retryable: true,
                ..
            }
        ));

        let fk = ParsqlError::from_pg_sqlstate("23503", Some("fk_tenant"), "fk violation");
        let mapped_fk = parsql_to_outbox_error(fk);
        assert!(!mapped_fk.is_retryable());
        assert_eq!(mapped_fk.sqlstate(), Some("23503"));

        let pool_err = parsql_to_outbox_error(ParsqlError::ConnectionPool("timed out".into()));
        assert!(pool_err.is_retryable());
        assert_eq!(pool_err.sqlstate(), None);
    }

    #[cfg(feature = "http")]
    #[tokio::test]
    async fn safe_app_error_hides_raw_sql_details_and_mapper_overrides_work() {
        use axum::{body::to_bytes, http::StatusCode, response::IntoResponse};
        use serde_json::Value;

        let leaked_attempt = parsql_to_app_error(ParsqlError::Database(
            "UNIQUE constraint failed: secret_devices.device_hash".into(),
        ))
        .into_response();
        assert_eq!(leaked_attempt.status(), StatusCode::CONFLICT);
        let body: Value =
            serde_json::from_slice(&to_bytes(leaked_attempt.into_body(), 4096).await.unwrap())
                .unwrap();
        assert_eq!(body["message"], "Resource conflict");
        assert!(!body["message"].as_str().unwrap().contains("secret_devices"));

        let detailed = parsql_to_app_error_detailed(ParsqlError::Database(
            "UNIQUE constraint failed: users.email".into(),
        ))
        .into_response();
        assert_eq!(detailed.status(), StatusCode::CONFLICT);
        let d_body: Value =
            serde_json::from_slice(&to_bytes(detailed.into_body(), 4096).await.unwrap()).unwrap();
        assert!(d_body["message"].as_str().unwrap().contains("users.email"));

        let mapped: Result<(), AppError> = Err::<(), ParsqlError>(ParsqlError::Constraint {
            kind: DbErrorKind::UniqueViolation,
            sqlstate: Some("23505".into()),
            constraint: Some("devices_pkey".into()),
            message: "duplicate key on devices".into(),
        })
        .map_parsql_err()
        .unique_conflict("DEVICE_EXISTS", "Device already registered")
        .unavailable("DB_DOWN", "Database unavailable")
        .into_app_error();
        let resp = mapped.unwrap_err().into_response();
        assert_eq!(resp.status(), StatusCode::CONFLICT);
        let m_body: Value =
            serde_json::from_slice(&to_bytes(resp.into_body(), 4096).await.unwrap()).unwrap();
        assert_eq!(m_body["error_code"], "DEVICE_EXISTS");
        assert_eq!(m_body["message"], "Device already registered");

        let pool_mapped: Result<(), AppError> =
            Err::<(), ParsqlError>(ParsqlError::ConnectionPool("dial tcp timeout".into()))
                .map_parsql_err()
                .unavailable("DB_DOWN", "Storage offline")
                .into_app_error();
        let p_resp = pool_mapped.unwrap_err().into_response();
        assert_eq!(p_resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        let p_body: Value =
            serde_json::from_slice(&to_bytes(p_resp.into_body(), 4096).await.unwrap()).unwrap();
        assert_eq!(p_body["error_code"], "DB_DOWN");
        assert_eq!(p_body["retryable"], true);

        let direct_err = ParsqlError::NotFound
            .into_app_error_builder()
            .not_found("VAULT_MISSING", "Vault was not found")
            .build();
        assert_eq!(direct_err.status(), StatusCode::NOT_FOUND);
        let d_resp = direct_err.into_response();
        let dir_body: Value =
            serde_json::from_slice(&to_bytes(d_resp.into_body(), 4096).await.unwrap()).unwrap();
        assert_eq!(dir_body["error_code"], "VAULT_MISSING");
        assert_eq!(dir_body["message"], "Vault was not found");

        let replay_app = Err::<(), _>(ReplayError::Unavailable("down".into()))
            .into_app_error()
            .unwrap_err();
        assert_eq!(replay_app.status(), StatusCode::SERVICE_UNAVAILABLE);
    }
}

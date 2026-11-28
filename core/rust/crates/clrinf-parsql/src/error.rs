use clrinf_adapters::AppError;
use clrinf_core::crud::CrudError;
use parsql_core::error::{DbErrorKind, ParsqlError};

fn is_unique_violation(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    lower.contains("unique constraint")
        || lower.contains("duplicate key")
        || lower.contains("23505")
}

/// Converts a [`ParsqlError`] into a canonical HTTP [`AppError`].
pub fn parsql_to_app_error(err: ParsqlError) -> AppError {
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

/// Extension trait for mapping `parsql_core::error::ParsqlResult<T>` directly into `clrinf` errors.
pub trait ParsqlResultExt<T> {
    fn into_app_error(self) -> Result<T, AppError>;
    fn into_crud_error(self) -> Result<T, CrudError>;
}

impl<T> ParsqlResultExt<T> for Result<T, ParsqlError> {
    fn into_app_error(self) -> Result<T, AppError> {
        self.map_err(parsql_to_app_error)
    }

    fn into_crud_error(self) -> Result<T, CrudError> {
        self.map_err(parsql_to_crud_error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{http::StatusCode, response::IntoResponse};

    #[test]
    fn maps_parsql_errors_consistently() {
        let nf = parsql_to_app_error(ParsqlError::NotFound).into_response();
        assert_eq!(nf.status(), StatusCode::NOT_FOUND);

        let conflict = parsql_to_app_error(ParsqlError::Database(
            "UNIQUE constraint failed: users.email".into(),
        ))
        .into_response();
        assert_eq!(conflict.status(), StatusCode::CONFLICT);

        let structured_unique = parsql_to_app_error(ParsqlError::Constraint {
            kind: DbErrorKind::UniqueViolation,
            sqlstate: Some("23505".into()),
            constraint: Some("users_email_key".into()),
            message: "duplicate key".into(),
        })
        .into_response();
        assert_eq!(structured_unique.status(), StatusCode::CONFLICT);

        let busy = parsql_to_app_error(ParsqlError::Constraint {
            kind: DbErrorKind::Busy,
            sqlstate: Some("55P03".into()),
            constraint: None,
            message: "lock timeout".into(),
        })
        .into_response();
        assert_eq!(busy.status(), StatusCode::SERVICE_UNAVAILABLE);

        let cas = parsql_to_crud_error(ParsqlError::Conflict("stale version".into()));
        assert!(matches!(cas, CrudError::Conflict(_)));

        let ser = parsql_to_crud_error(ParsqlError::Serialization("bad json".into()));
        assert!(matches!(ser, CrudError::Validation(_)));

        let pool =
            parsql_to_app_error(ParsqlError::ConnectionPool("timeout".into())).into_response();
        assert_eq!(pool.status(), StatusCode::SERVICE_UNAVAILABLE);

        let bad_sort = parsql_to_crud_error(ParsqlError::InvalidOrderBy {
            column: "secret".into(),
        });
        assert!(matches!(bad_sort, CrudError::Validation(_)));
    }
}

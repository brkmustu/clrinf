// @clrinf:generated — Outbox abstraction for the clrinf Rust runtime.
//
// Provides a transactional outbox pattern trait matching the TypeScript
// OutboxStore/dispatchOutbox contract. Guarantees reliable event publishing.

use std::future::Future;
use std::pin::Pin;

/// Result type for outbox operations.
pub type OutboxResult<T> = Result<T, OutboxError>;

/// Errors from outbox operations.
#[derive(Debug, thiserror::Error)]
pub enum OutboxError {
    #[error("duplicate event: {0}")]
    Duplicate(String),
    #[error("outbox database error: {message}")]
    Database {
        message: String,
        sqlstate: Option<String>,
        retryable: bool,
    },
    #[error("outbox error: {0}")]
    Other(String),
}

impl OutboxError {
    /// Constructs a structured database error preserving SQLSTATE and retryability.
    pub fn database(message: impl Into<String>, sqlstate: Option<String>, retryable: bool) -> Self {
        Self::Database {
            message: message.into(),
            sqlstate,
            retryable,
        }
    }

    /// Returns the backend SQLSTATE or driver error code, if available.
    pub fn sqlstate(&self) -> Option<&str> {
        match self {
            Self::Database { sqlstate, .. } => sqlstate.as_deref(),
            Self::Duplicate(_) | Self::Other(_) => None,
        }
    }

    /// Returns `true` if retrying the outbox operation may succeed.
    pub fn is_retryable(&self) -> bool {
        match self {
            Self::Database { retryable, .. } => *retryable,
            Self::Duplicate(_) | Self::Other(_) => false,
        }
    }
}

/// A claimed outbox delivery to be published.
#[derive(Debug, Clone)]
pub struct OutboxDelivery {
    pub event: serde_json::Value,
    pub token: String,
}

/// Outbox store trait for reliable event publishing.
pub trait OutboxStore: Send + Sync + 'static {
    /// Append an event to the outbox.
    fn append(
        &self,
        event: serde_json::Value,
    ) -> Pin<Box<dyn Future<Output = OutboxResult<()>> + Send + '_>>;

    /// Claim up to `limit` pending events for delivery.
    fn claim(
        &self,
        limit: usize,
        lease_ms: u64,
    ) -> Pin<Box<dyn Future<Output = OutboxResult<Vec<OutboxDelivery>>> + Send + '_>>;

    /// Acknowledge successful delivery.
    fn acknowledge(
        &self,
        tenant_id: &str,
        event_id: &str,
        token: &str,
    ) -> Pin<Box<dyn Future<Output = OutboxResult<()>> + Send + '_>>;

    /// Return an event to the outbox after a failed delivery attempt.
    fn retry(
        &self,
        tenant_id: &str,
        event_id: &str,
        token: &str,
        delay_ms: u64,
    ) -> Pin<Box<dyn Future<Output = OutboxResult<()>> + Send + '_>>;

    /// Move an event to dead-letter state after a permanent failure or exhausted retries.
    ///
    /// Defaults to [`Self::acknowledge`] for backwards compatibility with existing stores.
    fn dead_letter(
        &self,
        tenant_id: &str,
        event_id: &str,
        token: &str,
        _reason: &str,
    ) -> Pin<Box<dyn Future<Output = OutboxResult<()>> + Send + '_>> {
        self.acknowledge(tenant_id, event_id, token)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outbox_error_exposes_sqlstate_and_retryable() {
        let retryable_err = OutboxError::database("deadlock", Some("40001".into()), true);
        assert!(retryable_err.is_retryable());
        assert_eq!(retryable_err.sqlstate(), Some("40001"));

        let perm_err = OutboxError::database("fk violation", Some("23503".into()), false);
        assert!(!perm_err.is_retryable());
        assert_eq!(perm_err.sqlstate(), Some("23503"));

        assert!(!OutboxError::Duplicate("e1".into()).is_retryable());
        assert_eq!(OutboxError::Duplicate("e1".into()).sqlstate(), None);
        assert!(!OutboxError::Other("misc".into()).is_retryable());
        assert_eq!(OutboxError::Other("misc".into()).sqlstate(), None);
    }
}

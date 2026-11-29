use std::future::Future;
use std::pin::Pin;

/// Result type for replay-guard and revocation checks.
pub type ReplayResult<T> = Result<T, ReplayError>;

/// Errors from replay protection or revocation persistence stores.
#[derive(Debug, thiserror::Error)]
pub enum ReplayError {
    #[error("replay store unavailable: {0}")]
    Unavailable(String),
    #[error("replay store database error: {message}")]
    Database {
        message: String,
        sqlstate: Option<String>,
        retryable: bool,
    },
    #[error("replay store error: {0}")]
    Other(String),
}

impl ReplayError {
    pub fn database(message: impl Into<String>, sqlstate: Option<String>, retryable: bool) -> Self {
        Self::Database {
            message: message.into(),
            sqlstate,
            retryable,
        }
    }

    pub fn sqlstate(&self) -> Option<&str> {
        match self {
            Self::Database { sqlstate, .. } => sqlstate.as_deref(),
            Self::Unavailable(_) | Self::Other(_) => None,
        }
    }

    pub fn is_retryable(&self) -> bool {
        match self {
            Self::Unavailable(_) => true,
            Self::Database { retryable, .. } => *retryable,
            Self::Other(_) => false,
        }
    }
}

/// Lightweight TTL-based replay guard and revocation list abstraction (suitable for JWT
/// revocations, one-time nonces, and deduplicated transfer IDs without caching full payloads).
pub trait ReplayGuard: Send + Sync + 'static {
    /// Atomically marks `(scope, key)` as seen for `ttl_ms` milliseconds.
    /// Returns `Ok(true)` if newly claimed, or `Ok(false)` if an unexpired entry already exists.
    fn claim_once(
        &self,
        scope: &str,
        key: &str,
        ttl_ms: u64,
    ) -> Pin<Box<dyn Future<Output = ReplayResult<bool>> + Send + '_>>;

    /// Persists a revocation marker for `(scope, key)` valid until `expires_at_ms` (Unix ms).
    fn revoke(
        &self,
        scope: &str,
        key: &str,
        expires_at_ms: i64,
    ) -> Pin<Box<dyn Future<Output = ReplayResult<()>> + Send + '_>>;

    /// Returns `Ok(true)` when `(scope, key)` has an active (unexpired) entry.
    fn is_revoked(
        &self,
        scope: &str,
        key: &str,
    ) -> Pin<Box<dyn Future<Output = ReplayResult<bool>> + Send + '_>>;

    /// Deletes all expired records and returns the count removed.
    fn purge_expired(&self) -> Pin<Box<dyn Future<Output = ReplayResult<u64>> + Send + '_>>;
}

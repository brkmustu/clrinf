// @clrinf:generated — Authentication abstraction for the clrinf Rust runtime.
//
// Provides JWT token creation/verification traits. The default implementation
// uses the `jsonwebtoken` crate but callers depend only on this trait.

use serde::{Deserialize, Serialize};
use std::future::Future;
use std::pin::Pin;

/// Result type for auth operations.
pub type AuthResult<T> = Result<T, AuthError>;

/// Errors that can occur during authentication.
#[derive(Debug, thiserror::Error)]
pub enum AuthError {
    #[error("invalid token: {0}")]
    InvalidToken(String),
    #[error("token expired")]
    TokenExpired,
    #[error("session revoked")]
    SessionRevoked,
    #[error("forbidden: {0}")]
    Forbidden(String),
    #[error("missing credentials")]
    MissingCredentials,
    #[error("auth error: {0}")]
    Other(String),
}

/// Standard JWT claims carried through the pipeline.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Claims {
    pub sub: String,
    pub tenant_id: String,
    pub roles: Vec<String>,
    pub exp: u64,
    pub iat: u64,
}

/// Token service trait for creating and verifying authentication tokens.
pub trait TokenService: Send + Sync + 'static {
    /// Create a signed token for the given claims.
    fn create_token(
        &self,
        claims: &Claims,
    ) -> Pin<Box<dyn Future<Output = AuthResult<String>> + Send + '_>>;

    /// Verify and decode a token, returning the embedded claims.
    fn verify_token(
        &self,
        token: &str,
    ) -> Pin<Box<dyn Future<Output = AuthResult<Claims>> + Send + '_>>;
}

/// Metadata extracted from any custom claims type so generic auth middleware can enrich
/// [`crate::RequestContext`] or check token revocation without prescribing a fixed claim schema.
pub trait ClaimsContext {
    fn tenant_id(&self) -> Option<&str> {
        None
    }

    fn token_id(&self) -> Option<&str> {
        None
    }
}

impl ClaimsContext for Claims {
    fn tenant_id(&self) -> Option<&str> {
        if self.tenant_id.is_empty() {
            None
        } else {
            Some(&self.tenant_id)
        }
    }
}

/// Generic token verification service supporting arbitrary application claim structs.
pub trait TypedTokenService<C: Send + Sync + 'static>: Send + Sync + 'static {
    fn verify_claims(
        &self,
        token: &str,
    ) -> Pin<Box<dyn Future<Output = AuthResult<C>> + Send + '_>>;
}

impl<T: TokenService> TypedTokenService<Claims> for T {
    fn verify_claims(
        &self,
        token: &str,
    ) -> Pin<Box<dyn Future<Output = AuthResult<Claims>> + Send + '_>> {
        self.verify_token(token)
    }
}

/// Optional asynchronous check verifying whether a verified token ID (for example, `jti`)
/// has been revoked before accepting a request.
pub trait RevocationChecker: Send + Sync + 'static {
    fn is_revoked(
        &self,
        token_id: &str,
    ) -> Pin<Box<dyn Future<Output = AuthResult<bool>> + Send + '_>>;
}

/// Stateful asynchronous session check executed after cryptographic token verification (for
/// example verifying JTI revocation, device trust, or session binding before issuing a
/// [`clrinf_adapters::VerifiedSession`]).
pub trait SessionValidator<C: Send + Sync + 'static>: Send + Sync + 'static {
    fn validate_session(
        &self,
        claims: &C,
    ) -> Pin<Box<dyn Future<Output = AuthResult<()>> + Send + '_>>;
}

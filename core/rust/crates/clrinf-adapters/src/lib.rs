pub mod crud;
pub mod health;
pub mod http;
pub mod idempotency;
#[cfg(feature = "jwt-ed25519")]
pub mod jwt_ed25519;
#[cfg(feature = "jwt-ed25519-rust-crypto")]
pub mod jwt_ed25519_pure;
#[cfg(feature = "jwt-hs256-rust-crypto")]
pub mod jwt_hs256_pure;
pub mod limits;
pub mod memory;
pub mod outbox_relay;
#[cfg(feature = "postgres")]
pub mod postgres_crud;
#[cfg(feature = "postgres")]
pub mod postgres_idempotency;
#[cfg(feature = "postgres")]
pub mod postgres_outbox;
pub mod runtime;
pub mod security;
#[cfg(feature = "sqlite")]
pub mod sqlite_crud;
#[cfg(feature = "sqlite")]
pub mod sqlite_idempotency;
#[cfg(feature = "sqlite")]
pub mod sqlite_outbox;

pub use crud::{CrudRouterBuilder, CrudState, InMemoryCrudStore, crud_router};
pub use health::{HealthSummary, health_router, health_router_at};
pub use http::{
    AppError, ContextConfig, ContextMode, CustomErrorFormatter, ErrorWireFormat, PreserveErrorBody,
    context_middleware, context_middleware_with, preserve_error_body, propagate_context,
};
pub use idempotency::{IdempotencyConfig, idempotency_middleware};
#[cfg(feature = "jwt-ed25519")]
pub use jwt_ed25519::Ed25519TokenService;
#[cfg(all(feature = "jwt-ed25519-rust-crypto", not(feature = "jwt-ed25519")))]
pub use jwt_ed25519_pure::PureEd25519TokenService as Ed25519TokenService;
#[cfg(feature = "jwt-ed25519-rust-crypto")]
pub use jwt_ed25519_pure::PureEd25519TokenService;
#[cfg(feature = "jwt-hs256-rust-crypto")]
pub use jwt_hs256_pure::PureHs256TokenService;
pub use limits::{ConcurrencyGuard, KeyedConnectionLimiter, KeyedConnectionPermit};
pub use memory::MemoryWorkflowStore;
pub use outbox_relay::{
    OutboxPublishError, OutboxPublisher, OutboxRelay, OutboxRelayConfig, RelayBatchStats,
};
#[cfg(feature = "postgres")]
pub use postgres_crud::PostgresCrudStore;
#[cfg(feature = "postgres")]
pub use postgres_idempotency::PostgresIdempotencyStore;
#[cfg(feature = "postgres")]
pub use postgres_outbox::PostgresOutboxStore;
pub use runtime::{ServiceBuilder, graceful_shutdown_signal};
#[cfg(feature = "signed-token")]
pub use security::SignedPayloadToken;
pub use security::{
    AuthConfig, Authenticated, BoundedNonceCache, CidrAllowlist, EMPTY_SHA256_HEX,
    MissingOriginPolicy, OptionalAuthenticated, OptionalVerifiedSession, OriginAllowlist, SameSite,
    SessionCookieBuilder, TypedAuthConfig, VerifiedSession, apply_no_store_headers,
    auth_middleware, constant_time_eq, extract_bearer_or_cookie, extract_bearer_token,
    extract_cookie_token, extract_header_token, extract_query_param, extract_strict_bearer_token,
    is_valid_sha256_hex, no_store_middleware, normalize_ip, normalize_ip_str,
    optional_typed_auth_middleware, origin_allowlist_middleware, typed_auth_middleware,
    with_no_store,
};
#[cfg(feature = "hmac-auth")]
pub use security::{HmacRequestAuth, canonical_signing_string};
#[cfg(feature = "sqlite")]
pub use sqlite_crud::SqliteCrudStore;
#[cfg(feature = "sqlite")]
pub use sqlite_idempotency::SqliteIdempotencyStore;
#[cfg(feature = "sqlite")]
pub use sqlite_outbox::SqliteOutboxStore;

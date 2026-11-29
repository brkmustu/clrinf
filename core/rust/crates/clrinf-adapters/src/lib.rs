pub mod crud;
pub mod health;
pub mod http;
#[cfg(feature = "jwt-ed25519")]
pub mod jwt_ed25519;
pub mod memory;
#[cfg(feature = "postgres")]
pub mod postgres_crud;
#[cfg(feature = "postgres")]
pub mod postgres_idempotency;
#[cfg(feature = "postgres")]
pub mod postgres_outbox;
pub mod security;
#[cfg(feature = "sqlite")]
pub mod sqlite_crud;
#[cfg(feature = "sqlite")]
pub mod sqlite_idempotency;
#[cfg(feature = "sqlite")]
pub mod sqlite_outbox;

pub use crud::{crud_router, CrudRouterBuilder, CrudState, InMemoryCrudStore};
pub use health::{health_router, health_router_at, HealthSummary};
pub use http::{
    context_middleware, context_middleware_with, preserve_error_body, propagate_context, AppError,
    ContextConfig, ContextMode, CustomErrorFormatter, ErrorWireFormat, PreserveErrorBody,
};
#[cfg(feature = "jwt-ed25519")]
pub use jwt_ed25519::Ed25519TokenService;
pub use memory::MemoryWorkflowStore;
#[cfg(feature = "postgres")]
pub use postgres_crud::PostgresCrudStore;
#[cfg(feature = "postgres")]
pub use postgres_idempotency::PostgresIdempotencyStore;
#[cfg(feature = "postgres")]
pub use postgres_outbox::PostgresOutboxStore;
pub use security::{
    auth_middleware, extract_bearer_or_cookie, extract_bearer_token, extract_cookie_token,
    origin_allowlist_middleware, typed_auth_middleware, AuthConfig, Authenticated,
    MissingOriginPolicy, OriginAllowlist, TypedAuthConfig,
};
#[cfg(feature = "sqlite")]
pub use sqlite_crud::SqliteCrudStore;
#[cfg(feature = "sqlite")]
pub use sqlite_idempotency::SqliteIdempotencyStore;
#[cfg(feature = "sqlite")]
pub use sqlite_outbox::SqliteOutboxStore;

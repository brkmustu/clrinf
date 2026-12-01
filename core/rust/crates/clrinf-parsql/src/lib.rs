pub mod error;
pub mod health;
pub mod idempotency_schema;
pub mod migrations;
pub mod observability;
pub mod outbox_schema;
#[cfg(feature = "postgres")]
pub mod postgres;
pub mod replay;
#[cfg(feature = "scramdb")]
pub mod scramdb;
#[cfg(feature = "sqlite")]
pub mod sqlite;
pub mod uow;

#[cfg(feature = "http")]
pub use error::{
    parsql_to_app_error, parsql_to_app_error_detailed, replay_to_app_error, ParsqlErrorBuilder,
    ParsqlErrorMapper,
};
pub use error::{
    parsql_to_crud_error, parsql_to_outbox_error, replay_to_parsql_error, ParsqlErrorExt,
    ParsqlResultExt, ReplayResultExt,
};
#[cfg(feature = "sqlite")]
pub use health::AsyncSqliteProbe;
#[cfg(feature = "postgres")]
pub use health::PgPoolProbe;
#[cfg(feature = "scramdb")]
pub use health::ScramDbProbe;
pub use idempotency_schema::IdempotencySchema;
pub use migrations::{embedded, EmbeddedMigration, MigrationDialect};
pub use observability::{observe_query, QueryMetrics, QueryMetricsSnapshot, QueryObserver};
pub use outbox_schema::OutboxSchema;
#[cfg(feature = "postgres")]
pub use postgres::{
    ParsqlPostgresCrudStore, ParsqlPostgresIdempotencyStore, ParsqlPostgresOutboxStore,
};
#[cfg(feature = "postgres")]
pub use replay::ParsqlPostgresReplayGuard;
#[cfg(feature = "scramdb")]
pub use replay::ParsqlScramDbReplayGuard;
#[cfg(feature = "sqlite")]
pub use replay::ParsqlSqliteReplayGuard;
pub use replay::{ReplaySchema, ReplayTimeUnit, ScopedRevocationChecker};
#[cfg(feature = "scramdb")]
pub use scramdb::{
    ParsqlScramDbCrudStore, ParsqlScramDbIdempotencyStore, ParsqlScramDbOutboxStore, ScramDbConfig,
    ScramDbSslMode,
};
#[cfg(feature = "sqlite")]
pub use sqlite::{ParsqlSqliteCrudStore, ParsqlSqliteIdempotencyStore, ParsqlSqliteOutboxStore};
#[cfg(feature = "postgres")]
pub use uow::PgUnitOfWork;
#[cfg(feature = "sqlite")]
pub use uow::{run_sqlite_uow, SqliteUnitOfWork};

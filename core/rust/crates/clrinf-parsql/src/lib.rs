pub mod error;
pub mod health;
#[cfg(feature = "postgres")]
pub mod postgres;
pub mod replay;
#[cfg(feature = "scramdb")]
pub mod scramdb;
#[cfg(feature = "sqlite")]
pub mod sqlite;
pub mod uow;

pub use error::{
    parsql_to_app_error, parsql_to_app_error_detailed, parsql_to_crud_error, ParsqlErrorBuilder,
    ParsqlErrorExt, ParsqlErrorMapper, ParsqlResultExt,
};
#[cfg(feature = "sqlite")]
pub use health::AsyncSqliteProbe;
#[cfg(feature = "postgres")]
pub use health::PgPoolProbe;
#[cfg(feature = "scramdb")]
pub use health::ScramDbProbe;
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

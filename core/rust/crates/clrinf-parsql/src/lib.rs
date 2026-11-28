pub mod error;
#[cfg(feature = "postgres")]
pub mod postgres;
#[cfg(feature = "scramdb")]
pub mod scramdb;
#[cfg(feature = "sqlite")]
pub mod sqlite;

pub use error::{parsql_to_app_error, parsql_to_crud_error, ParsqlResultExt};
#[cfg(feature = "postgres")]
pub use postgres::{
    ParsqlPostgresCrudStore, ParsqlPostgresIdempotencyStore, ParsqlPostgresOutboxStore,
};
#[cfg(feature = "scramdb")]
pub use scramdb::{
    ParsqlScramDbCrudStore, ParsqlScramDbIdempotencyStore, ParsqlScramDbOutboxStore, ScramDbConfig,
    ScramDbSslMode,
};
#[cfg(feature = "sqlite")]
pub use sqlite::{ParsqlSqliteCrudStore, ParsqlSqliteIdempotencyStore, ParsqlSqliteOutboxStore};

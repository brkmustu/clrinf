#[cfg(feature = "sqlite")]
mod sqlite_probe {
    use clrinf_core::health::{HealthProbe, HealthState, ProbeReport};
    use parsql_core::error::ParsqlError;
    use parsql_sqlite::AsyncSqlitePool;
    use std::future::Future;
    use std::pin::Pin;
    use std::time::Instant;

    /// [`HealthProbe`] checking connectivity of a [`parsql_sqlite::AsyncSqlitePool`] via `SELECT 1`.
    #[derive(Clone)]
    pub struct AsyncSqliteProbe {
        name: String,
        pool: AsyncSqlitePool,
    }

    impl AsyncSqliteProbe {
        pub fn new(name: impl Into<String>, pool: AsyncSqlitePool) -> Self {
            Self {
                name: name.into(),
                pool,
            }
        }
    }

    impl HealthProbe for AsyncSqliteProbe {
        fn name(&self) -> &str {
            &self.name
        }

        fn check(&self) -> Pin<Box<dyn Future<Output = ProbeReport> + Send + '_>> {
            Box::pin(async move {
                let start = Instant::now();
                let res = self
                    .pool
                    .interact(|conn| {
                        conn.query_row("SELECT 1", [], |row| row.get::<_, i64>(0))
                            .map_err(|e| ParsqlError::Database(e.to_string()))
                    })
                    .await;
                let latency_ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
                match res {
                    Ok(_) => ProbeReport {
                        name: self.name.clone(),
                        state: HealthState::Healthy,
                        detail: None,
                        latency_ms,
                    },
                    Err(_) => ProbeReport {
                        name: self.name.clone(),
                        state: HealthState::Unhealthy,
                        detail: Some("SQLite health check failed".into()),
                        latency_ms,
                    },
                }
            })
        }
    }
}

#[cfg(feature = "sqlite")]
pub use sqlite_probe::AsyncSqliteProbe;

#[cfg(feature = "postgres")]
mod pg_probe {
    use clrinf_core::health::{HealthProbe, HealthState, ProbeReport};
    use parsql_deadpool_postgres::Pool;
    use std::future::Future;
    use std::pin::Pin;
    use std::time::Instant;

    /// [`HealthProbe`] checking connectivity of a `parsql-deadpool-postgres` [`Pool`] via `SELECT 1`.
    #[derive(Clone)]
    pub struct PgPoolProbe {
        name: String,
        pool: Pool,
    }

    impl PgPoolProbe {
        pub fn new(name: impl Into<String>, pool: Pool) -> Self {
            Self {
                name: name.into(),
                pool,
            }
        }
    }

    impl HealthProbe for PgPoolProbe {
        fn name(&self) -> &str {
            &self.name
        }

        fn check(&self) -> Pin<Box<dyn Future<Output = ProbeReport> + Send + '_>> {
            Box::pin(async move {
                let start = Instant::now();
                let ok = async {
                    let client = self.pool.get().await.map_err(|e| e.to_string())?;
                    client
                        .query_one("SELECT 1", &[])
                        .await
                        .map_err(|e| e.to_string())?;
                    Ok::<(), String>(())
                }
                .await;
                let latency_ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
                match ok {
                    Ok(()) => ProbeReport {
                        name: self.name.clone(),
                        state: HealthState::Healthy,
                        detail: None,
                        latency_ms,
                    },
                    Err(_) => ProbeReport {
                        name: self.name.clone(),
                        state: HealthState::Unhealthy,
                        detail: Some("PostgreSQL health check failed".into()),
                        latency_ms,
                    },
                }
            })
        }
    }
}

#[cfg(feature = "postgres")]
pub use pg_probe::PgPoolProbe;

#[cfg(feature = "scramdb")]
mod scramdb_probe {
    use super::PgPoolProbe;
    use clrinf_core::health::{HealthProbe, ProbeReport};
    use parsql_deadpool_postgres::Pool;
    use parsql_scramdb::{create_pool, ScramDbConfig};
    use std::future::Future;
    use std::pin::Pin;

    /// [`HealthProbe`] for ScramDB clusters/branches built on `parsql-scramdb` pooling.
    #[derive(Clone)]
    pub struct ScramDbProbe {
        inner: PgPoolProbe,
    }

    impl ScramDbProbe {
        pub fn from_pool(name: impl Into<String>, pool: Pool) -> Self {
            Self {
                inner: PgPoolProbe::new(name, pool),
            }
        }

        pub fn from_config(
            name: impl Into<String>,
            config: &ScramDbConfig,
        ) -> Result<Self, parsql_core::error::ParsqlError> {
            let pool = create_pool(config)?;
            Ok(Self::from_pool(name, pool))
        }

        pub fn from_url(
            name: impl Into<String>,
            url: &str,
        ) -> Result<Self, parsql_core::error::ParsqlError> {
            Self::from_config(name, &ScramDbConfig::from_url(url))
        }
    }

    impl HealthProbe for ScramDbProbe {
        fn name(&self) -> &str {
            self.inner.name()
        }

        fn check(&self) -> Pin<Box<dyn Future<Output = ProbeReport> + Send + '_>> {
            self.inner.check()
        }
    }
}

#[cfg(feature = "scramdb")]
pub use scramdb_probe::ScramDbProbe;

#[cfg(all(test, feature = "sqlite"))]
mod tests {
    use super::*;
    use clrinf_core::health::{HealthProbe, HealthState};
    use parsql_sqlite::AsyncSqlitePool;

    #[tokio::test]
    async fn async_sqlite_probe_reports_healthy() {
        let pool = AsyncSqlitePool::open_in_memory().await.unwrap();
        let probe = AsyncSqliteProbe::new("sqlite", pool);
        let report = probe.check().await;
        assert_eq!(report.name, "sqlite");
        assert_eq!(report.state, HealthState::Healthy);
    }
}

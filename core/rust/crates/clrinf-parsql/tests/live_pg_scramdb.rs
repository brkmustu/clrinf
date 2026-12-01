#![cfg(any(feature = "postgres", feature = "scramdb"))]

use clrinf_core::{
    crud::{CrudEntity, CrudError, CrudQuery, CrudStore},
    idempotency::{IdempotencyClaim, IdempotencyError, IdempotencyKey, IdempotencyStore},
    outbox::{OutboxError, OutboxStore},
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Record {
    id: String,
    tenant_id: String,
    name: String,
    version: i64,
}

impl CrudEntity for Record {
    type Id = String;

    fn id(&self) -> Self::Id {
        self.id.clone()
    }

    fn set_id(&mut self, id: Self::Id) {
        self.id = id;
    }

    fn tenant_id(&self) -> &str {
        &self.tenant_id
    }

    fn set_tenant_id(&mut self, tenant_id: String) {
        self.tenant_id = tenant_id;
    }

    fn version(&self) -> Option<i64> {
        Some(self.version)
    }

    fn set_version(&mut self, version: i64) {
        self.version = version;
    }
}

#[cfg(feature = "postgres")]
#[tokio::test]
#[ignore = "requires live PostgreSQL instance (set CLRINF_POSTGRES_URL)"]
async fn live_parsql_postgres_stores_roundtrip() {
    use clrinf_core::{
        auth::RevocationChecker,
        health::{HealthProbe, HealthState},
        replay::ReplayGuard,
        RequestContext,
    };
    use clrinf_parsql::{
        ParsqlPostgresCrudStore, ParsqlPostgresIdempotencyStore, ParsqlPostgresOutboxStore,
        ParsqlPostgresReplayGuard, PgPoolProbe, PgUnitOfWork, ReplaySchema,
        ScopedRevocationChecker,
    };
    use deadpool_postgres::{Manager, ManagerConfig, Pool, RecyclingMethod};
    use std::sync::Arc;
    use std::time::{SystemTime, UNIX_EPOCH};

    let url = std::env::var("CLRINF_POSTGRES_URL")
        .unwrap_or_else(|_| "postgres://postgres:postgres@127.0.0.1:25432/clrinf_test".into());
    let cfg = url.parse::<tokio_postgres::Config>().unwrap();
    let mgr = Manager::from_config(
        cfg,
        tokio_postgres::NoTls,
        ManagerConfig {
            recycling_method: RecyclingMethod::Fast,
        },
    );
    let pool = Pool::builder(mgr).build().unwrap();

    {
        let client = pool.get().await.expect("connect to Postgres");
        client
            .batch_execute(
                "DROP TABLE IF EXISTS parsql_live_records;
                 DROP TABLE IF EXISTS parsql_live_outbox;
                 DROP TABLE IF EXISTS parsql_live_idem;
                 DROP TABLE IF EXISTS parsql_live_replay;
                 DROP TABLE IF EXISTS parsql_live_jwt_rev;",
            )
            .await
            .unwrap();
    }

    let crud = ParsqlPostgresCrudStore::<Record>::new(pool.clone(), "parsql_live_records").unwrap();
    crud.ensure_schema().await.unwrap();

    let r1 = crud
        .create(
            "t1",
            Record {
                id: "r-1".into(),
                tenant_id: String::new(),
                name: "Primary".into(),
                version: 1,
            },
        )
        .await
        .unwrap();
    assert_eq!(r1.tenant_id, "t1");
    assert!(matches!(
        crud.create("t1", r1.clone()).await,
        Err(CrudError::Conflict(_))
    ));
    assert!(crud.get_by_id("t2", &"r-1".into()).await.unwrap().is_none());

    let mut bumped = r1.clone();
    bumped.version = 2;
    assert_eq!(crud.update("t1", bumped).await.unwrap().version, 2);
    let mut stale = r1.clone();
    stale.version = 2;
    assert!(matches!(
        crud.update("t1", stale).await,
        Err(CrudError::Conflict(_))
    ));

    let listed = crud
        .list(
            "t1",
            &CrudQuery {
                page: 1,
                page_size: 10,
                search: Some("prim".into()),
            },
        )
        .await
        .unwrap();
    assert_eq!(listed.total, 1);

    let outbox = ParsqlPostgresOutboxStore::new(pool.clone(), "parsql_live_outbox").unwrap();
    outbox.ensure_schema().await.unwrap();
    {
        let mut client = pool.get().await.unwrap();
        let tx = client.transaction().await.unwrap();
        ParsqlPostgresOutboxStore::append_in_tx(
            &tx,
            "parsql_live_outbox",
            &json!({ "tenant_id": "t1", "event_id": "rb-1" }),
        )
        .await
        .unwrap();
        tx.rollback().await.unwrap();
    }
    {
        let mut client = pool.get().await.unwrap();
        let tx = client.transaction().await.unwrap();
        ParsqlPostgresOutboxStore::append_in_tx(
            &tx,
            "parsql_live_outbox",
            &json!({ "tenant_id": "t1", "event_id": "ok-1" }),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }

    let claimed = outbox.claim(10, 5_000).await.unwrap();
    assert_eq!(claimed.len(), 1);
    assert_eq!(claimed[0].event["event_id"], "ok-1");
    outbox
        .acknowledge("t1", "ok-1", &claimed[0].token)
        .await
        .unwrap();

    let idem = ParsqlPostgresIdempotencyStore::new(pool.clone(), "parsql_live_idem")
        .unwrap()
        .with_ttl_ms(60_000);
    idem.ensure_schema().await.unwrap();
    let key = IdempotencyKey {
        tenant_id: "t1".into(),
        operation: "save".into(),
        key: "k-1".into(),
    };
    let IdempotencyClaim::Acquired { token } = idem.claim(&key).await.unwrap() else {
        panic!("expected Acquired");
    };
    idem.complete(&key, &token, json!({"ok": true}))
        .await
        .unwrap();
    assert!(matches!(
        idem.claim(&key).await.unwrap(),
        IdempotencyClaim::Completed { .. }
    ));

    // PgUnitOfWork rollback + commit with RequestContext metadata
    let pg_ctx = RequestContext::new("t1", "corr-pg-uow", "caus-pg-uow").unwrap();
    {
        let mut client = pool.get().await.unwrap();
        let uow = PgUnitOfWork::begin(&mut client, &pg_ctx, "parsql_live_outbox")
            .await
            .unwrap();
        uow.publish_event("pg-uow-rb", "TestEvent", json!({"phase": "rb"}))
            .await
            .unwrap();
        uow.rollback().await.unwrap();
    }
    {
        let mut client = pool.get().await.unwrap();
        let uow = PgUnitOfWork::begin(&mut client, &pg_ctx, "parsql_live_outbox")
            .await
            .unwrap();
        uow.publish_event("pg-uow-ok", "TestEvent", json!({"phase": "ok"}))
            .await
            .unwrap();
        uow.commit().await.unwrap();
    }
    let uow_claimed = outbox.claim(10, 5_000).await.unwrap();
    assert_eq!(uow_claimed.len(), 1);
    assert_eq!(uow_claimed[0].event["event_id"], "pg-uow-ok");
    assert_eq!(uow_claimed[0].event["correlation_id"], "corr-pg-uow");
    assert_eq!(uow_claimed[0].event["causation_id"], "caus-pg-uow");
    outbox
        .acknowledge("t1", "pg-uow-ok", &uow_claimed[0].token)
        .await
        .unwrap();

    // ParsqlPostgresReplayGuard + ScopedRevocationChecker + PgPoolProbe
    let pg_replay =
        Arc::new(ParsqlPostgresReplayGuard::new(pool.clone(), "parsql_live_replay").unwrap());
    pg_replay.ensure_schema().await.unwrap();
    assert!(pg_replay
        .claim_once("nonce", "n-pg-1", 60_000)
        .await
        .unwrap());
    assert!(!pg_replay
        .claim_once("nonce", "n-pg-1", 60_000)
        .await
        .unwrap());

    let now_ms = i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap();
    pg_replay
        .revoke("jwt_revocations", "jti-pg-1", now_ms + 60_000)
        .await
        .unwrap();
    let pg_checker = ScopedRevocationChecker::new(Arc::clone(&pg_replay), "jwt_revocations");
    assert!(pg_checker.is_revoked("jti-pg-1").await.unwrap());
    assert!(!pg_checker.is_revoked("jti-pg-unknown").await.unwrap());
    pg_replay
        .revoke("jwt_revocations", "jti-pg-expired", now_ms - 10)
        .await
        .unwrap();
    assert!(pg_replay.purge_expired().await.unwrap() >= 1);

    // Unscoped seconds-based ReplaySchema (jwt_revocations style) on PostgreSQL
    let pg_unscoped = Arc::new(
        ParsqlPostgresReplayGuard::with_schema(
            pool.clone(),
            ReplaySchema::unscoped("parsql_live_jwt_rev", "jti", "expires_at"),
        )
        .unwrap(),
    );
    pg_unscoped.ensure_schema().await.unwrap();
    assert!(pg_unscoped
        .claim_once("_", "tx-pg-unscoped", 60_000)
        .await
        .unwrap());
    assert!(!pg_unscoped
        .claim_once("_", "tx-pg-unscoped", 60_000)
        .await
        .unwrap());
    pg_unscoped
        .revoke("_", "jti-unscoped", now_ms + 60_000)
        .await
        .unwrap();
    let pg_unscoped_chk = ScopedRevocationChecker::new(Arc::clone(&pg_unscoped), "_");
    assert!(pg_unscoped_chk.is_revoked("jti-unscoped").await.unwrap());
    pg_unscoped.revoke("_", "jti-expired", 1000).await.unwrap();
    assert!(pg_unscoped.purge_expired().await.unwrap() >= 1);

    let pg_probe = PgPoolProbe::new("postgres", pool);
    let pg_report = pg_probe.check().await;
    assert_eq!(pg_report.state, HealthState::Healthy);
}

#[cfg(feature = "scramdb")]
#[tokio::test]
#[ignore = "requires live ScramDB instance (set CLRINF_SCRAMDB_URL)"]
async fn live_parsql_scramdb_stores_roundtrip() {
    use clrinf_core::{
        auth::RevocationChecker,
        health::{HealthProbe, HealthState},
        replay::ReplayGuard,
        RequestContext,
    };
    use clrinf_parsql::{
        ParsqlScramDbCrudStore, ParsqlScramDbIdempotencyStore, ParsqlScramDbOutboxStore,
        ParsqlScramDbReplayGuard, PgUnitOfWork, ReplaySchema, ScopedRevocationChecker,
        ScramDbProbe,
    };
    use std::sync::Arc;
    use std::time::{SystemTime, UNIX_EPOCH};

    let url = std::env::var("CLRINF_SCRAMDB_URL")
        .unwrap_or_else(|_| "scramdb://scramdb@127.0.0.1:25433/scramdb?sslmode=disable".into());

    let crud = ParsqlScramDbCrudStore::<Record>::from_url(&url, "scram_live_records").unwrap();
    let outbox = ParsqlScramDbOutboxStore::from_url(&url, "scram_live_outbox").unwrap();
    let idem = ParsqlScramDbIdempotencyStore::from_url(&url, "scram_live_idem")
        .unwrap()
        .with_ttl_ms(60_000);

    {
        let client = crud.pool().get().await.expect("connect to ScramDB");
        client
            .batch_execute(
                "DROP TABLE IF EXISTS scram_live_records;
                 DROP TABLE IF EXISTS scram_live_outbox;
                 DROP TABLE IF EXISTS scram_live_idem;
                 DROP TABLE IF EXISTS scram_live_replay;
                 DROP TABLE IF EXISTS scram_live_jwt_rev;",
            )
            .await
            .unwrap();
    }

    crud.ensure_schema().await.unwrap();
    outbox.ensure_schema().await.unwrap();
    idem.ensure_schema().await.unwrap();

    // 1. ScramDB CRUD + CAS versioning
    let r1 = crud
        .create(
            "tenant-s",
            Record {
                id: "s-1".into(),
                tenant_id: String::new(),
                name: "Scram Alpha".into(),
                version: 1,
            },
        )
        .await
        .unwrap();
    assert!(matches!(
        crud.create("tenant-s", r1.clone()).await,
        Err(CrudError::Conflict(_))
    ));
    assert!(crud
        .get_by_id("other", &"s-1".into())
        .await
        .unwrap()
        .is_none());

    let mut v2 = r1.clone();
    v2.name = "Scram v2".into();
    v2.version = 2;
    assert_eq!(crud.update("tenant-s", v2).await.unwrap().version, 2);

    let mut stale = r1.clone();
    stale.version = 2;
    assert!(matches!(
        crud.update("tenant-s", stale).await,
        Err(CrudError::Conflict(_))
    ));

    let page = crud
        .list(
            "tenant-s",
            &CrudQuery {
                page: 1,
                page_size: 10,
                search: Some("scram".into()),
            },
        )
        .await
        .unwrap();
    assert_eq!(page.total, 1);

    assert!(crud.delete("tenant-s", &"s-1".into()).await.unwrap());

    // 2. ScramDB Outbox + tx rollback/commit + SKIP LOCKED claim/retry/ack
    let ev = json!({ "tenant_id": "tenant-s", "event_id": "se-1", "kind": "Created" });
    outbox.append(ev.clone()).await.unwrap();
    assert!(matches!(
        outbox.append(ev).await,
        Err(OutboxError::Duplicate(_))
    ));

    {
        let mut client = outbox.pool().get().await.unwrap();
        let tx = client.transaction().await.unwrap();
        ParsqlScramDbOutboxStore::append_in_tx(
            &tx,
            "scram_live_outbox",
            &json!({ "tenant_id": "tenant-s", "event_id": "se-rollback" }),
        )
        .await
        .unwrap();
        tx.rollback().await.unwrap();
    }
    {
        let mut client = outbox.pool().get().await.unwrap();
        let tx = client.transaction().await.unwrap();
        ParsqlScramDbOutboxStore::append_in_tx(
            &tx,
            "scram_live_outbox",
            &json!({ "tenant_id": "tenant-s", "event_id": "se-tx" }),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }

    let claimed = outbox.claim(10, 5_000).await.unwrap();
    assert_eq!(claimed.len(), 2);
    assert!(claimed.iter().all(|d| d.event["event_id"] != "se-rollback"));

    let eid0 = claimed[0].event["event_id"].as_str().unwrap().to_owned();
    let eid1 = claimed[1].event["event_id"].as_str().unwrap().to_owned();
    outbox
        .retry("tenant-s", &eid0, &claimed[0].token, 0)
        .await
        .unwrap();
    outbox
        .acknowledge("tenant-s", &eid1, &claimed[1].token)
        .await
        .unwrap();

    let reclaimed = outbox.claim(10, 5_000).await.unwrap();
    assert_eq!(reclaimed.len(), 1);
    outbox
        .acknowledge("tenant-s", &eid0, &reclaimed[0].token)
        .await
        .unwrap();
    assert!(outbox.claim(10, 5_000).await.unwrap().is_empty());

    // 3. ScramDB Idempotency + release + TTL purge
    let key = IdempotencyKey {
        tenant_id: "tenant-s".into(),
        operation: "op".into(),
        key: "sk-1".into(),
    };
    let IdempotencyClaim::Acquired { token } = idem.claim(&key).await.unwrap() else {
        panic!("expected Acquired");
    };
    assert!(matches!(
        idem.claim(&key).await.unwrap(),
        IdempotencyClaim::Busy
    ));
    assert!(matches!(
        idem.release(&key, "wrong").await,
        Err(IdempotencyError::NotOwned)
    ));
    idem.complete(&key, &token, json!({"ok": true}))
        .await
        .unwrap();
    assert!(matches!(
        idem.claim(&key).await.unwrap(),
        IdempotencyClaim::Completed { .. }
    ));

    let short = ParsqlScramDbIdempotencyStore::from_url(&url, "scram_live_idem")
        .unwrap()
        .with_ttl_ms(1);
    let exp = IdempotencyKey {
        tenant_id: "tenant-s".into(),
        operation: "op".into(),
        key: "sk-exp".into(),
    };
    let IdempotencyClaim::Acquired { token: etok } = short.claim(&exp).await.unwrap() else {
        panic!("expected Acquired");
    };
    short.complete(&exp, &etok, json!({"v": 1})).await.unwrap();
    tokio::time::sleep(Duration::from_millis(25)).await;
    assert!(short.purge_expired().await.unwrap() >= 1);

    // 4. ScramDB PgUnitOfWork rollback + commit
    let scram_ctx = RequestContext::new("tenant-s", "corr-scram-uow", "caus-scram-uow").unwrap();
    {
        let mut client = crud.pool().get().await.unwrap();
        let uow = PgUnitOfWork::begin(&mut client, &scram_ctx, "scram_live_outbox")
            .await
            .unwrap();
        uow.publish_event("scram-uow-rb", "ScramEvent", json!({"phase": "rb"}))
            .await
            .unwrap();
        uow.rollback().await.unwrap();
    }
    {
        let mut client = crud.pool().get().await.unwrap();
        let uow = PgUnitOfWork::begin(&mut client, &scram_ctx, "scram_live_outbox")
            .await
            .unwrap();
        uow.publish_event("scram-uow-ok", "ScramEvent", json!({"phase": "ok"}))
            .await
            .unwrap();
        uow.commit().await.unwrap();
    }
    let uow_claimed = outbox.claim(10, 5_000).await.unwrap();
    assert_eq!(uow_claimed.len(), 1);
    assert_eq!(uow_claimed[0].event["event_id"], "scram-uow-ok");
    assert_eq!(uow_claimed[0].event["correlation_id"], "corr-scram-uow");
    outbox
        .acknowledge("tenant-s", "scram-uow-ok", &uow_claimed[0].token)
        .await
        .unwrap();

    // 5. ScramDB ReplayGuard + ScopedRevocationChecker + ScramDbProbe
    let scram_replay =
        Arc::new(ParsqlScramDbReplayGuard::from_url(&url, "scram_live_replay").unwrap());
    scram_replay.ensure_schema().await.unwrap();
    assert!(scram_replay
        .claim_once("nonce", "n-scram-1", 60_000)
        .await
        .unwrap());
    assert!(!scram_replay
        .claim_once("nonce", "n-scram-1", 60_000)
        .await
        .unwrap());

    let now_ms = i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap();
    scram_replay
        .revoke("jwt_revocations", "jti-scram-1", now_ms + 60_000)
        .await
        .unwrap();
    let scram_checker = ScopedRevocationChecker::new(Arc::clone(&scram_replay), "jwt_revocations");
    assert!(scram_checker.is_revoked("jti-scram-1").await.unwrap());
    assert!(!scram_checker.is_revoked("jti-scram-unknown").await.unwrap());
    scram_replay
        .revoke("jwt_revocations", "jti-scram-expired", now_ms - 10)
        .await
        .unwrap();
    assert!(scram_replay.purge_expired().await.unwrap() >= 1);

    // 6. Unscoped seconds-based ReplaySchema (jwt_revocations style) on ScramDB
    let scram_unscoped = Arc::new(
        ParsqlScramDbReplayGuard::from_url_with_schema(
            &url,
            ReplaySchema::unscoped("scram_live_jwt_rev", "jti", "expires_at"),
        )
        .unwrap(),
    );
    scram_unscoped.ensure_schema().await.unwrap();
    assert!(scram_unscoped
        .claim_once("_", "tx-scram-unscoped", 60_000)
        .await
        .unwrap());
    assert!(!scram_unscoped
        .claim_once("_", "tx-scram-unscoped", 60_000)
        .await
        .unwrap());
    scram_unscoped
        .revoke("_", "jti-unscoped", now_ms + 60_000)
        .await
        .unwrap();
    let scram_unscoped_chk = ScopedRevocationChecker::new(Arc::clone(&scram_unscoped), "_");
    assert!(scram_unscoped_chk.is_revoked("jti-unscoped").await.unwrap());
    scram_unscoped
        .revoke("_", "jti-expired", 1000)
        .await
        .unwrap();
    assert!(scram_unscoped.purge_expired().await.unwrap() >= 1);

    let scram_probe = ScramDbProbe::from_url("scramdb", &url).unwrap();
    let scram_report = scram_probe.check().await;
    assert_eq!(scram_report.state, HealthState::Healthy);
}

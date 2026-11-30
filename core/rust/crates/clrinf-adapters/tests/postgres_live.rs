#![cfg(feature = "postgres")]

use clrinf_adapters::{PostgresCrudStore, PostgresIdempotencyStore, PostgresOutboxStore};
use clrinf_core::{
    crud::{CrudEntity, CrudError, CrudQuery, CrudStore},
    idempotency::{IdempotencyClaim, IdempotencyError, IdempotencyKey, IdempotencyStore},
    outbox::{OutboxError, OutboxStore},
};
use deadpool_postgres::{Manager, ManagerConfig, Pool, RecyclingMethod};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::time::Duration;

fn postgres_url() -> String {
    std::env::var("CLRINF_POSTGRES_URL")
        .unwrap_or_else(|_| "postgres://postgres:postgres@127.0.0.1:25432/clrinf_test".into())
}

fn build_pool(url: &str) -> Pool {
    let cfg = url
        .parse::<tokio_postgres::Config>()
        .expect("invalid CLRINF_POSTGRES_URL");
    let mgr = Manager::from_config(
        cfg,
        tokio_postgres::NoTls,
        ManagerConfig {
            recycling_method: RecyclingMethod::Fast,
        },
    );
    Pool::builder(mgr).build().expect("pool build failed")
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Widget {
    id: String,
    tenant_id: String,
    name: String,
    version: i64,
}

impl CrudEntity for Widget {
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

#[tokio::test]
#[ignore = "requires live PostgreSQL instance (set CLRINF_POSTGRES_URL)"]
async fn live_postgres_crud_outbox_and_idempotency_roundtrip() {
    let pool = build_pool(&postgres_url());
    {
        let client = pool.get().await.expect("connect to Postgres");
        client
            .batch_execute(
                "DROP TABLE IF EXISTS clrinf_live_widgets;
                 DROP TABLE IF EXISTS clrinf_live_outbox;
                 DROP TABLE IF EXISTS clrinf_live_idem;",
            )
            .await
            .expect("drop clean tables");
    }

    // 1. PostgresCrudStore: schema, duplicate conflict, tenant isolation, search/pagination, CAS version
    let crud = PostgresCrudStore::<Widget>::new(pool.clone(), "clrinf_live_widgets").unwrap();
    crud.ensure_schema().await.unwrap();

    let w1 = crud
        .create(
            "tenant-a",
            Widget {
                id: "w-1".into(),
                tenant_id: String::new(),
                name: "Alpha Widget".into(),
                version: 1,
            },
        )
        .await
        .unwrap();
    assert_eq!(w1.tenant_id, "tenant-a");

    let dup = crud.create("tenant-a", w1.clone()).await;
    assert!(matches!(dup, Err(CrudError::Conflict(_))));

    // Tenant isolation
    assert!(
        crud.get_by_id("tenant-b", &"w-1".into())
            .await
            .unwrap()
            .is_none()
    );

    crud.create(
        "tenant-a",
        Widget {
            id: "w-2".into(),
            tenant_id: String::new(),
            name: "Beta Sensor".into(),
            version: 1,
        },
    )
    .await
    .unwrap();

    let page = crud
        .list(
            "tenant-a",
            &CrudQuery {
                page: 1,
                page_size: 10,
                search: Some("alpha".into()),
            },
        )
        .await
        .unwrap();
    assert_eq!(page.total, 1);
    assert_eq!(page.items[0].id, "w-1");

    // Optimistic version CAS
    let mut bumped = w1.clone();
    bumped.name = "Alpha v2".into();
    bumped.version = 2;
    let updated = crud.update("tenant-a", bumped).await.unwrap();
    assert_eq!(updated.version, 2);

    let mut stale = w1.clone();
    stale.version = 2;
    assert!(matches!(
        crud.update("tenant-a", stale).await,
        Err(CrudError::Conflict(_))
    ));

    let mut next = updated.clone();
    next.version = 3;
    next.name = "Alpha v3".into();
    assert_eq!(crud.update("tenant-a", next).await.unwrap().version, 3);

    assert!(crud.delete("tenant-a", &"w-1".into()).await.unwrap());
    assert!(
        crud.get_by_id("tenant-a", &"w-1".into())
            .await
            .unwrap()
            .is_none()
    );

    // 2. PostgresOutboxStore: append, duplicate, tx rollback/commit, SKIP LOCKED claim, retry, ack
    let outbox = PostgresOutboxStore::new(pool.clone(), "clrinf_live_outbox").unwrap();
    outbox.ensure_schema().await.unwrap();

    let ev1 = json!({ "tenant_id": "tenant-a", "event_id": "evt-1", "kind": "Created" });
    outbox.append(ev1.clone()).await.unwrap();
    assert!(matches!(
        outbox.append(ev1).await,
        Err(OutboxError::Duplicate(_))
    ));

    {
        let mut client = pool.get().await.unwrap();
        let tx = client.transaction().await.unwrap();
        PostgresOutboxStore::append_in_tx(
            &tx,
            "clrinf_live_outbox",
            &json!({ "tenant_id": "tenant-a", "event_id": "evt-rollback" }),
        )
        .await
        .unwrap();
        tx.rollback().await.unwrap();
    }
    {
        let mut client = pool.get().await.unwrap();
        let tx = client.transaction().await.unwrap();
        PostgresOutboxStore::append_in_tx(
            &tx,
            "clrinf_live_outbox",
            &json!({ "tenant_id": "tenant-a", "event_id": "evt-tx" }),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }

    let claimed = outbox.claim(10, 5_000).await.unwrap();
    assert_eq!(claimed.len(), 2);
    assert!(
        claimed
            .iter()
            .all(|d| d.event["event_id"] != "evt-rollback")
    );

    let first = &claimed[0];
    let first_eid = first.event["event_id"].as_str().unwrap();
    outbox
        .retry("tenant-a", first_eid, &first.token, 0)
        .await
        .unwrap();

    assert!(
        outbox
            .acknowledge(
                "tenant-a",
                claimed[1].event["event_id"].as_str().unwrap(),
                "wrong-token",
            )
            .await
            .is_err()
    );

    outbox
        .acknowledge(
            "tenant-a",
            claimed[1].event["event_id"].as_str().unwrap(),
            &claimed[1].token,
        )
        .await
        .unwrap();

    let re_claimed = outbox.claim(10, 5_000).await.unwrap();
    assert_eq!(re_claimed.len(), 1);
    outbox
        .acknowledge("tenant-a", first_eid, &re_claimed[0].token)
        .await
        .unwrap();
    assert!(outbox.claim(10, 5_000).await.unwrap().is_empty());

    // 3. PostgresIdempotencyStore: claim, Busy, NotOwned, complete/Completed, release, TTL purge
    let idem = PostgresIdempotencyStore::new(pool.clone(), "clrinf_live_idem")
        .unwrap()
        .with_ttl_ms(60_000);
    idem.ensure_schema().await.unwrap();

    let key = IdempotencyKey {
        tenant_id: "tenant-a".into(),
        operation: "create_widget".into(),
        key: "k-1".into(),
    };
    let IdempotencyClaim::Acquired { token } = idem.claim(&key).await.unwrap() else {
        panic!("expected Acquired");
    };
    assert!(matches!(
        idem.claim(&key).await.unwrap(),
        IdempotencyClaim::Busy
    ));
    assert!(matches!(
        idem.release(&key, "wrong-token").await,
        Err(IdempotencyError::NotOwned)
    ));

    idem.complete(&key, &token, json!({ "status": "ok" }))
        .await
        .unwrap();
    match idem.claim(&key).await.unwrap() {
        IdempotencyClaim::Completed { result } => assert_eq!(result["status"], "ok"),
        other => panic!("expected Completed, got {other:?}"),
    }

    let key_release = IdempotencyKey {
        tenant_id: "tenant-a".into(),
        operation: "create_widget".into(),
        key: "k-release".into(),
    };
    let IdempotencyClaim::Acquired { token: rel_tok } = idem.claim(&key_release).await.unwrap()
    else {
        panic!("expected Acquired");
    };
    idem.release(&key_release, &rel_tok).await.unwrap();
    assert!(matches!(
        idem.claim(&key_release).await.unwrap(),
        IdempotencyClaim::Acquired { .. }
    ));

    let short_idem = PostgresIdempotencyStore::new(pool, "clrinf_live_idem")
        .unwrap()
        .with_ttl_ms(1);
    let exp_key = IdempotencyKey {
        tenant_id: "tenant-a".into(),
        operation: "expire".into(),
        key: "k-exp".into(),
    };
    let IdempotencyClaim::Acquired { token: exp_tok } = short_idem.claim(&exp_key).await.unwrap()
    else {
        panic!("expected Acquired");
    };
    short_idem
        .complete(&exp_key, &exp_tok, json!({"expired": true}))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(25)).await;
    assert!(short_idem.purge_expired().await.unwrap() >= 1);
}

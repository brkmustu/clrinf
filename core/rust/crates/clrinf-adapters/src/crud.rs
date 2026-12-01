use crate::AppError;
use async_trait::async_trait;
use axum::{
    Extension, Json, Router,
    extract::{Path, Query, State},
    http::{
        HeaderMap, HeaderValue, StatusCode,
        header::{ETAG, IF_MATCH},
    },
    response::{IntoResponse, Response},
    routing::MethodRouter,
};
use clrinf_core::{
    RequestContext,
    crud::{
        CrudEntity, CrudError, CrudEvent, CrudHookRunner, CrudId, CrudMetadata, CrudQuery,
        CrudRuleRunner, CrudStore, PagedResult,
    },
};
use serde::Deserialize;
use std::collections::HashMap;
use std::str::FromStr;
use std::sync::{Arc, RwLock};

/// Process-local in-memory [`CrudStore`] partitioned strictly by `tenant_id`.
pub struct InMemoryCrudStore<T: CrudEntity> {
    items: RwLock<HashMap<(String, String), T>>,
}

impl<T: CrudEntity> Default for InMemoryCrudStore<T> {
    fn default() -> Self {
        Self {
            items: RwLock::new(HashMap::new()),
        }
    }
}

impl<T: CrudEntity> InMemoryCrudStore<T> {
    pub fn new() -> Self {
        Self::default()
    }
}

#[async_trait]
impl<T: CrudEntity> CrudStore<T> for InMemoryCrudStore<T> {
    async fn get_by_id(&self, tenant_id: &str, id: &T::Id) -> Result<Option<T>, CrudError> {
        let guard = self
            .items
            .read()
            .map_err(|_| CrudError::Storage("store lock poisoned".into()))?;
        Ok(guard.get(&(tenant_id.to_string(), id.to_string())).cloned())
    }

    async fn list(&self, tenant_id: &str, query: &CrudQuery) -> Result<PagedResult<T>, CrudError> {
        let q = query.normalized();
        let needle = q.search.as_ref().map(|s| s.to_ascii_lowercase());
        let guard = self
            .items
            .read()
            .map_err(|_| CrudError::Storage("store lock poisoned".into()))?;

        let mut matching: Vec<(String, T)> = guard
            .iter()
            .filter(|((t, _), _)| t == tenant_id)
            .filter(|(_, item)| match &needle {
                None => true,
                Some(n) => serde_json::to_string(item)
                    .map(|json| json.to_ascii_lowercase().contains(n))
                    .unwrap_or(false),
            })
            .map(|((_, id_key), item)| (id_key.clone(), item.clone()))
            .collect();

        matching.sort_by(|a, b| a.0.cmp(&b.0));
        let total = matching.len();
        let start = (q.page - 1).saturating_mul(q.page_size);
        let items = matching
            .into_iter()
            .skip(start)
            .take(q.page_size)
            .map(|(_, item)| item)
            .collect();

        Ok(PagedResult {
            items,
            total,
            page: q.page,
            page_size: q.page_size,
        })
    }

    async fn create(&self, tenant_id: &str, mut entity: T) -> Result<T, CrudError> {
        entity.set_tenant_id(tenant_id.to_string());
        let key = (tenant_id.to_string(), entity.id().to_string());
        let mut guard = self
            .items
            .write()
            .map_err(|_| CrudError::Storage("store lock poisoned".into()))?;
        if guard.contains_key(&key) {
            return Err(CrudError::Conflict(format!(
                "entity '{}' already exists",
                entity.id()
            )));
        }
        guard.insert(key, entity.clone());
        Ok(entity)
    }

    async fn update(&self, tenant_id: &str, mut entity: T) -> Result<T, CrudError> {
        entity.set_tenant_id(tenant_id.to_string());
        let key = (tenant_id.to_string(), entity.id().to_string());
        let mut guard = self
            .items
            .write()
            .map_err(|_| CrudError::Storage("store lock poisoned".into()))?;
        if !guard.contains_key(&key) {
            return Err(CrudError::NotFound(format!(
                "entity '{}' not found",
                entity.id()
            )));
        }
        if let Some(next_version) = entity.version()
            && let Some(curr_version) = guard.get(&key).and_then(|e| e.version())
            && next_version <= curr_version
        {
            return Err(CrudError::Conflict(format!(
                "stale version for entity '{}': expected > {curr_version}, got {next_version}",
                entity.id()
            )));
        }
        guard.insert(key, entity.clone());
        Ok(entity)
    }

    async fn delete(&self, tenant_id: &str, id: &T::Id) -> Result<bool, CrudError> {
        let mut guard = self
            .items
            .write()
            .map_err(|_| CrudError::Storage("store lock poisoned".into()))?;
        Ok(guard
            .remove(&(tenant_id.to_string(), id.to_string()))
            .is_some())
    }
}

pub struct CrudState<T: CrudEntity, S: CrudStore<T>> {
    pub store: Arc<S>,
    pub rules: Arc<CrudRuleRunner<T>>,
    pub hooks: Arc<CrudHookRunner<T>>,
    pub allow_default_tenant: bool,
}

impl<T: CrudEntity, S: CrudStore<T>> Clone for CrudState<T, S> {
    fn clone(&self) -> Self {
        Self {
            store: Arc::clone(&self.store),
            rules: Arc::clone(&self.rules),
            hooks: Arc::clone(&self.hooks),
            allow_default_tenant: self.allow_default_tenant,
        }
    }
}

#[derive(Debug, Deserialize, Default)]
pub struct CrudListParams {
    pub page: Option<usize>,
    pub page_size: Option<usize>,
    pub search: Option<String>,
}

fn extract_context(
    ext: Option<Extension<RequestContext>>,
    allow_default_tenant: bool,
) -> Result<RequestContext, AppError> {
    match ext {
        Some(Extension(ctx)) => Ok(ctx),
        None if allow_default_tenant => {
            RequestContext::new("default", "crud", "crud").map_err(|e| AppError::Internal(e.0))
        }
        None => Err(AppError::bad_request_code(
            "MISSING_CONTEXT",
            "RequestContext is required; mount context_middleware or opt into allow_default_tenant",
        )),
    }
}

fn map_crud_error(err: CrudError) -> AppError {
    match err {
        CrudError::NotFound(m) => AppError::NotFound(m),
        CrudError::Conflict(m) => AppError::Conflict(m),
        CrudError::Validation(m) => AppError::BadRequest(m),
        CrudError::RuleViolation(v) => AppError::from(v),
        CrudError::Storage(m) => AppError::Internal(m),
    }
}

fn parse_if_match(headers: &HeaderMap) -> Result<Option<i64>, AppError> {
    let Some(raw) = headers.get(IF_MATCH) else {
        return Ok(None);
    };
    let text = raw
        .to_str()
        .map_err(|_| AppError::BadRequest("Invalid If-Match header".into()))?
        .trim();
    if text == "*" {
        return Ok(None);
    }
    let cleaned = text.strip_prefix("W/").unwrap_or(text).trim();
    let unquoted = cleaned.trim_matches('"');
    let ver = unquoted
        .parse::<i64>()
        .map_err(|_| AppError::BadRequest(format!("Invalid If-Match version '{text}'")))?;
    Ok(Some(ver))
}

fn attach_etag<T: CrudEntity>(response: &mut Response, entity: &T) {
    if let Some(version) = entity.version()
        && let Ok(val) = HeaderValue::from_str(&format!("\"{version}\""))
    {
        response.headers_mut().insert(ETAG, val);
    }
}

async fn create_handler<T: CrudMetadata, S: CrudStore<T>>(
    State(state): State<CrudState<T, S>>,
    ext: Option<Extension<RequestContext>>,
    Json(dto): Json<T::CreateDto>,
) -> Result<Response, AppError> {
    let ctx = extract_context(ext, state.allow_default_tenant)?;
    let id = T::Id::generate_id();
    let entity = T::from_create(id, ctx.tenant_id.clone(), dto);
    state
        .rules
        .run_before_create(&entity, &ctx)
        .await
        .map_err(CrudError::from)
        .map_err(map_crud_error)?;
    let created = state
        .store
        .create(&ctx.tenant_id, entity)
        .await
        .map_err(map_crud_error)?;
    state
        .hooks
        .notify(&CrudEvent::Created(created.clone()), &ctx)
        .await
        .map_err(map_crud_error)?;
    let mut response = (StatusCode::CREATED, Json(created.clone())).into_response();
    attach_etag(&mut response, &created);
    Ok(response)
}

async fn list_handler<T: CrudMetadata, S: CrudStore<T>>(
    State(state): State<CrudState<T, S>>,
    ext: Option<Extension<RequestContext>>,
    Query(params): Query<CrudListParams>,
) -> Result<Json<PagedResult<T>>, AppError> {
    let ctx = extract_context(ext, state.allow_default_tenant)?;
    let query = CrudQuery {
        page: params.page.unwrap_or(1),
        page_size: params.page_size.unwrap_or(20),
        search: params.search,
    };
    let page = state
        .store
        .list(&ctx.tenant_id, &query)
        .await
        .map_err(map_crud_error)?;
    Ok(Json(page))
}

async fn get_by_id_handler<T: CrudMetadata, S: CrudStore<T>>(
    State(state): State<CrudState<T, S>>,
    ext: Option<Extension<RequestContext>>,
    Path(raw_id): Path<String>,
) -> Result<Response, AppError> {
    let ctx = extract_context(ext, state.allow_default_tenant)?;
    let id = T::Id::from_str(&raw_id)
        .map_err(|_| AppError::BadRequest(format!("Invalid {} ID '{}'", T::ENTITY_NAME, raw_id)))?;
    let found = state
        .store
        .get_by_id(&ctx.tenant_id, &id)
        .await
        .map_err(map_crud_error)?
        .ok_or_else(|| AppError::NotFound(format!("{} '{}' not found", T::ENTITY_NAME, raw_id)))?;
    let mut response = (StatusCode::OK, Json(found.clone())).into_response();
    attach_etag(&mut response, &found);
    Ok(response)
}

async fn update_handler<T: CrudMetadata, S: CrudStore<T>>(
    State(state): State<CrudState<T, S>>,
    ext: Option<Extension<RequestContext>>,
    headers: HeaderMap,
    Path(raw_id): Path<String>,
    Json(dto): Json<T::UpdateDto>,
) -> Result<Response, AppError> {
    let ctx = extract_context(ext, state.allow_default_tenant)?;
    let if_match = parse_if_match(&headers)?;
    let id = T::Id::from_str(&raw_id)
        .map_err(|_| AppError::BadRequest(format!("Invalid {} ID '{}'", T::ENTITY_NAME, raw_id)))?;
    let existing = state
        .store
        .get_by_id(&ctx.tenant_id, &id)
        .await
        .map_err(map_crud_error)?
        .ok_or_else(|| AppError::NotFound(format!("{} '{}' not found", T::ENTITY_NAME, raw_id)))?;

    if let (Some(expected), Some(actual)) = (if_match, existing.version())
        && expected != actual
    {
        return Err(AppError::Conflict(format!(
            "Version conflict for {} '{}': expected {}, current {}",
            T::ENTITY_NAME,
            raw_id,
            expected,
            actual
        )));
    }

    let mut proposed = existing.clone();
    proposed.apply_update(dto);
    if let Some(curr_version) = existing.version() {
        proposed.set_version(curr_version.saturating_add(1));
    }

    state
        .rules
        .run_before_update(&existing, &proposed, &ctx)
        .await
        .map_err(CrudError::from)
        .map_err(map_crud_error)?;
    let updated = state
        .store
        .update(&ctx.tenant_id, proposed)
        .await
        .map_err(map_crud_error)?;
    state
        .hooks
        .notify(
            &CrudEvent::Updated {
                previous: Some(existing),
                current: updated.clone(),
            },
            &ctx,
        )
        .await
        .map_err(map_crud_error)?;
    let mut response = (StatusCode::OK, Json(updated.clone())).into_response();
    attach_etag(&mut response, &updated);
    Ok(response)
}

async fn delete_handler<T: CrudMetadata, S: CrudStore<T>>(
    State(state): State<CrudState<T, S>>,
    ext: Option<Extension<RequestContext>>,
    Path(raw_id): Path<String>,
) -> Result<StatusCode, AppError> {
    let ctx = extract_context(ext, state.allow_default_tenant)?;
    let id = T::Id::from_str(&raw_id)
        .map_err(|_| AppError::BadRequest(format!("Invalid {} ID '{}'", T::ENTITY_NAME, raw_id)))?;
    let existing = state
        .store
        .get_by_id(&ctx.tenant_id, &id)
        .await
        .map_err(map_crud_error)?
        .ok_or_else(|| AppError::NotFound(format!("{} '{}' not found", T::ENTITY_NAME, raw_id)))?;
    state
        .rules
        .run_before_delete(&existing, &ctx)
        .await
        .map_err(CrudError::from)
        .map_err(map_crud_error)?;
    state
        .store
        .delete(&ctx.tenant_id, &id)
        .await
        .map_err(map_crud_error)?;
    state
        .hooks
        .notify(&CrudEvent::Deleted(existing), &ctx)
        .await
        .map_err(map_crud_error)?;
    Ok(StatusCode::NO_CONTENT)
}

/// Configurable builder for mounting CRUD routes with custom validation rules and
/// after-commit lifecycle hooks.
pub struct CrudRouterBuilder<T: CrudMetadata, S: CrudStore<T>> {
    store: Arc<S>,
    rules: Arc<CrudRuleRunner<T>>,
    hooks: Arc<CrudHookRunner<T>>,
    allow_default_tenant: bool,
}

impl<T: CrudMetadata, S: CrudStore<T>> CrudRouterBuilder<T, S> {
    pub fn new(store: Arc<S>) -> Self {
        Self {
            store,
            rules: Arc::new(CrudRuleRunner::new()),
            hooks: Arc::new(CrudHookRunner::new()),
            allow_default_tenant: false,
        }
    }

    pub fn with_rules(mut self, rules: Arc<CrudRuleRunner<T>>) -> Self {
        self.rules = rules;
        self
    }

    pub fn with_hooks(mut self, hooks: Arc<CrudHookRunner<T>>) -> Self {
        self.hooks = hooks;
        self
    }

    /// Controls whether requests missing [`RequestContext`] fall back to the `"default"` tenant
    /// instead of failing closed with `400 MISSING_CONTEXT` (defaults to `false`).
    pub fn allow_default_tenant(mut self, allow: bool) -> Self {
        self.allow_default_tenant = allow;
        self
    }

    pub fn build(self) -> Router {
        let state = CrudState {
            store: self.store,
            rules: self.rules,
            hooks: self.hooks,
            allow_default_tenant: self.allow_default_tenant,
        };
        let ops = T::OPERATIONS;

        let mut collection = MethodRouter::new();
        let mut has_collection = false;
        if ops.contains(&"create") {
            collection = collection.post(create_handler::<T, S>);
            has_collection = true;
        }
        if ops.contains(&"get_list") {
            collection = collection.get(list_handler::<T, S>);
            has_collection = true;
        }

        let mut item = MethodRouter::new();
        let mut has_item = false;
        if ops.contains(&"get_by_id") {
            item = item.get(get_by_id_handler::<T, S>);
            has_item = true;
        }
        if ops.contains(&"update") {
            item = item.put(update_handler::<T, S>);
            has_item = true;
        }
        if ops.contains(&"delete") {
            item = item.delete(delete_handler::<T, S>);
            has_item = true;
        }

        let mut router: Router<CrudState<T, S>> = Router::new();
        if has_collection {
            router = router.route(T::ROUTE_PREFIX, collection);
        }
        if has_item {
            let item_path = format!("{}/{{id}}", T::ROUTE_PREFIX.trim_end_matches('/'));
            router = router.route(&item_path, item);
        }
        router.with_state(state)
    }
}

/// Mounts Axum routes at `T::ROUTE_PREFIX` and `T::ROUTE_PREFIX/{id}` for every
/// operation enabled in `T::OPERATIONS`.
pub fn crud_router<T: CrudMetadata, S: CrudStore<T>>(
    store: Arc<S>,
    rules: Arc<CrudRuleRunner<T>>,
) -> Router {
    CrudRouterBuilder::new(store).with_rules(rules).build()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context_middleware;
    use axum::{
        body::{Body, to_bytes},
        http::Request,
        middleware,
    };
    use serde::{Deserialize, Serialize};
    use tower::ServiceExt;

    #[derive(Debug, Clone, Serialize, Deserialize)]
    struct VersionedItem {
        id: String,
        tenant_id: String,
        name: String,
        version: i64,
    }

    #[derive(Debug, Clone, Deserialize)]
    struct CreateVersioned {
        name: String,
    }

    #[derive(Debug, Clone, Deserialize)]
    struct UpdateVersioned {
        name: String,
    }

    impl CrudEntity for VersionedItem {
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

    impl CrudMetadata for VersionedItem {
        type CreateDto = CreateVersioned;
        type UpdateDto = UpdateVersioned;
        const ENTITY_NAME: &'static str = "VersionedItem";
        const ROUTE_PREFIX: &'static str = "/api/versioned";
        const OPERATIONS: &'static [&'static str] =
            &["create", "get_by_id", "get_list", "update", "delete"];
        const SKIPPED_OPERATIONS: &'static [&'static str] = &[];

        fn from_create(id: Self::Id, tenant_id: String, dto: Self::CreateDto) -> Self {
            Self {
                id,
                tenant_id,
                name: dto.name,
                version: 1,
            }
        }

        fn apply_update(&mut self, dto: Self::UpdateDto) {
            self.name = dto.name;
        }
    }

    #[tokio::test]
    async fn optimistic_locking_and_after_commit_hooks_work() {
        let store = Arc::new(InMemoryCrudStore::<VersionedItem>::new());
        let events = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let events_clone = Arc::clone(&events);

        let hooks = Arc::new(
            CrudHookRunner::<VersionedItem>::new().with_after_commit_async(move |ev, ctx| {
                let tag = match ev {
                    CrudEvent::Created(e) => format!("created:{}:{}", ctx.tenant_id, e.version),
                    CrudEvent::Updated { current, .. } => {
                        format!("updated:{}:{}", ctx.tenant_id, current.version)
                    }
                    CrudEvent::Deleted(e) => format!("deleted:{}:{}", ctx.tenant_id, e.id),
                };
                let events = Arc::clone(&events_clone);
                async move {
                    events.lock().unwrap().push(tag);
                    Ok(())
                }
            }),
        );

        let app = CrudRouterBuilder::new(store)
            .with_hooks(hooks)
            .build()
            .layer(middleware::from_fn(context_middleware));

        let created_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/versioned")
                    .header("x-tenant-id", "t1")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"name":"v1"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(created_resp.status(), StatusCode::CREATED);
        assert_eq!(created_resp.headers()[ETAG], "\"1\"");
        let created: VersionedItem =
            serde_json::from_slice(&to_bytes(created_resp.into_body(), 4096).await.unwrap())
                .unwrap();

        let stale = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri(format!("/api/versioned/{}", created.id))
                    .header("x-tenant-id", "t1")
                    .header("if-match", "\"99\"")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"name":"v2"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(stale.status(), StatusCode::CONFLICT);

        let updated_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri(format!("/api/versioned/{}", created.id))
                    .header("x-tenant-id", "t1")
                    .header("if-match", "\"1\"")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"name":"v2"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(updated_resp.status(), StatusCode::OK);
        assert_eq!(updated_resp.headers()[ETAG], "\"2\"");

        assert_eq!(
            *events.lock().unwrap(),
            vec!["created:t1:1".to_string(), "updated:t1:2".to_string()]
        );
    }

    #[tokio::test]
    async fn crud_router_fails_closed_without_context_and_supports_opt_in_default_tenant() {
        let store = Arc::new(InMemoryCrudStore::<VersionedItem>::new());

        let strict_app = CrudRouterBuilder::new(Arc::clone(&store)).build();
        let missing_ctx = strict_app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/versioned")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(missing_ctx.status(), StatusCode::BAD_REQUEST);
        let body: serde_json::Value =
            serde_json::from_slice(&to_bytes(missing_ctx.into_body(), 4096).await.unwrap())
                .unwrap();
        assert_eq!(body["error_code"], "MISSING_CONTEXT");

        let permissive_app = CrudRouterBuilder::new(store)
            .allow_default_tenant(true)
            .build();
        let created = permissive_app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/versioned")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"name":"default-tenant-item"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(created.status(), StatusCode::CREATED);
        let item: VersionedItem =
            serde_json::from_slice(&to_bytes(created.into_body(), 4096).await.unwrap()).unwrap();
        assert_eq!(item.tenant_id, "default");
    }

    #[tokio::test]
    async fn crud_rule_violation_preserves_status_hint_and_error_code() {
        use clrinf_core::RuleResult;

        let store = Arc::new(InMemoryCrudStore::<VersionedItem>::new());
        let rules = Arc::new(CrudRuleRunner::<VersionedItem>::new().check_before_create(
            0,
            |entity, _| {
                if entity.name == "dup" {
                    RuleResult::failed_with_status(409, "DUPLICATE_NAME", "Duplicate name")
                } else if entity.name == "denied" {
                    RuleResult::failed_with_status(403, "POLICY_FORBID", "Forbidden name")
                } else {
                    RuleResult::failed("INVALID_NAME", "Invalid name")
                }
            },
        ));

        let app = crud_router(store, rules).layer(middleware::from_fn(context_middleware));

        for (name, expected_status, expected_code) in [
            ("dup", StatusCode::CONFLICT, "DUPLICATE_NAME"),
            ("denied", StatusCode::FORBIDDEN, "POLICY_FORBID"),
            ("other", StatusCode::UNPROCESSABLE_ENTITY, "INVALID_NAME"),
        ] {
            let resp = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/api/versioned")
                        .header("x-tenant-id", "t1")
                        .header("content-type", "application/json")
                        .body(Body::from(format!(r#"{{"name":"{name}"}}"#)))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(resp.status(), expected_status);
            let err: serde_json::Value =
                serde_json::from_slice(&to_bytes(resp.into_body(), 4096).await.unwrap()).unwrap();
            assert_eq!(err["error_code"], expected_code);
        }
    }
}

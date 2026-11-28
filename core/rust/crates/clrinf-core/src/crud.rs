use crate::{BusinessRuleViolation, RequestContext, RuleResult};
use async_trait::async_trait;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::fmt::{Display, Formatter};
use std::hash::Hash;
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};

static MONOTONIC_ID: AtomicU64 = AtomicU64::new(1);

/// Primary key contract for entities managed by [`CrudStore`].
pub trait CrudId: Clone + Send + Sync + Display + FromStr + Hash + Eq + 'static {
    fn generate_id() -> Self;
}

impl CrudId for String {
    fn generate_id() -> Self {
        uuid::Uuid::new_v4().to_string()
    }
}

impl CrudId for uuid::Uuid {
    fn generate_id() -> Self {
        uuid::Uuid::new_v4()
    }
}

impl CrudId for i32 {
    fn generate_id() -> Self {
        MONOTONIC_ID.fetch_add(1, Ordering::Relaxed) as i32
    }
}

impl CrudId for i64 {
    fn generate_id() -> Self {
        MONOTONIC_ID.fetch_add(1, Ordering::Relaxed) as i64
    }
}

impl CrudId for u64 {
    fn generate_id() -> Self {
        MONOTONIC_ID.fetch_add(1, Ordering::Relaxed)
    }
}

/// Persistence contract for tenant-scoped CRUD entities.
pub trait CrudEntity: Clone + Send + Sync + Serialize + DeserializeOwned + 'static {
    type Id: CrudId;

    fn id(&self) -> Self::Id;
    fn set_id(&mut self, id: Self::Id);
    fn tenant_id(&self) -> &str;
    fn set_tenant_id(&mut self, tenant_id: String);

    /// Optional optimistic concurrency version (`None` when the entity is unversioned).
    fn version(&self) -> Option<i64> {
        None
    }

    /// Updates the entity's optimistic concurrency version after a conflict check or persistence.
    fn set_version(&mut self, _version: i64) {}
}

/// Compile-time metadata emitted by `#[derive(ClrinfCrud)]`.
pub trait CrudMetadata: CrudEntity {
    type CreateDto: DeserializeOwned + Send + 'static;
    type UpdateDto: DeserializeOwned + Send + 'static;

    const ENTITY_NAME: &'static str;
    const ROUTE_PREFIX: &'static str;
    const OPERATIONS: &'static [&'static str];
    const SKIPPED_OPERATIONS: &'static [&'static str];

    fn from_create(id: Self::Id, tenant_id: String, dto: Self::CreateDto) -> Self;
    fn apply_update(&mut self, dto: Self::UpdateDto);
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CrudQuery {
    pub page: usize,
    pub page_size: usize,
    pub search: Option<String>,
}

impl Default for CrudQuery {
    fn default() -> Self {
        Self {
            page: 1,
            page_size: 20,
            search: None,
        }
    }
}

impl CrudQuery {
    /// Clamps `page >= 1` and `page_size` to `1..=100`.
    pub fn normalized(&self) -> Self {
        Self {
            page: self.page.max(1),
            page_size: self.page_size.clamp(1, 100),
            search: self
                .search
                .as_ref()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PagedResult<T> {
    pub items: Vec<T>,
    pub total: usize,
    pub page: usize,
    pub page_size: usize,
}

#[derive(Debug)]
pub enum CrudError {
    NotFound(String),
    Conflict(String),
    Validation(String),
    RuleViolation(BusinessRuleViolation),
    Storage(String),
}

impl Display for CrudError {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound(msg) => write!(f, "not found: {msg}"),
            Self::Conflict(msg) => write!(f, "conflict: {msg}"),
            Self::Validation(msg) => write!(f, "validation error: {msg}"),
            Self::RuleViolation(err) => write!(f, "{err}"),
            Self::Storage(msg) => write!(f, "storage error: {msg}"),
        }
    }
}

impl std::error::Error for CrudError {}

impl From<BusinessRuleViolation> for CrudError {
    fn from(value: BusinessRuleViolation) -> Self {
        Self::RuleViolation(value)
    }
}

#[async_trait]
pub trait CrudStore<T: CrudEntity>: Send + Sync + 'static {
    async fn get_by_id(&self, tenant_id: &str, id: &T::Id) -> Result<Option<T>, CrudError>;
    async fn list(&self, tenant_id: &str, query: &CrudQuery) -> Result<PagedResult<T>, CrudError>;
    async fn create(&self, tenant_id: &str, entity: T) -> Result<T, CrudError>;
    async fn update(&self, tenant_id: &str, entity: T) -> Result<T, CrudError>;
    async fn delete(&self, tenant_id: &str, id: &T::Id) -> Result<bool, CrudError>;
}

#[async_trait]
pub trait BeforeCreateRule<T: Send + Sync>: Send + Sync {
    fn priority(&self) -> i32 {
        0
    }
    async fn evaluate(&self, entity: &T, ctx: &RequestContext) -> RuleResult;
}

#[async_trait]
pub trait BeforeUpdateRule<T: Send + Sync>: Send + Sync {
    fn priority(&self) -> i32 {
        0
    }
    async fn evaluate(&self, current: &T, proposed: &T, ctx: &RequestContext) -> RuleResult;
}

#[async_trait]
pub trait BeforeDeleteRule<T: Send + Sync>: Send + Sync {
    fn priority(&self) -> i32 {
        0
    }
    async fn evaluate(&self, entity: &T, ctx: &RequestContext) -> RuleResult;
}

/// Priority-ordered lifecycle rule runner for CRUD operations.
pub struct CrudRuleRunner<T> {
    before_create: Vec<Box<dyn BeforeCreateRule<T>>>,
    before_update: Vec<Box<dyn BeforeUpdateRule<T>>>,
    before_delete: Vec<Box<dyn BeforeDeleteRule<T>>>,
}

impl<T> Default for CrudRuleRunner<T> {
    fn default() -> Self {
        Self {
            before_create: Vec::new(),
            before_update: Vec::new(),
            before_delete: Vec::new(),
        }
    }
}

impl<T: Send + Sync> CrudRuleRunner<T> {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_before_create(mut self, rule: impl BeforeCreateRule<T> + 'static) -> Self {
        self.before_create.push(Box::new(rule));
        self.before_create.sort_by_key(|r| r.priority());
        self
    }

    pub fn with_before_update(mut self, rule: impl BeforeUpdateRule<T> + 'static) -> Self {
        self.before_update.push(Box::new(rule));
        self.before_update.sort_by_key(|r| r.priority());
        self
    }

    pub fn with_before_delete(mut self, rule: impl BeforeDeleteRule<T> + 'static) -> Self {
        self.before_delete.push(Box::new(rule));
        self.before_delete.sort_by_key(|r| r.priority());
        self
    }

    pub async fn run_before_create(
        &self,
        entity: &T,
        ctx: &RequestContext,
    ) -> Result<(), BusinessRuleViolation> {
        for rule in &self.before_create {
            let res = rule.evaluate(entity, ctx).await;
            if !res.is_success {
                return Err(to_violation(res));
            }
        }
        Ok(())
    }

    pub async fn run_before_update(
        &self,
        current: &T,
        proposed: &T,
        ctx: &RequestContext,
    ) -> Result<(), BusinessRuleViolation> {
        for rule in &self.before_update {
            let res = rule.evaluate(current, proposed, ctx).await;
            if !res.is_success {
                return Err(to_violation(res));
            }
        }
        Ok(())
    }

    pub async fn run_before_delete(
        &self,
        entity: &T,
        ctx: &RequestContext,
    ) -> Result<(), BusinessRuleViolation> {
        for rule in &self.before_delete {
            let res = rule.evaluate(entity, ctx).await;
            if !res.is_success {
                return Err(to_violation(res));
            }
        }
        Ok(())
    }

    /// Registers a closure-based before-create validation rule.
    pub fn check_before_create(
        self,
        priority: i32,
        check: impl Fn(&T, &RequestContext) -> RuleResult + Send + Sync + 'static,
    ) -> Self {
        struct FnRule<F>(i32, F);
        #[async_trait]
        impl<T: Send + Sync, F: Fn(&T, &RequestContext) -> RuleResult + Send + Sync>
            BeforeCreateRule<T> for FnRule<F>
        {
            fn priority(&self) -> i32 {
                self.0
            }
            async fn evaluate(&self, entity: &T, ctx: &RequestContext) -> RuleResult {
                (self.1)(entity, ctx)
            }
        }
        self.with_before_create(FnRule(priority, check))
    }

    /// Registers a closure-based before-update validation rule.
    pub fn check_before_update(
        self,
        priority: i32,
        check: impl Fn(&T, &T, &RequestContext) -> RuleResult + Send + Sync + 'static,
    ) -> Self {
        struct FnRule<F>(i32, F);
        #[async_trait]
        impl<T: Send + Sync, F: Fn(&T, &T, &RequestContext) -> RuleResult + Send + Sync>
            BeforeUpdateRule<T> for FnRule<F>
        {
            fn priority(&self) -> i32 {
                self.0
            }
            async fn evaluate(
                &self,
                current: &T,
                proposed: &T,
                ctx: &RequestContext,
            ) -> RuleResult {
                (self.1)(current, proposed, ctx)
            }
        }
        self.with_before_update(FnRule(priority, check))
    }

    /// Registers a closure-based before-delete validation rule.
    pub fn check_before_delete(
        self,
        priority: i32,
        check: impl Fn(&T, &RequestContext) -> RuleResult + Send + Sync + 'static,
    ) -> Self {
        struct FnRule<F>(i32, F);
        #[async_trait]
        impl<T: Send + Sync, F: Fn(&T, &RequestContext) -> RuleResult + Send + Sync>
            BeforeDeleteRule<T> for FnRule<F>
        {
            fn priority(&self) -> i32 {
                self.0
            }
            async fn evaluate(&self, entity: &T, ctx: &RequestContext) -> RuleResult {
                (self.1)(entity, ctx)
            }
        }
        self.with_before_delete(FnRule(priority, check))
    }
}

/// Lifecycle event emitted after a CRUD mutation succeeds.
#[derive(Debug, Clone)]
pub enum CrudEvent<T> {
    Created(T),
    Updated { previous: Option<T>, current: T },
    Deleted(T),
}

impl<T> CrudEvent<T> {
    pub fn entity(&self) -> &T {
        match self {
            Self::Created(e) | Self::Updated { current: e, .. } | Self::Deleted(e) => e,
        }
    }
}

/// Asynchronous hook invoked after a CRUD mutation commits (for example, to append
/// an outbox event or audit record).
#[async_trait]
pub trait AfterCommitHook<T: Send + Sync>: Send + Sync {
    async fn on_commit(&self, event: &CrudEvent<T>, ctx: &RequestContext) -> Result<(), CrudError>;
}

/// Ordered collection of after-commit CRUD hooks.
pub struct CrudHookRunner<T> {
    after_commit: Vec<Box<dyn AfterCommitHook<T>>>,
}

impl<T> Default for CrudHookRunner<T> {
    fn default() -> Self {
        Self {
            after_commit: Vec::new(),
        }
    }
}

impl<T: Send + Sync> CrudHookRunner<T> {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_after_commit(mut self, hook: impl AfterCommitHook<T> + 'static) -> Self {
        self.after_commit.push(Box::new(hook));
        self
    }

    pub fn with_after_commit_async<F, Fut>(self, hook: F) -> Self
    where
        F: Fn(&CrudEvent<T>, &RequestContext) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = Result<(), CrudError>> + Send + 'static,
    {
        struct FnHook<F>(F);
        #[async_trait]
        impl<T, F, Fut> AfterCommitHook<T> for FnHook<F>
        where
            T: Send + Sync,
            F: Fn(&CrudEvent<T>, &RequestContext) -> Fut + Send + Sync,
            Fut: std::future::Future<Output = Result<(), CrudError>> + Send,
        {
            async fn on_commit(
                &self,
                event: &CrudEvent<T>,
                ctx: &RequestContext,
            ) -> Result<(), CrudError> {
                (self.0)(event, ctx).await
            }
        }
        self.with_after_commit(FnHook(hook))
    }

    pub fn is_empty(&self) -> bool {
        self.after_commit.is_empty()
    }

    pub async fn notify(
        &self,
        event: &CrudEvent<T>,
        ctx: &RequestContext,
    ) -> Result<(), CrudError> {
        for hook in &self.after_commit {
            hook.on_commit(event, ctx).await?;
        }
        Ok(())
    }
}

fn to_violation(res: RuleResult) -> BusinessRuleViolation {
    let violation = BusinessRuleViolation::new(
        res.error_code.unwrap_or_else(|| "RULE_VIOLATION".into()),
        res.message
            .unwrap_or_else(|| "A business rule violation occurred.".into()),
    );
    match res.status_hint {
        Some(status) => violation.with_status(status),
        None => violation,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone)]
    struct Item {
        slug: String,
    }

    struct ProtectedSlugRule {
        prio: i32,
        code: &'static str,
    }

    #[async_trait]
    impl BeforeDeleteRule<Item> for ProtectedSlugRule {
        fn priority(&self) -> i32 {
            self.prio
        }

        async fn evaluate(&self, entity: &Item, _ctx: &RequestContext) -> RuleResult {
            if entity.slug == "protected" {
                RuleResult::failed(self.code, "Protected item cannot be deleted")
            } else {
                RuleResult::success()
            }
        }
    }

    #[test]
    fn query_normalization_and_id_generation() {
        let q = CrudQuery {
            page: 0,
            page_size: 999,
            search: Some("  cats ".into()),
        }
        .normalized();
        assert_eq!(q.page, 1);
        assert_eq!(q.page_size, 100);
        assert_eq!(q.search.as_deref(), Some("cats"));

        let s1 = String::generate_id();
        let s2 = String::generate_id();
        assert_ne!(s1, s2);
        let n1 = i32::generate_id();
        let n2 = i32::generate_id();
        assert!(n2 > n1);
    }

    #[tokio::test]
    async fn rule_runner_orders_by_priority_and_short_circuits() {
        let runner = CrudRuleRunner::new()
            .with_before_delete(ProtectedSlugRule {
                prio: 20,
                code: "SECOND",
            })
            .with_before_delete(ProtectedSlugRule {
                prio: 5,
                code: "FIRST",
            });
        let ctx = RequestContext::new("tenant-1", "corr-1", "caus-1").unwrap();
        let err = runner
            .run_before_delete(
                &Item {
                    slug: "protected".into(),
                },
                &ctx,
            )
            .await
            .unwrap_err();
        assert_eq!(err.error_code, "FIRST");
        runner
            .run_before_delete(&Item { slug: "ok".into() }, &ctx)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn closure_rules_and_after_commit_hooks_execute_in_order() {
        use std::sync::{Arc, Mutex};

        let rules = CrudRuleRunner::<Item>::new()
            .check_before_create(1, |entity, _| {
                if entity.slug.is_empty() {
                    RuleResult::failed("EMPTY_SLUG", "Slug required")
                } else {
                    RuleResult::success()
                }
            })
            .check_before_update(1, |current, proposed, _| {
                if current.slug != proposed.slug {
                    RuleResult::failed("IMMUTABLE_SLUG", "Slug cannot change")
                } else {
                    RuleResult::success()
                }
            });

        let ctx = RequestContext::new("tenant-1", "corr-1", "caus-1").unwrap();
        assert_eq!(
            rules
                .run_before_create(
                    &Item {
                        slug: String::new()
                    },
                    &ctx
                )
                .await
                .unwrap_err()
                .error_code,
            "EMPTY_SLUG"
        );
        assert_eq!(
            rules
                .run_before_update(&Item { slug: "a".into() }, &Item { slug: "b".into() }, &ctx,)
                .await
                .unwrap_err()
                .error_code,
            "IMMUTABLE_SLUG"
        );

        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let seen_clone = Arc::clone(&seen);
        let hooks = CrudHookRunner::<Item>::new().with_after_commit_async(move |ev, _| {
            let slug = ev.entity().slug.clone();
            let seen = Arc::clone(&seen_clone);
            async move {
                seen.lock().unwrap().push(slug);
                Ok(())
            }
        });
        hooks
            .notify(
                &CrudEvent::Created(Item {
                    slug: "demo".into(),
                }),
                &ctx,
            )
            .await
            .unwrap();
        assert_eq!(*seen.lock().unwrap(), vec!["demo".to_string()]);
    }
}

use crate::{ErrorEnvelope, RequestContext, ValidationError};
use async_trait::async_trait;
use std::fmt;

/// Represents the outcome of evaluating a business rule.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuleResult {
    pub is_success: bool,
    pub error_code: Option<String>,
    pub message: Option<String>,
    pub status_hint: Option<u16>,
}

impl RuleResult {
    /// Constructs a successful evaluation result.
    pub fn success() -> Self {
        Self {
            is_success: true,
            error_code: None,
            message: None,
            status_hint: None,
        }
    }

    /// Constructs a failed evaluation result with a code and explanation.
    pub fn failed(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            is_success: false,
            error_code: Some(code.into()),
            message: Some(message.into()),
            status_hint: None,
        }
    }

    /// Constructs a failed evaluation result with an HTTP status hint (for example 400, 403, 409).
    pub fn failed_with_status(
        status: u16,
        code: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self {
            is_success: false,
            error_code: Some(code.into()),
            message: Some(message.into()),
            status_hint: Some(status),
        }
    }

    /// Attaches an HTTP status hint to a failed result.
    pub fn with_status(mut self, status: u16) -> Self {
        self.status_hint = Some(status);
        self
    }
}

/// Error returned when one or more business rules fail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BusinessRuleViolation {
    pub error_code: String,
    pub message: String,
    pub status_hint: Option<u16>,
}

impl BusinessRuleViolation {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            error_code: code.into(),
            message: message.into(),
            status_hint: None,
        }
    }

    /// Attaches a suggested HTTP status code (mapped by `clrinf-adapters::AppError`).
    pub fn with_status(mut self, status: u16) -> Self {
        self.status_hint = Some(status);
        self
    }

    /// Converts the violation into a canonical, transport-independent ErrorEnvelope.
    pub fn to_error_envelope(
        &self,
        context: &RequestContext,
    ) -> Result<ErrorEnvelope, ValidationError> {
        ErrorEnvelope::new(context, &self.error_code, &self.message, false)
    }
}

impl fmt::Display for BusinessRuleViolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "business rule violation [{}]: {}",
            self.error_code, self.message
        )
    }
}

impl std::error::Error for BusinessRuleViolation {}

/// Defines an isolated, strongly-typed business rule contract.
/// Rules are deterministic, step-debuggable, and can be evaluated concurrently or in priority sequence.
#[async_trait]
pub trait BusinessRule<TContext>: Send + Sync {
    /// Execution order priority (lower numbers execute first).
    fn priority(&self) -> i32 {
        0
    }

    /// Evaluates the rule against the given context and request metadata.
    async fn evaluate(&self, context: &TContext, request_context: &RequestContext) -> RuleResult;
}

/// Ordered pipeline of business rules for a specific request or entity context.
#[derive(Default)]
pub struct RulePipeline<TContext> {
    rules: Vec<Box<dyn BusinessRule<TContext>>>,
}

impl<TContext: Send + Sync> RulePipeline<TContext> {
    pub fn new() -> Self {
        Self { rules: Vec::new() }
    }

    /// Adds a business rule and sorts the pipeline by rule priority.
    pub fn add_rule(mut self, rule: impl BusinessRule<TContext> + 'static) -> Self {
        self.rules.push(Box::new(rule));
        self.rules.sort_by_key(|r| r.priority());
        self
    }

    /// Adds a synchronous predicate-based rule without defining a dedicated rule struct.
    pub fn check(
        self,
        priority: i32,
        code: impl Into<String>,
        predicate: impl Fn(&TContext, &RequestContext) -> bool + Send + Sync + 'static,
        message: impl Into<String>,
    ) -> Self {
        let code = code.into();
        let message = message.into();
        self.check_result(priority, move |ctx, req_ctx| {
            if predicate(ctx, req_ctx) {
                Ok(())
            } else {
                Err(BusinessRuleViolation::new(code.clone(), message.clone()))
            }
        })
    }

    /// Adds a synchronous predicate-based rule carrying an explicit HTTP status hint.
    pub fn check_with_status(
        self,
        priority: i32,
        status: u16,
        code: impl Into<String>,
        predicate: impl Fn(&TContext, &RequestContext) -> bool + Send + Sync + 'static,
        message: impl Into<String>,
    ) -> Self {
        let code = code.into();
        let message = message.into();
        self.check_result(priority, move |ctx, req_ctx| {
            if predicate(ctx, req_ctx) {
                Ok(())
            } else {
                Err(BusinessRuleViolation::new(code.clone(), message.clone()).with_status(status))
            }
        })
    }

    /// Adds a synchronous closure rule returning `Result<(), BusinessRuleViolation>`.
    pub fn check_result(
        self,
        priority: i32,
        check: impl Fn(&TContext, &RequestContext) -> Result<(), BusinessRuleViolation>
            + Send
            + Sync
            + 'static,
    ) -> Self {
        struct SyncFnRule<F> {
            priority: i32,
            check: F,
        }

        #[async_trait]
        impl<TContext, F> BusinessRule<TContext> for SyncFnRule<F>
        where
            TContext: Send + Sync,
            F: Fn(&TContext, &RequestContext) -> Result<(), BusinessRuleViolation> + Send + Sync,
        {
            fn priority(&self) -> i32 {
                self.priority
            }

            async fn evaluate(
                &self,
                context: &TContext,
                request_context: &RequestContext,
            ) -> RuleResult {
                match (self.check)(context, request_context) {
                    Ok(()) => RuleResult::success(),
                    Err(v) => RuleResult {
                        is_success: false,
                        error_code: Some(v.error_code),
                        message: Some(v.message),
                        status_hint: v.status_hint,
                    },
                }
            }
        }

        self.add_rule(SyncFnRule { priority, check })
    }

    /// Adds an asynchronous closure rule returning `Future<Output = RuleResult>`.
    pub fn check_async<F, Fut>(self, priority: i32, check: F) -> Self
    where
        F: Fn(&TContext, &RequestContext) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = RuleResult> + Send + 'static,
    {
        struct AsyncFnRule<F> {
            priority: i32,
            check: F,
        }

        #[async_trait]
        impl<TContext, F, Fut> BusinessRule<TContext> for AsyncFnRule<F>
        where
            TContext: Send + Sync,
            F: Fn(&TContext, &RequestContext) -> Fut + Send + Sync,
            Fut: std::future::Future<Output = RuleResult> + Send,
        {
            fn priority(&self) -> i32 {
                self.priority
            }

            async fn evaluate(
                &self,
                context: &TContext,
                request_context: &RequestContext,
            ) -> RuleResult {
                (self.check)(context, request_context).await
            }
        }

        self.add_rule(AsyncFnRule { priority, check })
    }

    /// Evaluates all rules sequentially. Halts immediately on the first failure (short-circuit).
    pub async fn evaluate(
        &self,
        context: &TContext,
        request_context: &RequestContext,
    ) -> Result<(), BusinessRuleViolation> {
        for rule in &self.rules {
            let result = rule.evaluate(context, request_context).await;
            if !result.is_success {
                return Err(BusinessRuleViolation {
                    error_code: result.error_code.unwrap_or_else(|| "RULE_VIOLATION".into()),
                    message: result
                        .message
                        .unwrap_or_else(|| "A business rule violation occurred.".into()),
                    status_hint: result.status_hint,
                });
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct SampleInput {
        name: String,
    }

    #[tokio::test]
    async fn closure_pipeline_runs_sync_and_async_in_priority_order() {
        let pipeline = RulePipeline::<SampleInput>::new()
            .check_async(20, |input, _ctx| {
                let len = input.name.len();
                async move {
                    if len < 3 {
                        RuleResult::failed("TOO_SHORT", "Minimum 3 chars")
                    } else {
                        RuleResult::success()
                    }
                }
            })
            .check(
                10,
                "EMPTY_NAME",
                |input, _ctx| !input.name.trim().is_empty(),
                "Name required",
            );

        let req_ctx = RequestContext::new("t1", "c1", "a1").unwrap();
        let err = pipeline
            .evaluate(&SampleInput { name: " ".into() }, &req_ctx)
            .await
            .unwrap_err();
        assert_eq!(err.error_code, "EMPTY_NAME");

        let err2 = pipeline
            .evaluate(&SampleInput { name: "ab".into() }, &req_ctx)
            .await
            .unwrap_err();
        assert_eq!(err2.error_code, "TOO_SHORT");

        pipeline
            .evaluate(
                &SampleInput {
                    name: "valid".into(),
                },
                &req_ctx,
            )
            .await
            .unwrap();

        let status_pipe = RulePipeline::<SampleInput>::new().check_with_status(
            1,
            409,
            "ALREADY_TAKEN",
            |input, _| input.name != "taken",
            "Name is already taken",
        );
        let err3 = status_pipe
            .evaluate(
                &SampleInput {
                    name: "taken".into(),
                },
                &req_ctx,
            )
            .await
            .unwrap_err();
        assert_eq!(err3.error_code, "ALREADY_TAKEN");
        assert_eq!(err3.status_hint, Some(409));
    }
}

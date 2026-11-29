use crate::{
    health::health_router_at,
    http::{context_middleware_with, ContextConfig},
    security::no_store_middleware,
};
use axum::{extract::DefaultBodyLimit, middleware, Router};
use clrinf_core::health::HealthProbe;
use std::sync::Arc;
use tokio::net::TcpListener;

/// Resolves when `Ctrl+C` (or `SIGTERM` on Unix) is received, enabling graceful HTTP shutdown.
pub async fn graceful_shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        } else {
            std::future::pending::<()>().await;
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => {}
        () = terminate => {}
    }
}

/// Thin composition builder wiring health probes, [`ContextConfig`], request body size limits,
/// optional `no-store` headers, and graceful shutdown onto an Axum [`Router`].
pub struct ServiceBuilder {
    router: Router,
    health_path: String,
    health_probes: Vec<Arc<dyn HealthProbe>>,
    context_config: Option<ContextConfig>,
    body_limit_bytes: Option<usize>,
    no_store: bool,
}

impl Default for ServiceBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl ServiceBuilder {
    pub fn new() -> Self {
        Self {
            router: Router::new(),
            health_path: "/health".into(),
            health_probes: Vec::new(),
            context_config: None,
            body_limit_bytes: None,
            no_store: false,
        }
    }

    pub fn with_router(mut self, router: Router) -> Self {
        self.router = router;
        self
    }

    pub fn with_health_probes(mut self, probes: Vec<Arc<dyn HealthProbe>>) -> Self {
        self.health_probes = probes;
        self
    }

    pub fn with_health_path(mut self, path: impl Into<String>) -> Self {
        self.health_path = path.into();
        self
    }

    pub fn with_context(mut self, config: ContextConfig) -> Self {
        self.context_config = Some(config);
        self
    }

    pub fn with_body_limit(mut self, max_bytes: usize) -> Self {
        self.body_limit_bytes = Some(max_bytes);
        self
    }

    pub fn with_no_store(mut self, enabled: bool) -> Self {
        self.no_store = enabled;
        self
    }

    pub fn build(self) -> Router {
        let mut router = self.router;
        if !self.health_probes.is_empty() {
            router = router.merge(health_router_at(&self.health_path, self.health_probes));
        }
        if let Some(limit) = self.body_limit_bytes {
            router = router.layer(DefaultBodyLimit::max(limit));
        }
        if let Some(ctx_cfg) = self.context_config {
            router = router.layer(middleware::from_fn_with_state(
                ctx_cfg,
                context_middleware_with,
            ));
        }
        if self.no_store {
            router = router.layer(middleware::from_fn(no_store_middleware));
        }
        router
    }

    pub async fn serve(self, listener: TcpListener) -> std::io::Result<()> {
        let router = self.build();
        axum::serve(listener, router)
            .with_graceful_shutdown(graceful_shutdown_signal())
            .await
    }
}

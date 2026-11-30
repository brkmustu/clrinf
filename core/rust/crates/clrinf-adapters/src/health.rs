use crate::http::preserve_error_body;
use axum::{
    Json, Router,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
};
use clrinf_core::health::{HealthProbe, HealthState, ProbeReport};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// Aggregated readiness/health response returned by [`health_router`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HealthSummary {
    pub status: HealthState,
    pub checks: Vec<ProbeReport>,
}

async fn health_handler(State(probes): State<Vec<Arc<dyn HealthProbe>>>) -> Response {
    let mut checks = Vec::with_capacity(probes.len());
    let mut overall = HealthState::Healthy;

    for probe in &probes {
        let report = probe.check().await;
        match report.state {
            HealthState::Unhealthy => overall = HealthState::Unhealthy,
            HealthState::Degraded if overall == HealthState::Healthy => {
                overall = HealthState::Degraded;
            }
            _ => {}
        }
        checks.push(report);
    }

    let status = match overall {
        HealthState::Healthy => StatusCode::OK,
        HealthState::Degraded | HealthState::Unhealthy => StatusCode::SERVICE_UNAVAILABLE,
    };
    let summary = HealthSummary {
        status: overall,
        checks,
    };
    preserve_error_body((status, Json(summary)).into_response())
}

/// Mounts a unified `/health` endpoint backed by the given [`HealthProbe`] implementations.
pub fn health_router(probes: Vec<Arc<dyn HealthProbe>>) -> Router {
    health_router_at("/health", probes)
}

/// Mounts a unified health endpoint at a custom path (preserving `503` JSON payloads inside
/// [`crate::context_middleware_with`]).
pub fn health_router_at(path: &str, probes: Vec<Arc<dyn HealthProbe>>) -> Router {
    Router::new()
        .route(path, get(health_handler))
        .with_state(probes)
}

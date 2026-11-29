use crate::AppError;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// Reusable concurrency limiter returning [`AppError::RateLimited`] (`429`) with optional
/// `Retry-After` when capacity is saturated or acquisition times out (ideal for expensive crypto
/// such as Argon2id or CPU-bound handlers).
#[derive(Clone)]
pub struct ConcurrencyGuard {
    semaphore: Arc<Semaphore>,
    wait_timeout: Duration,
    retry_after_secs: Option<u64>,
    error_code: String,
    message: String,
}

impl ConcurrencyGuard {
    pub fn new(max_concurrent: usize) -> Self {
        Self {
            semaphore: Arc::new(Semaphore::new(max_concurrent.max(1))),
            wait_timeout: Duration::ZERO,
            retry_after_secs: Some(1),
            error_code: "RATE_LIMITED".into(),
            message: "Too many concurrent requests; retry shortly".into(),
        }
    }

    pub fn with_wait_timeout(mut self, timeout: Duration) -> Self {
        self.wait_timeout = timeout;
        self
    }

    pub fn with_retry_after_secs(mut self, secs: u64) -> Self {
        self.retry_after_secs = Some(secs);
        self
    }

    pub fn with_error_code(mut self, code: impl Into<String>, message: impl Into<String>) -> Self {
        self.error_code = code.into();
        self.message = message.into();
        self
    }

    pub fn available_permits(&self) -> usize {
        self.semaphore.available_permits()
    }

    pub fn try_acquire(&self) -> Result<OwnedSemaphorePermit, AppError> {
        Arc::clone(&self.semaphore)
            .try_acquire_owned()
            .map_err(|_| {
                AppError::too_many_requests_code(
                    self.error_code.clone(),
                    self.message.clone(),
                    self.retry_after_secs,
                )
            })
    }

    pub async fn acquire(&self) -> Result<OwnedSemaphorePermit, AppError> {
        if self.wait_timeout.is_zero() {
            return self.try_acquire();
        }
        match tokio::time::timeout(
            self.wait_timeout,
            Arc::clone(&self.semaphore).acquire_owned(),
        )
        .await
        {
            Ok(Ok(permit)) => Ok(permit),
            Ok(Err(_)) | Err(_) => Err(AppError::too_many_requests_code(
                self.error_code.clone(),
                self.message.clone(),
                self.retry_after_secs,
            )),
        }
    }
}

/// RAII permit released automatically when a keyed connection (e.g. WebSocket per-user/device)
/// drops.
pub struct KeyedConnectionPermit {
    counts: Arc<Mutex<HashMap<String, usize>>>,
    key: String,
}

impl Drop for KeyedConnectionPermit {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.counts.lock() {
            if let Some(count) = guard.get_mut(&self.key) {
                if *count <= 1 {
                    guard.remove(&self.key);
                } else {
                    *count -= 1;
                }
            }
        }
    }
}

/// Per-key active connection quota tracker (e.g. max concurrent WebSocket connections per user or
/// device).
#[derive(Clone, Default)]
pub struct KeyedConnectionLimiter {
    counts: Arc<Mutex<HashMap<String, usize>>>,
}

impl KeyedConnectionLimiter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn active_count(&self, key: &str) -> usize {
        self.counts
            .lock()
            .map(|g| g.get(key).copied().unwrap_or(0))
            .unwrap_or(0)
    }

    pub fn try_acquire(
        &self,
        key: impl Into<String>,
        max_per_key: usize,
    ) -> Result<KeyedConnectionPermit, AppError> {
        if max_per_key == 0 {
            return Err(AppError::too_many_requests_code(
                "CONNECTION_LIMIT_EXCEEDED",
                "Connection limit exceeded",
                Some(1),
            ));
        }
        let key = key.into();
        let mut guard = self
            .counts
            .lock()
            .map_err(|_| AppError::Internal("Connection limiter lock poisoned".into()))?;
        let current = guard.get(&key).copied().unwrap_or(0);
        if current >= max_per_key {
            return Err(AppError::too_many_requests_code(
                "CONNECTION_LIMIT_EXCEEDED",
                "Too many active connections for key",
                Some(1),
            ));
        }
        guard.insert(key.clone(), current + 1);
        Ok(KeyedConnectionPermit {
            counts: Arc::clone(&self.counts),
            key,
        })
    }
}

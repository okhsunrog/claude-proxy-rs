//! Bounds how many request bytes may be parsed and transformed at once.
//!
//! A parsed JSON body costs up to ~4x its wire size for typical agent
//! transcripts (15x for many tiny blocks), and preparation briefly holds the
//! parsed body next to its serialized form. Concurrent large requests can
//! therefore exhaust the service's memory limit, which kills every in-flight
//! stream. Permits are weighted by `Content-Length` and held only for that
//! short phase: handlers release them once the parsed body has been freed,
//! before waiting on upstream, so long generations never hold budget.
use std::sync::{Arc, Mutex};

use axum::{
    extract::{FromRequestParts, Request, State},
    http::{Method, header::CONTENT_LENGTH, request::Parts},
    middleware::Next,
    response::Response,
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

const UNIT: usize = 1024;

pub struct BodyBudget {
    semaphore: Arc<Semaphore>,
    /// One request never waits for more than the whole budget: an oversized
    /// body is admitted alone instead of deadlocking.
    max_units: u32,
    /// Charged when a request has no Content-Length (chunked uploads).
    unknown_units: u32,
}

impl BodyBudget {
    /// `budget_bytes` of concurrently parsed bodies; `body_limit` is the largest
    /// body the router accepts, charged for requests of unknown length.
    pub fn new(budget_bytes: usize, body_limit: usize) -> Self {
        let max_units = u32::try_from(budget_bytes.div_ceil(UNIT))
            .unwrap_or(u32::MAX)
            .max(1);
        Self {
            semaphore: Arc::new(Semaphore::new(max_units as usize)),
            max_units,
            unknown_units: Self::units(body_limit, max_units),
        }
    }

    fn units(bytes: usize, max_units: u32) -> u32 {
        u32::try_from(bytes.div_ceil(UNIT))
            .unwrap_or(u32::MAX)
            .clamp(1, max_units)
    }

    async fn acquire(&self, content_length: Option<usize>) -> OwnedSemaphorePermit {
        let units =
            content_length.map_or(self.unknown_units, |len| Self::units(len, self.max_units));
        self.semaphore
            .clone()
            .acquire_many_owned(units)
            .await
            .expect("body budget semaphore is never closed")
    }
}

/// Handle to the request's budget share. Cloning shares the same permit;
/// it is returned on [`BodyPermit::release`] or when the last handle drops.
/// Extracting it never fails: without the middleware it holds nothing.
#[derive(Clone, Default)]
pub struct BodyPermit(Arc<Mutex<Option<OwnedSemaphorePermit>>>);

impl BodyPermit {
    /// Call once the parsed request body has been freed.
    pub fn release(&self) {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
    }
}

impl<S: Send + Sync> FromRequestParts<S> for BodyPermit {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Self::Rejection> {
        Ok(parts.extensions.get::<Self>().cloned().unwrap_or_default())
    }
}

/// Acquire budget before the body is read, so buffering it is covered too.
pub async fn middleware(
    State(budget): State<Arc<BodyBudget>>,
    mut request: Request,
    next: Next,
) -> Response {
    if request.method() != Method::POST {
        return next.run(request).await;
    }
    let content_length = request
        .headers()
        .get(CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<usize>().ok());
    let permit = budget.acquire(content_length).await;
    request
        .extensions_mut()
        .insert(BodyPermit(Arc::new(Mutex::new(Some(permit)))));
    next.run(request).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn weights_by_length_admits_oversized_alone_and_releases_early() {
        let budget = BodyBudget::new(10 * UNIT, 100 * UNIT);
        let large = budget.acquire(Some(8 * UNIT)).await;
        assert_eq!(budget.semaphore.available_permits(), 2);
        // A request larger than the whole budget waits for all of it, then runs alone.
        let oversized = budget.acquire(Some(1000 * UNIT));
        tokio::pin!(oversized);
        assert!(futures_util::poll!(&mut oversized).is_pending());
        let permit = BodyPermit(Arc::new(Mutex::new(Some(large))));
        let handle = permit.clone();
        drop(permit);
        assert!(futures_util::poll!(&mut oversized).is_pending());
        handle.release();
        let oversized = oversized.await;
        assert_eq!(budget.semaphore.available_permits(), 0);
        drop(oversized);
        // Unknown length is charged as the largest accepted body (clamped).
        let unknown = budget.acquire(None).await;
        assert_eq!(budget.semaphore.available_permits(), 0);
        drop(unknown);
        let small = budget.acquire(Some(1)).await;
        assert_eq!(budget.semaphore.available_permits(), 9);
        drop(small);
    }
}

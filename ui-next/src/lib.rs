//! Spike: a server-rendered admin UI on Topcoat that ships inside the proxy binary.
//!
//! The host application mounts two axum routers:
//!
//! - [`pages`] serves the Topcoat pages and Topcoat's own endpoints. The host
//!   wraps it in its authentication.
//! - [`assets`] serves the stylesheet, scripts, and fonts from memory. These
//!   are public, like the files of the current admin UI.
//!
//! Topcoat normally reads its asset bundle from a directory next to the
//! executable. Here it only resolves asset URLs from a manifest compiled into
//! the binary, and memory-serve serves the files, which `build.rs` embeds.

mod app;
pub mod chart;
// Registry components are copied in full, including parts the pages do not use.
#[allow(dead_code)]
mod components;
pub mod data;
pub mod format;

use std::sync::Arc;

use memory_serve::CacheControl;
use topcoat::router::tower::TowerService;

pub use crate::app::{ASSETS_PATH, router as app_router};
use crate::data::UsageSource;

/// Where `ui-next-bundle` writes the asset bundle and the build script reads it.
pub const BUNDLE_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/dist");

/// Serves the pages under `/admin/next` and Topcoat's endpoints under `/_topcoat`.
///
/// Topcoat generates the `/_topcoat` paths itself, for font stylesheets today
/// and for shards and procedures once pages use them. Those endpoints do not
/// run page or layout guards, so authentication belongs on this whole router.
///
/// The routes must be merged at the root: Topcoat matches and generates full
/// paths, which a nested axum router would strip.
pub fn pages<S>(source: Arc<dyn UsageSource>) -> axum::Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    let service = TowerService::new(app::router(source));
    axum::Router::new()
        .route_service("/admin/next/{*path}", service.clone())
        .route_service("/_topcoat/{*path}", service)
}

/// Serves the bundled files under [`ASSETS_PATH`].
///
/// # Panics
///
/// Panics if the build script embedded no bundle directory.
pub fn assets<S>() -> axum::Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    let files = memory_serve::load!()
        .index_file(None)
        // File names carry a content hash, so a URL never changes its content.
        .cache_control(CacheControl::Long)
        .into_router();
    axum::Router::new().nest(ASSETS_PATH, files)
}

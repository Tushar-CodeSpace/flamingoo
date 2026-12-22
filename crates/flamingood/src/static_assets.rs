//! Static UI serving with SPA `index.html` fallback.

use std::path::Path;

use axum::Router;
use tower_http::services::{ServeDir, ServeFile};

pub fn attach_static_ui<S>(router: Router<S>, dist_dir: &Path) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    if dist_dir.join("index.html").exists() {
        let serve_dir =
            ServeDir::new(dist_dir).not_found_service(ServeFile::new(dist_dir.join("index.html")));
        router.fallback_service(serve_dir)
    } else {
        router
    }
}

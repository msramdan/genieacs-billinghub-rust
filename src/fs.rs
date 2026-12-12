//! Firmware file server (target of Download RPC URLs).

use crate::app::App;
use crate::nbi::safe_name;
use axum::extract::{Path, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use std::sync::Arc;

pub fn router(app: Arc<App>) -> Router {
    Router::new().route("/{name}", get(serve_file)).with_state(app)
}

async fn serve_file(State(app): State<Arc<App>>, Path(name): Path<String>) -> Response {
    let Some(n) = safe_name(&name) else { return StatusCode::BAD_REQUEST.into_response() };
    match tokio::fs::read(std::path::Path::new(&app.cfg.files_dir).join(n)).await {
        Ok(bytes) => ([(header::CONTENT_TYPE, "application/octet-stream")], bytes).into_response(),
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

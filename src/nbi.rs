//! Northbound REST API, compatible with the GenieACS NBI subset used by billing systems.

use crate::app::App;
use crate::query;
use crate::tasks;
use crate::util::{basic_auth_ok, parse_query, qget};
use axum::body::Bytes;
use axum::extract::{Path, RawQuery, Request, State};
use axum::http::{header, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use serde_json::{json, Value};
use std::sync::Arc;

pub fn router(app: Arc<App>) -> Router {
    Router::new()
        .route("/devices", get(list_devices))
        .route("/devices/", get(list_devices))
        .route("/devices/{id}", delete(delete_device))
        .route("/devices/{id}/tasks", post(post_task))
        .route("/devices/{id}/tags/{tag}", post(add_tag).delete(remove_tag))
        .route("/tasks", get(list_tasks))
        .route("/tasks/{id}", delete(delete_task))
        .route("/tasks/{id}/retry", post(retry_task))
        .route("/faults", get(list_faults))
        .route("/faults/{id}", delete(delete_fault))
        .route("/files", get(list_files))
        .route("/files/{name}", put(put_file).delete(delete_file))
        .route("/presets", get(empty_list))
        .route("/provisions", get(empty_list))
        .route("/virtual_parameters", get(empty_list))
        .route("/health", get(health))
        .layer(middleware::from_fn_with_state(app.clone(), auth))
        .with_state(app)
}

async fn auth(State(app): State<Arc<App>>, req: Request, next: Next) -> Response {
    if app.cfg.nbi_username.is_empty() {
        return next.run(req).await;
    }
    let h = req.headers().get(header::AUTHORIZATION).and_then(|v| v.to_str().ok());
    if basic_auth_ok(h, &app.cfg.nbi_username, &app.cfg.nbi_password) {
        next.run(req).await
    } else {
        (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, "Basic realm=\"BillingHub ACS NBI\"")],
            "Unauthorized",
        )
            .into_response()
    }
}

fn err(code: StatusCode, msg: impl Into<String>) -> Response {
    (code, Json(json!({"error": msg.into()}))).into_response()
}

/// Shared device search used by NBI and UI.
pub fn search_devices(app: &App, q: &Value, projection: Option<&[String]>, sort: Option<&Value>, skip: usize, limit: Option<usize>) -> (usize, Vec<Value>) {
    let mut paths = Vec::new();
    query::referenced_paths(q, &mut paths);
    let pmap = app.db.params_for_paths(&paths);
    let mut devs: Vec<_> = app.db.list_devices().into_iter().filter(|d| query::eval(q, d, &pmap)).collect();
    if let Some(Value::Object(s)) = sort {
        if let Some((k, dir)) = s.iter().next() {
            let desc = dir.as_i64().unwrap_or(1) < 0;
            match k.as_str() {
                "_lastInform" => devs.sort_by_key(|d| d.last_inform),
                "_registered" => devs.sort_by_key(|d| d.registered),
                "_lastBoot" => devs.sort_by_key(|d| d.last_boot),
                "_deviceId._SerialNumber" => devs.sort_by(|a, b| a.serial.cmp(&b.serial)),
                _ => devs.sort_by(|a, b| a.id.cmp(&b.id)),
            }
            if desc {
                devs.reverse();
            }
        }
    }
    let total = devs.len();
    let page = devs.into_iter().skip(skip).take(limit.unwrap_or(usize::MAX));
    let docs = page
        .map(|d| {
            let params = app.db.get_params(&d.id);
            query::device_doc(&d, &params, projection)
        })
        .collect();
    (total, docs)
}

async fn list_devices(State(app): State<Arc<App>>, RawQuery(raw): RawQuery) -> Response {
    let q = parse_query(raw.as_deref());
    let query: Value = match qget(&q, "query").filter(|s| !s.is_empty()) {
        Some(s) => match serde_json::from_str(s) {
            Ok(v) => v,
            Err(e) => return err(StatusCode::BAD_REQUEST, format!("invalid query JSON: {e}")),
        },
        None => json!({}),
    };
    let projection: Option<Vec<String>> = qget(&q, "projection")
        .filter(|s| !s.is_empty())
        .map(|s| s.split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect());
    let sort: Option<Value> = qget(&q, "sort").and_then(|s| serde_json::from_str(s).ok());
    let skip = qget(&q, "skip").and_then(|s| s.parse().ok()).unwrap_or(0);
    let limit = qget(&q, "limit").and_then(|s| s.parse().ok());
    let app2 = app.clone();
    let (total, docs) = tokio::task::spawn_blocking(move || {
        search_devices(&app2, &query, projection.as_deref(), sort.as_ref(), skip, limit)
    })
    .await
    .unwrap_or((0, vec![]));
    let mut r = Json(docs).into_response();
    if let Ok(v) = HeaderValue::from_str(&total.to_string()) {
        r.headers_mut().insert("total", v);
    }
    r
}

async fn delete_device(State(app): State<Arc<App>>, Path(id): Path<String>) -> Response {
    if app.db.delete_device(&id) {
        StatusCode::OK.into_response()
    } else {
        err(StatusCode::NOT_FOUND, "device not found")
    }
}

async fn post_task(State(app): State<Arc<App>>, Path(id): Path<String>, RawQuery(raw): RawQuery, body: Bytes) -> Response {
    let q = parse_query(raw.as_deref());
    let payload: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => return err(StatusCode::BAD_REQUEST, format!("invalid task JSON: {e}")),
    };
    let cr = qget(&q, "connection_request").is_some();
    let timeout = qget(&q, "timeout").and_then(|s| s.parse().ok());
    let (code, body) = tasks::create_task(&app, &id, payload, cr, timeout).await;
    (code, Json(body)).into_response()
}

async fn add_tag(State(app): State<Arc<App>>, Path((id, tag)): Path<(String, String)>) -> Response {
    let Some(d) = app.db.get_device(&id) else { return err(StatusCode::NOT_FOUND, "device not found") };
    let mut tags = d.tags;
    if !tags.contains(&tag) {
        tags.push(tag);
    }
    app.db.set_tags(&id, &tags);
    StatusCode::OK.into_response()
}

async fn remove_tag(State(app): State<Arc<App>>, Path((id, tag)): Path<(String, String)>) -> Response {
    let Some(d) = app.db.get_device(&id) else { return err(StatusCode::NOT_FOUND, "device not found") };
    let tags: Vec<String> = d.tags.into_iter().filter(|t| t != &tag).collect();
    app.db.set_tags(&id, &tags);
    StatusCode::OK.into_response()
}

async fn list_tasks(State(app): State<Arc<App>>, RawQuery(raw): RawQuery) -> Response {
    let q = parse_query(raw.as_deref());
    let device = qget(&q, "query")
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .and_then(|v| v.get("device").and_then(|d| d.as_str()).map(String::from));
    let limit = qget(&q, "limit").and_then(|s| s.parse().ok()).unwrap_or(500);
    let list: Vec<Value> = app.db.list_tasks(device.as_deref(), limit).iter().map(tasks::task_json).collect();
    Json(list).into_response()
}

async fn delete_task(State(app): State<Arc<App>>, Path(id): Path<i64>) -> Response {
    if app.db.delete_task(id) { StatusCode::OK.into_response() } else { err(StatusCode::NOT_FOUND, "task not found") }
}

async fn retry_task(State(app): State<Arc<App>>, Path(id): Path<i64>) -> Response {
    if app.db.retry_task(id) { StatusCode::OK.into_response() } else { err(StatusCode::NOT_FOUND, "task not found") }
}

async fn list_faults(State(app): State<Arc<App>>, RawQuery(raw): RawQuery) -> Response {
    let q = parse_query(raw.as_deref());
    let device = qget(&q, "query")
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .and_then(|v| v.get("device").and_then(|d| d.as_str()).map(String::from));
    let list: Vec<Value> = app
        .db
        .list_faults(device.as_deref(), 1000)
        .into_iter()
        .map(|f| {
            json!({"_id": f.id.to_string(), "device": f.device_id, "channel": f.channel, "code": f.code,
                   "message": f.message, "detail": f.detail, "timestamp": crate::util::iso(f.ts)})
        })
        .collect();
    Json(list).into_response()
}

async fn delete_fault(State(app): State<Arc<App>>, Path(id): Path<i64>) -> Response {
    if app.db.delete_fault(id) { StatusCode::OK.into_response() } else { err(StatusCode::NOT_FOUND, "fault not found") }
}

pub fn safe_name(name: &str) -> Option<&str> {
    let ok = !name.is_empty() && !name.contains(['/', '\\']) && name != "." && name != ".." && !name.starts_with('.');
    ok.then_some(name)
}

async fn list_files(State(app): State<Arc<App>>) -> Response {
    let mut out = Vec::new();
    if let Ok(rd) = std::fs::read_dir(&app.cfg.files_dir) {
        for e in rd.flatten() {
            if let Ok(m) = e.metadata() {
                if m.is_file() {
                    out.push(json!({"_id": e.file_name().to_string_lossy(), "length": m.len()}));
                }
            }
        }
    }
    Json(out).into_response()
}

async fn put_file(State(app): State<Arc<App>>, Path(name): Path<String>, body: Bytes) -> Response {
    let Some(n) = safe_name(&name) else { return err(StatusCode::BAD_REQUEST, "invalid file name") };
    let path = std::path::Path::new(&app.cfg.files_dir).join(n);
    match tokio::fs::write(&path, &body).await {
        Ok(()) => StatusCode::OK.into_response(),
        Err(e) => err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn delete_file(State(app): State<Arc<App>>, Path(name): Path<String>) -> Response {
    let Some(n) = safe_name(&name) else { return err(StatusCode::BAD_REQUEST, "invalid file name") };
    match tokio::fs::remove_file(std::path::Path::new(&app.cfg.files_dir).join(n)).await {
        Ok(()) => StatusCode::OK.into_response(),
        Err(_) => err(StatusCode::NOT_FOUND, "file not found"),
    }
}

async fn empty_list() -> Response {
    Json(json!([])).into_response()
}

async fn health(State(app): State<Arc<App>>) -> Response {
    let (total, on15, _, _) = app.db.stats(crate::util::now_ms());
    Json(json!({
        "status": "ok",
        "version": env!("CARGO_PKG_VERSION"),
        "devices": total,
        "online15m": on15,
        "sessions": app.sessions.lock().len(),
        "uptimeSecs": app.started.elapsed().as_secs(),
    }))
    .into_response()
}

//! Admin web UI: a single embedded page plus a small JSON API behind a session cookie.

use crate::app::App;
use crate::tasks;
use crate::util::{iso, now_ms, parse_query, qget, rand_hex, secure_eq};
use axum::body::Bytes;
use axum::extract::{Path, RawQuery, Request, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;

const INDEX: &str = include_str!("../web/index.html");
const TOKEN_TTL_MS: i64 = 12 * 3600 * 1000;
const ONLINE_MS: i64 = 15 * 60 * 1000;
const IDLE_MS: i64 = 24 * 3600 * 1000;

pub fn router(app: Arc<App>) -> Router {
    let api = Router::new()
        .route("/me", get(me))
        .route("/stats", get(stats))
        .route("/devices", get(devices))
        .route("/devices/{id}", get(device).delete(delete_device))
        .route("/devices/{id}/tasks", post(post_task))
        .route("/devices/{id}/tags", post(add_tag))
        .route("/devices/{id}/tags/{tag}", delete(remove_tag))
        .route("/tasks", get(list_tasks))
        .route("/tasks/{id}", delete(delete_task))
        .route("/tasks/{id}/retry", post(retry_task))
        .route("/faults", get(list_faults))
        .route("/faults/{id}", delete(delete_fault))
        .route("/logout", post(logout))
        .layer(middleware::from_fn_with_state(app.clone(), require_login));
    Router::new()
        .route("/", get(index))
        .route("/api/login", post(login))
        .route("/api/session", get(session))
        .nest("/api", api)
        .with_state(app)
}

async fn index() -> Response {
    // BH_WEB_DIR=./web serves the page from disk (UI development without rebuilding)
    let page = match std::env::var("BH_WEB_DIR") {
        Ok(dir) => std::fs::read_to_string(std::path::Path::new(&dir).join("index.html")).unwrap_or_else(|_| INDEX.into()),
        Err(_) => INDEX.to_string(),
    };
    (
        [
            (header::CACHE_CONTROL, "no-cache"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::X_FRAME_OPTIONS, "DENY"),
        ],
        Html(page),
    )
        .into_response()
}

fn token_of(h: &HeaderMap) -> Option<String> {
    h.get_all(header::COOKIE).iter().find_map(|v| {
        v.to_str().ok()?.split(';').find_map(|kv| {
            let (k, v) = kv.trim().split_once('=')?;
            (k == "bhui").then(|| v.to_string())
        })
    })
}

fn logged_in(app: &App, h: &HeaderMap) -> bool {
    token_of(h)
        .map(|t| app.ui_tokens.lock().get(&t).map(|exp| *exp > now_ms()).unwrap_or(false))
        .unwrap_or(false)
}

async fn session(State(app): State<Arc<App>>, headers: HeaderMap) -> Json<Value> {
    Json(json!({"auth": logged_in(&app, &headers), "version": env!("CARGO_PKG_VERSION")}))
}

async fn require_login(State(app): State<Arc<App>>, req: Request, next: Next) -> Response {
    if logged_in(&app, req.headers()) {
        next.run(req).await
    } else {
        (StatusCode::UNAUTHORIZED, Json(json!({"error": "login required"}))).into_response()
    }
}

async fn login(State(app): State<Arc<App>>, body: Bytes) -> Response {
    let v: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let u = v.get("username").and_then(|x| x.as_str()).unwrap_or("");
    let p = v.get("password").and_then(|x| x.as_str()).unwrap_or("");
    let user_ok = secure_eq(u, &app.cfg.admin_username);
    let pass_ok = secure_eq(p, &app.cfg.admin_password);
    if !(user_ok && pass_ok) {
        tokio::time::sleep(std::time::Duration::from_millis(600)).await;
        return (StatusCode::UNAUTHORIZED, Json(json!({"error": "Username atau password salah"}))).into_response();
    }
    let t = rand_hex(24);
    app.ui_tokens.lock().insert(t.clone(), now_ms() + TOKEN_TTL_MS);
    (
        [(header::SET_COOKIE, format!("bhui={t}; Path=/; HttpOnly; SameSite=Strict; Max-Age=43200"))],
        Json(json!({"ok": true, "username": u})),
    )
        .into_response()
}

async fn logout(State(app): State<Arc<App>>, headers: HeaderMap) -> Response {
    if let Some(t) = token_of(&headers) {
        app.ui_tokens.lock().remove(&t);
    }
    ([(header::SET_COOKIE, "bhui=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0")], Json(json!({"ok": true})))
        .into_response()
}

async fn me(State(app): State<Arc<App>>) -> Json<Value> {
    Json(json!({
        "username": app.cfg.admin_username,
        "version": env!("CARGO_PKG_VERSION"),
        "listen": {"cwmp": app.cfg.cwmp_listen, "nbi": app.cfg.nbi_listen, "ui": app.cfg.ui_listen, "fs": app.cfg.fs_listen},
        "nbiAuth": !app.cfg.nbi_username.is_empty(),
        "cwmpAuth": !app.cfg.cwmp_username.is_empty(),
        "acsUrl": app.cfg.acs_url,
        "crManaged": !app.cfg.cr_username.is_empty(),
        "informInterval": app.cfg.periodic_inform_interval,
        "db": app.cfg.db_path,
    }))
}

async fn stats(State(app): State<Arc<App>>) -> Json<Value> {
    let now = now_ms();
    let app2 = app.clone();
    let (counts, beats, models) = tokio::task::spawn_blocking(move || {
        let counts = app2.db.stats(now);
        let devs = app2.db.list_devices();
        // 48 buckets x 30 min = last 24 h of informs, oldest first
        let mut beats = vec![0u32; 48];
        let mut models: HashMap<String, u32> = HashMap::new();
        for d in &devs {
            let age = now - d.last_inform;
            if (0..IDLE_MS).contains(&age) {
                let b = (age / (30 * 60 * 1000)) as usize;
                beats[47 - b.min(47)] += 1;
            }
            let label = if d.product_class.is_empty() { d.oui.clone() } else { d.product_class.clone() };
            *models.entry(label).or_default() += 1;
        }
        let mut models: Vec<(String, u32)> = models.into_iter().collect();
        models.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        (counts, beats, models)
    })
    .await
    .unwrap_or(((0, 0, 0, 0), vec![0; 48], vec![]));
    let (total, on15, on1h, on24h) = counts;
    Json(json!({
        "total": total,
        "online": on15,
        "online1h": on1h,
        "online24h": on24h,
        "pendingTasks": app.db.count_pending_tasks(),
        "faults": app.db.count_faults(),
        "sessions": app.sessions.lock().len(),
        "uptime": app.started.elapsed().as_secs(),
        "version": env!("CARGO_PKG_VERSION"),
        "heartbeat": beats,
        "models": models.iter().take(8).map(|(m, c)| json!({"name": m, "count": c})).collect::<Vec<_>>(),
        "now": iso(now),
    }))
}

/// Pick summary values out of (path, value) rows, preferring the lowest instance numbers.
fn summarize(mut rows: Vec<(String, String)>) -> Value {
    rows.sort();
    let pick = |pred: &dyn Fn(&str) -> bool| rows.iter().find(|(p, _)| pred(p)).map(|(_, v)| v.clone());
    let ssids: Vec<String> = rows
        .iter()
        .filter(|(p, _)| p.ends_with(".SSID") && (p.contains("WLANConfiguration.") || p.contains("WiFi.SSID.")))
        .map(|(_, v)| v.clone())
        .take(2)
        .collect();
    json!({
        "pppoe": pick(&|p| p.ends_with(".Username") && (p.contains("WANPPPConnection.") || p.contains("PPP.Interface."))),
        "wanIp": pick(&|p| p.contains("WANPPPConnection.") && p.ends_with("ExternalIPAddress"))
            .or_else(|| pick(&|p| p.ends_with("ExternalIPAddress") && !p.contains("0.0.0.0")))
            .or_else(|| pick(&|p| p.contains("IPv4Address.") && p.ends_with(".IPAddress"))),
        "ssid": ssids,
        "firmware": pick(&|p| p.ends_with("DeviceInfo.SoftwareVersion")),
        "uptime": pick(&|p| p.ends_with("DeviceInfo.UpTime")).and_then(|v| v.parse::<u64>().ok()),
        "rxPower": pick(&|p| p.ends_with(".RXPower")),
    })
}

fn device_brief(d: &crate::db::DeviceRow, summary: Value, now: i64) -> Value {
    let age = now - d.last_inform;
    let state = if age < ONLINE_MS { "online" } else if age < IDLE_MS { "idle" } else { "offline" };
    let mut v = json!({
        "id": d.id, "serial": d.serial, "oui": d.oui, "productClass": d.product_class,
        "manufacturer": d.manufacturer, "ip": d.ip, "tags": d.tags, "state": state,
        "lastInform": iso(d.last_inform), "registered": iso(d.registered),
        "lastBoot": if d.last_boot > 0 { json!(iso(d.last_boot)) } else { Value::Null },
        "root": d.root,
    });
    if let (Value::Object(m), Value::Object(s)) = (&mut v, summary) {
        m.extend(s);
    }
    v
}

async fn devices(State(app): State<Arc<App>>, RawQuery(raw): RawQuery) -> Json<Value> {
    let q = parse_query(raw.as_deref());
    let search = qget(&q, "q").unwrap_or("").trim().to_lowercase();
    let state = qget(&q, "state").unwrap_or("").to_string();
    let tag = qget(&q, "tag").unwrap_or("").to_string();
    let page: usize = qget(&q, "page").and_then(|s| s.parse().ok()).unwrap_or(1).max(1);
    let size: usize = qget(&q, "size").and_then(|s| s.parse().ok()).unwrap_or(50).clamp(1, 200);
    let app2 = app.clone();
    let out = tokio::task::spawn_blocking(move || {
        let now = now_ms();
        let hits = if search.is_empty() { Default::default() } else { app2.db.search_values(&search) };
        let all = app2.db.list_devices();
        let mut counts = HashMap::from([("online", 0), ("idle", 0), ("offline", 0)]);
        let filtered: Vec<_> = all
            .into_iter()
            .filter(|d| {
                search.is_empty()
                    || d.id.to_lowercase().contains(&search)
                    || d.serial.to_lowercase().contains(&search)
                    || d.ip.contains(&search)
                    || d.product_class.to_lowercase().contains(&search)
                    || d.tags.iter().any(|t| t.to_lowercase().contains(&search))
                    || hits.contains(&d.id)
            })
            .filter(|d| tag.is_empty() || d.tags.contains(&tag))
            .filter(|d| {
                let age = now - d.last_inform;
                let s = if age < ONLINE_MS { "online" } else if age < IDLE_MS { "idle" } else { "offline" };
                *counts.get_mut(s).unwrap() += 1;
                state.is_empty() || state == s
            })
            .collect();
        let total = filtered.len();
        let page_devs: Vec<_> = filtered.into_iter().skip((page - 1) * size).take(size).collect();
        let ids: Vec<String> = page_devs.iter().map(|d| d.id.clone()).collect();
        let mut by_dev: HashMap<String, Vec<(String, String)>> = HashMap::new();
        for (dev, path, val) in app2.db.summary_rows(&ids) {
            by_dev.entry(dev).or_default().push((path, val));
        }
        let items: Vec<Value> = page_devs
            .iter()
            .map(|d| device_brief(d, summarize(by_dev.remove(&d.id).unwrap_or_default()), now))
            .collect();
        json!({"total": total, "page": page, "size": size, "items": items, "counts": counts})
    })
    .await
    .unwrap_or_else(|_| json!({"total": 0, "items": []}));
    Json(out)
}

async fn device(State(app): State<Arc<App>>, Path(id): Path<String>) -> Response {
    let Some(d) = app.db.get_device(&id) else {
        return (StatusCode::NOT_FOUND, Json(json!({"error": "Perangkat tidak ditemukan"}))).into_response();
    };
    let params = app.db.get_params(&id);
    let rows: Vec<(String, String)> =
        params.iter().filter_map(|p| p.value.clone().filter(|v| !v.is_empty()).map(|v| (p.path.clone(), v))).collect();
    let mut brief = device_brief(&d, summarize(rows), now_ms());
    brief["params"] = json!(params
        .iter()
        .map(|p| json!([p.path, p.value, p.typ, p.writable, p.object, p.ts]))
        .collect::<Vec<_>>());
    brief["tasks"] = json!(app.db.list_tasks(Some(&id), 30).iter().map(tasks::task_json).collect::<Vec<_>>());
    brief["faults"] = json!(app
        .db
        .list_faults(Some(&id), 30)
        .into_iter()
        .map(|f| json!({"id": f.id, "channel": f.channel, "code": f.code, "message": f.message, "detail": f.detail, "timestamp": iso(f.ts)}))
        .collect::<Vec<_>>());
    Json(brief).into_response()
}

async fn delete_device(State(app): State<Arc<App>>, Path(id): Path<String>) -> StatusCode {
    if app.db.delete_device(&id) { StatusCode::OK } else { StatusCode::NOT_FOUND }
}

async fn post_task(State(app): State<Arc<App>>, Path(id): Path<String>, RawQuery(raw): RawQuery, body: Bytes) -> Response {
    let q = parse_query(raw.as_deref());
    let payload: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => return (StatusCode::BAD_REQUEST, Json(json!({"error": e.to_string()}))).into_response(),
    };
    let cr = qget(&q, "connection_request").map(|v| v != "0").unwrap_or(true);
    let timeout = qget(&q, "timeout").and_then(|s| s.parse().ok()).or(Some(8000));
    let (code, body) = tasks::create_task(&app, &id, payload, cr, timeout).await;
    (code, Json(body)).into_response()
}

async fn add_tag(State(app): State<Arc<App>>, Path(id): Path<String>, body: Bytes) -> StatusCode {
    let v: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let Some(tag) = v.get("tag").and_then(|t| t.as_str()).map(|t| t.trim().to_string()).filter(|t| !t.is_empty()) else {
        return StatusCode::BAD_REQUEST;
    };
    let Some(d) = app.db.get_device(&id) else { return StatusCode::NOT_FOUND };
    let mut tags = d.tags;
    if !tags.contains(&tag) {
        tags.push(tag);
    }
    app.db.set_tags(&id, &tags);
    StatusCode::OK
}

async fn remove_tag(State(app): State<Arc<App>>, Path((id, tag)): Path<(String, String)>) -> StatusCode {
    let Some(d) = app.db.get_device(&id) else { return StatusCode::NOT_FOUND };
    let tags: Vec<String> = d.tags.into_iter().filter(|t| t != &tag).collect();
    app.db.set_tags(&id, &tags);
    StatusCode::OK
}

async fn list_tasks(State(app): State<Arc<App>>) -> Json<Value> {
    Json(json!(app.db.list_tasks(None, 300).iter().map(tasks::task_json).collect::<Vec<_>>()))
}

async fn delete_task(State(app): State<Arc<App>>, Path(id): Path<i64>) -> StatusCode {
    if app.db.delete_task(id) { StatusCode::OK } else { StatusCode::NOT_FOUND }
}

async fn retry_task(State(app): State<Arc<App>>, Path(id): Path<i64>) -> StatusCode {
    if app.db.retry_task(id) { StatusCode::OK } else { StatusCode::NOT_FOUND }
}

async fn list_faults(State(app): State<Arc<App>>) -> Json<Value> {
    Json(json!(app
        .db
        .list_faults(None, 300)
        .into_iter()
        .map(|f| json!({"id": f.id, "device": f.device_id, "channel": f.channel, "code": f.code, "message": f.message, "detail": f.detail, "timestamp": iso(f.ts)}))
        .collect::<Vec<_>>()))
}

async fn delete_fault(State(app): State<Arc<App>>, Path(id): Path<i64>) -> StatusCode {
    if app.db.delete_fault(id) { StatusCode::OK } else { StatusCode::NOT_FOUND }
}

//! Northbound REST API, compatible with the GenieACS NBI subset used by billing systems.

use crate::app::App;
use crate::query;
use crate::tasks;
use crate::util::{basic_auth_ok, parse_query, qget};
use axum::body::Bytes;
use axum::extract::{Path, RawQuery, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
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
        .route("/tasks/", get(list_tasks))
        .route("/tasks/{id}", delete(delete_task))
        .route("/tasks/{id}/retry", post(retry_task))
        .route("/faults", get(list_faults))
        .route("/faults/", get(list_faults))
        .route("/faults/{id}", delete(delete_fault))
        .route("/files", get(list_files))
        .route("/files/", get(list_files))
        .route("/files/{name}", put(put_file).delete(delete_file))
        .route("/presets", get(list_presets))
        .route("/presets/", get(list_presets))
        .route("/presets/{name}", put(put_preset).delete(delete_preset))
        .route("/virtual_parameters", get(list_vparams))
        .route("/virtual_parameters/", get(list_vparams))
        .route("/virtual_parameters/{name}", put(put_vparam).delete(delete_vparam))
        .route("/provisions", get(empty_list))
        .route("/provisions/", get(empty_list))
        .route("/ping/{host}", get(ping))
        .route("/health", get(health))
        .layer(axum::extract::DefaultBodyLimit::max(512 * 1024 * 1024))
        .layer(middleware::from_fn_with_state(app.clone(), auth))
        // gzip only when the client sends `Accept-Encoding: gzip`: device documents are JSON and shrink ~18x, which is
        // what matters when the ACS sits on a slow uplink (an STB behind a home connection) and billing pulls 50 rows.
        .layer(tower_http::compression::CompressionLayer::new().gzip(true).quality(tower_http::CompressionLevel::Fastest))
        .with_state(app)
}

async fn auth(State(app): State<Arc<App>>, req: Request, next: Next) -> Response {
    let st = app.settings();
    if st.nbi_username.is_empty() {
        return next.run(req).await;
    }
    if !app.cfg.nbi_allow_ips.is_empty() {
        let peer = req.extensions().get::<axum::extract::ConnectInfo<std::net::SocketAddr>>().map(|c| c.0.ip());
        if peer.is_some_and(|ip| ip_allowed(ip, &app.cfg.nbi_allow_ips)) {
            return next.run(req).await;
        }
    }
    let h = req.headers().get(header::AUTHORIZATION).and_then(|v| v.to_str().ok());
    if basic_auth_ok(h, &st.nbi_username, &st.nbi_password) {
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

/// `ip` matches an entry of `list`: exact address, or IPv4 `a.b.c.d/n`. IPv4-mapped IPv6 peers count as IPv4.
pub fn ip_allowed(ip: std::net::IpAddr, list: &[String]) -> bool {
    use std::net::IpAddr;
    let ip = match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(IpAddr::V6(v6)),
        v4 => v4,
    };
    list.iter().any(|e| {
        let e = e.trim();
        if let Some((net, bits)) = e.split_once('/') {
            match (ip, net.parse::<std::net::Ipv4Addr>(), bits.parse::<u32>()) {
                (IpAddr::V4(a), Ok(n), Ok(b)) if b <= 32 => {
                    let mask = if b == 0 { 0 } else { u32::MAX << (32 - b) };
                    (u32::from(a) & mask) == (u32::from(n) & mask)
                }
                _ => false,
            }
        } else {
            e.parse::<IpAddr>().is_ok_and(|x| x == ip)
        }
    })
}

fn err(code: StatusCode, msg: impl Into<String>) -> Response {
    (code, Json(json!({"error": msg.into()}))).into_response()
}

/// Shared device search used by NBI and UI.
/// `sort` keys in the order they were written ({"_lastInform": -1, "_id": 1} sorts by _lastInform first);
/// a plain JSON map would reorder them alphabetically.
pub fn parse_sort(raw: &str) -> Option<Vec<(String, Value)>> {
    struct Ordered(Vec<(String, Value)>);
    impl<'de> serde::Deserialize<'de> for Ordered {
        fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            struct V;
            impl<'de> serde::de::Visitor<'de> for V {
                type Value = Ordered;
                fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                    f.write_str("a JSON object")
                }
                fn visit_map<A: serde::de::MapAccess<'de>>(self, mut m: A) -> Result<Ordered, A::Error> {
                    let mut out = Vec::new();
                    while let Some((k, v)) = m.next_entry::<String, Value>()? {
                        out.push((k, v));
                    }
                    Ok(Ordered(out))
                }
            }
            d.deserialize_map(V)
        }
    }
    serde_json::from_str::<Ordered>(raw).ok().map(|o| o.0)
}

pub fn search_devices(app: &App, q: &Value, projection: Option<&[String]>, sort: Option<&[(String, Value)]>, skip: usize, limit: Option<usize>) -> (usize, Vec<Value>) {
    let mut paths = Vec::new();
    query::referenced_paths(q, &mut paths);
    let mut pmap = app.db.params_for_paths(&paths);
    let vp_names: Vec<String> =
        paths.iter().filter_map(|p| p.strip_prefix(crate::rules::VP_ROOT)).map(|p| p.split('.').next().unwrap_or(p).to_string()).collect();
    if !vp_names.is_empty() {
        pmap.extend(crate::rules::vp_rows(app, &vp_names, None));
    }
    // Only the virtual parameters the projection asks for, definitions loaded once per request.
    let vp_defs: Vec<(String, crate::rules::VDef)> = match crate::rules::projected_vparams(projection) {
        None => crate::rules::vparams(app),
        Some(names) if names.is_empty() => vec![],
        Some(names) => crate::rules::vparams(app).into_iter().filter(|(n, _)| names.contains(n)).collect(),
    };
    // {"_id": "..."} (how billing opens one device): no need to load every device
    let by_id = q.as_object().filter(|o| o.len() == 1).and_then(|o| o.get("_id")).and_then(|v| v.as_str());
    let candidates = match by_id {
        Some(id) => app.db.get_device(id).into_iter().collect(),
        None => app.db.list_devices(),
    };
    let mut devs: Vec<_> = candidates.into_iter().filter(|d| query::eval(q, d, &pmap)).collect();
    if let Some(s) = sort {
        if !s.is_empty() {
            // parameter / virtual parameter sort keys need their values (meta keys come from the device row)
            let extra: Vec<String> = s.iter().map(|(k, _)| k).filter(|k| !k.starts_with('_')).cloned().collect();
            let mut smap = crate::query::ParamMap::new();
            if !extra.is_empty() {
                smap = app.db.params_for_paths(&extra);
                let vps: Vec<String> = extra.iter().filter_map(|p| p.strip_prefix(crate::rules::VP_ROOT)).map(|p| p.split('.').next().unwrap_or(p).to_string()).collect();
                if !vps.is_empty() {
                    smap.extend(crate::rules::vp_rows(app, &vps, None));
                }
            }
            devs.sort_by(|a, b| crate::query::sort_cmp(s, a, b, &smap));
        }
    }
    let total = devs.len();
    let page = devs.into_iter().skip(skip).take(limit.unwrap_or(usize::MAX));
    let docs = page
        .map(|d| {
            let mut params = match projection {
                Some(p) => app.db.get_params_under(&d.id, p),
                None => app.db.get_params(&d.id),
            };
            params.extend(crate::rules::vp_rows_for(app, &vp_defs, &d));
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
    let sort: Option<Vec<(String, Value)>> = qget(&q, "sort").and_then(parse_sort);
    let skip = qget(&q, "skip").and_then(|s| s.parse().ok()).unwrap_or(0);
    let limit = qget(&q, "limit").and_then(|s| s.parse().ok());
    let app2 = app.clone();
    let (total, docs) = tokio::task::spawn_blocking(move || {
        search_devices(&app2, &query, projection.as_deref(), sort.as_deref(), skip, limit)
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
    // GenieACS semantics: the NBI task collection holds queued tasks only (finished ones are gone; failures are
    // in /faults), so billing apps can poll "is anything still pending for this ONT?". History stays in the UI.
    let (total, rows) = app.db.list_open_tasks(device.as_deref(), limit);
    let list: Vec<Value> = rows.iter().map(tasks::task_json).collect();
    let mut r = Json(list).into_response();
    if let Ok(v) = HeaderValue::from_str(&total.to_string()) {
        r.headers_mut().insert("total", v);
    }
    r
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
            // GenieACS fault id: "<device>:<channel>" (billing deletes "<device>:task_<task id>")
            json!({"_id": format!("{}:{}", f.device_id, f.channel), "device": f.device_id, "channel": f.channel, "code": f.code,
                   "message": f.message, "detail": f.detail, "retries": 0, "timestamp": crate::util::iso(f.ts)})
        })
        .collect();
    Json(list).into_response()
}

/// Accepts our numeric id or the GenieACS form `<deviceId>:<channel>`.
async fn delete_fault(State(app): State<Arc<App>>, Path(id): Path<String>) -> Response {
    let ok = match id.parse::<i64>() {
        Ok(n) => app.db.delete_fault(n),
        Err(_) => match id.rsplit_once(':') {
            Some((dev, ch)) => app.db.delete_faults_of(dev, Some(ch)) > 0,
            None => app.db.delete_faults_of(&id, None) > 0,
        },
    };
    if ok { StatusCode::OK.into_response() } else { err(StatusCode::NOT_FOUND, "fault not found") }
}

pub fn safe_name(name: &str) -> Option<&str> {
    let ok = !name.is_empty() && !name.contains(['/', '\\']) && name != "." && name != ".." && !name.starts_with('.');
    ok.then_some(name)
}

/// Files known to the file server, with GenieACS-style metadata.
pub fn files_json(app: &App) -> Vec<Value> {
    let meta: std::collections::HashMap<String, (i64, String, String, String, String, i64)> =
        app.db.list_files().into_iter().map(|f| (f.0, (f.1, f.2, f.3, f.4, f.5, f.6))).collect();
    let mut out = Vec::new();
    if let Ok(rd) = std::fs::read_dir(&app.cfg.files_dir) {
        for e in rd.flatten() {
            let Ok(m) = e.metadata() else { continue };
            if !m.is_file() {
                continue;
            }
            let name = e.file_name().to_string_lossy().to_string();
            let (_, ft, oui, pc, ver, up) = meta.get(&name).cloned().unwrap_or_default();
            let uploaded = if up > 0 { up } else { m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_millis() as i64).unwrap_or(0) };
            out.push(json!({
                "_id": name, "length": m.len(), "uploadDate": crate::util::iso(uploaded),
                "metadata": {"fileType": ft, "oui": oui, "productClass": pc, "version": ver},
                "url": if app.cfg.fs_url.is_empty() { Value::Null } else { json!(format!("{}/{}", app.cfg.fs_url.trim_end_matches('/'), crate::util::encode_component(&name))) },
            }));
        }
    }
    out.sort_by(|a, b| b["uploadDate"].as_str().cmp(&a["uploadDate"].as_str()));
    out
}

/// Write a file plus metadata taken from the fileType/oui/productClass/version headers.
pub async fn store_file(app: &App, name: &str, body: &[u8], headers: &HeaderMap) -> Result<(), Response> {
    let Some(n) = safe_name(name) else { return Err(err(StatusCode::BAD_REQUEST, "invalid file name")) };
    if body.is_empty() {
        return Err(err(StatusCode::BAD_REQUEST, "empty file"));
    }
    let h = |k: &str| headers.get(k).and_then(|v| v.to_str().ok()).map(|s| crate::util::url_decode(s.trim())).unwrap_or_default();
    let _ = tokio::fs::create_dir_all(&app.cfg.files_dir).await;
    let path = std::path::Path::new(&app.cfg.files_dir).join(n);
    let tmp = path.with_extension("uploading");
    tokio::fs::write(&tmp, body).await.map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    tokio::fs::rename(&tmp, &path).await.map_err(|e| err(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    let ft = match h("fileType") {
        t if t.is_empty() => "1 Firmware Upgrade Image".to_string(),
        t => t,
    };
    app.db.upsert_file(n, body.len() as i64, &ft, &h("oui"), &h("productClass"), &h("version"));
    Ok(())
}

pub async fn remove_file(app: &App, name: &str) -> Result<(), Response> {
    let Some(n) = safe_name(name) else { return Err(err(StatusCode::BAD_REQUEST, "invalid file name")) };
    app.db.delete_file_meta(n);
    tokio::fs::remove_file(std::path::Path::new(&app.cfg.files_dir).join(n)).await.map_err(|_| err(StatusCode::NOT_FOUND, "file not found"))
}

async fn list_files(State(app): State<Arc<App>>) -> Response {
    Json(files_json(&app)).into_response()
}

async fn put_file(State(app): State<Arc<App>>, Path(name): Path<String>, headers: HeaderMap, body: Bytes) -> Response {
    match store_file(&app, &name, &body, &headers).await {
        Ok(()) => StatusCode::OK.into_response(),
        Err(r) => r,
    }
}

async fn delete_file(State(app): State<Arc<App>>, Path(name): Path<String>) -> Response {
    match remove_file(&app, &name).await {
        Ok(()) => StatusCode::OK.into_response(),
        Err(r) => r,
    }
}

// presets + virtual parameters, GenieACS-shaped

async fn list_presets(State(app): State<Arc<App>>) -> Response {
    let out: Vec<Value> = crate::rules::presets(&app)
        .into_iter()
        .map(|(n, p)| {
            let configurations: Vec<Value> = p
                .actions
                .iter()
                .map(|a| match a {
                    crate::rules::Action::Value { name, value, .. } => json!({"type": "value", "name": name, "value": value}),
                    crate::rules::Action::Refresh { name } => json!({"type": "refresh", "name": name}),
                    crate::rules::Action::Tag { name } => json!({"type": "add_tag", "tag": name}),
                    crate::rules::Action::Untag { name } => json!({"type": "delete_tag", "tag": name}),
                })
                .collect();
            json!({
                "_id": n, "weight": p.weight, "enabled": p.enabled, "description": p.description,
                "precondition": p.precondition.to_string(),
                "events": p.events.iter().map(|e| (e.clone(), json!(true))).collect::<serde_json::Map<_, _>>(),
                "configurations": configurations,
            })
        })
        .collect();
    Json(out).into_response()
}

async fn put_preset(State(app): State<Arc<App>>, Path(name): Path<String>, body: Bytes) -> Response {
    match crate::rules::put_preset(&app, &name, &body) {
        Ok(()) => StatusCode::OK.into_response(),
        Err(e) => err(StatusCode::BAD_REQUEST, e),
    }
}

async fn delete_preset(State(app): State<Arc<App>>, Path(name): Path<String>) -> Response {
    if app.db.delete_rule("preset", &name) { StatusCode::OK.into_response() } else { err(StatusCode::NOT_FOUND, "preset not found") }
}

async fn list_vparams(State(app): State<Arc<App>>) -> Response {
    let out: Vec<Value> = crate::rules::vparams(&app)
        .into_iter()
        .map(|(n, d)| {
            let mut v = serde_json::to_value(&d).unwrap_or_default();
            v["_id"] = json!(n);
            v
        })
        .collect();
    Json(out).into_response()
}

async fn put_vparam(State(app): State<Arc<App>>, Path(name): Path<String>, body: Bytes) -> Response {
    // A GenieACS JavaScript body (billing's `genieacs:setup-search` pushes SSID, pppoeUsername, pppoeIP,
    // WlanPassword as scripts): the declarative definition of that name already does what the script did,
    // so keep it and answer like GenieACS instead of failing the caller.
    if serde_json::from_slice::<Value>(&body).is_err() && crate::rules::vparams(&app).iter().any(|(n, _)| *n == name) {
        tracing::info!(vparam = %name, "script body ignored, built-in definition kept");
        return StatusCode::OK.into_response();
    }
    match crate::rules::put_vparam(&app, &name, &body) {
        Ok(()) => StatusCode::OK.into_response(),
        Err(e) => err(StatusCode::BAD_REQUEST, e),
    }
}

async fn delete_vparam(State(app): State<Arc<App>>, Path(name): Path<String>) -> Response {
    if app.db.delete_rule("vparam", &name) { StatusCode::OK.into_response() } else { err(StatusCode::NOT_FOUND, "virtual parameter not found") }
}

/// GenieACS-compatible /ping/{host}: runs the system ping (3 probes).
pub(crate) async fn ping(Path(host): Path<String>) -> Response {
    let valid = !host.is_empty() && host.len() <= 253 && host.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':')) && !host.starts_with('-');
    if !valid {
        return err(StatusCode::BAD_REQUEST, "invalid host");
    }
    let out = tokio::time::timeout(
        std::time::Duration::from_secs(8),
        tokio::process::Command::new("ping").args(["-c", "3", "-W", "1", &host]).output(),
    )
    .await;
    match out {
        Ok(Ok(o)) => {
            let text = String::from_utf8_lossy(&o.stdout).to_string();
            let code = if o.status.success() { StatusCode::OK } else { StatusCode::NOT_FOUND };
            (code, text).into_response()
        }
        Ok(Err(e)) => err(StatusCode::INTERNAL_SERVER_ERROR, format!("ping unavailable: {e}")),
        Err(_) => err(StatusCode::GATEWAY_TIMEOUT, "ping timed out"),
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

#[cfg(test)]
mod allow_tests {
    use super::ip_allowed;
    #[test]
    fn allow_list() {
        let l = vec!["206.237.97.28".to_string(), "10.8.0.0/16".to_string(), " 2001:db8::1 ".to_string()];
        let p = |s: &str| s.parse::<std::net::IpAddr>().unwrap();
        assert!(ip_allowed(p("206.237.97.28"), &l));
        assert!(ip_allowed(p("::ffff:206.237.97.28"), &l));
        assert!(!ip_allowed(p("206.237.97.29"), &l));
        assert!(ip_allowed(p("10.8.200.1"), &l) && !ip_allowed(p("10.9.0.1"), &l));
        assert!(ip_allowed(p("2001:db8::1"), &l));
        assert!(!ip_allowed(p("1.2.3.4"), &[]));
        assert!(!ip_allowed(p("1.2.3.4"), &["bogus/99".to_string()]));
    }
}

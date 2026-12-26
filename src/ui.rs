//! Admin web UI: a single embedded page plus a JSON API behind a session cookie.
//! Roles: viewer (read only) < operator (device actions) < admin (users, settings, delete).

use crate::app::App;
use crate::auth::{self, UiSession};
use crate::settings::{option43_hex, KEYS};
use crate::tasks;
use crate::util::{iso, now_ms, parse_query, qget, rand_hex};
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Extension, Path, RawQuery, Request, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{delete, get, patch, post, put};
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
        .route("/me/password", post(change_own_password))
        .route("/stats", get(stats))
        .route("/devices", get(devices))
        .route("/devices/{id}", get(device).delete(delete_device))
        .route("/devices/{id}/tasks", post(post_task))
        .route("/devices/{id}/summon", post(summon))
        .route("/devices/{id}/tags", post(add_tag))
        .route("/devices/{id}/tags/{tag}", delete(remove_tag))
        .route("/bulk", post(bulk))
        .route("/tags", get(tags))
        .route("/tasks", get(list_tasks))
        .route("/tasks/{id}", delete(delete_task))
        .route("/tasks/{id}/retry", post(retry_task))
        .route("/faults", get(list_faults))
        .route("/faults/{id}", delete(delete_fault))
        .route("/users", get(list_users).post(create_user))
        .route("/users/{id}", patch(update_user).delete(delete_user))
        .route("/settings", get(get_settings).put(put_settings))
        .route("/audit", get(list_audit))
        .route("/files", get(list_files))
        .route("/files/{name}", put(upload_file).delete(delete_file))
        .route("/vparams", get(crate::rules::ui_list_vparams))
        .route("/vparams/{name}", put(crate::rules::ui_put_vparam).delete(crate::rules::ui_delete_vparam))
        .route("/presets", get(crate::rules::ui_list_presets))
        .route("/presets/{name}", put(crate::rules::ui_put_preset).delete(crate::rules::ui_delete_preset))
        .route("/l2tp", get(crate::l2tp::ui_get))
        .route("/l2tp/settings", put(crate::l2tp::ui_settings))
        .route("/l2tp/routers", post(crate::l2tp::ui_create))
        .route("/l2tp/routers/{name}", patch(crate::l2tp::ui_update).delete(crate::l2tp::ui_delete))
        .route("/l2tp/ping", post(crate::l2tp::ui_ping))
        .route("/logout", post(logout))
        .layer(DefaultBodyLimit::max(512 * 1024 * 1024))
        .layer(middleware::from_fn_with_state(app.clone(), require_login));
    Router::new()
        .route("/", get(index))
        .route("/api/login", post(login))
        .route("/api/session", get(session))
        .nest("/api", api)
        .with_state(app)
}

// ------------------------------------------------------------------ helpers

pub fn err(code: StatusCode, msg: impl Into<String>) -> Response {
    (code, Json(json!({"error": msg.into()}))).into_response()
}

/// Ok(()) when the session has at least `role`, else a 403 response.
pub fn need(me: &UiSession, role: &str) -> Result<(), Response> {
    if me.can(role) {
        Ok(())
    } else {
        Err(err(StatusCode::FORBIDDEN, format!("Butuh peran {role} untuk aksi ini")))
    }
}

pub(crate) fn body_json(body: &Bytes) -> Result<Value, Response> {
    serde_json::from_slice(body).map_err(|e| err(StatusCode::BAD_REQUEST, format!("JSON tidak valid: {e}")))
}

macro_rules! guard {
    ($e:expr) => {
        match $e {
            Ok(v) => v,
            Err(r) => return r,
        }
    };
}
pub(crate) use guard;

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

fn current(app: &App, h: &HeaderMap) -> Option<UiSession> {
    let t = token_of(h)?;
    app.ui_tokens.lock().get(&t).filter(|s| s.exp > now_ms()).cloned()
}

async fn session(State(app): State<Arc<App>>, headers: HeaderMap) -> Json<Value> {
    Json(json!({"auth": current(&app, &headers).is_some(), "version": env!("CARGO_PKG_VERSION")}))
}

async fn require_login(State(app): State<Arc<App>>, mut req: Request, next: Next) -> Response {
    match current(&app, req.headers()) {
        Some(s) => {
            req.extensions_mut().insert(s);
            next.run(req).await
        }
        None => err(StatusCode::UNAUTHORIZED, "login required"),
    }
}

// ------------------------------------------------------------------ auth

async fn login(State(app): State<Arc<App>>, headers: HeaderMap, body: Bytes) -> Response {
    let v: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let u = v.get("username").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
    let p = v.get("password").and_then(|x| x.as_str()).unwrap_or("").to_string();
    let user = app.db.get_user_by_name(&u);
    let ok = match &user {
        Some(user) if !user.disabled => {
            let h = user.password_hash.clone();
            tokio::task::spawn_blocking(move || auth::verify_password(&p, &h)).await.unwrap_or(false)
        }
        _ => false,
    };
    let ip = headers.get("x-forwarded-for").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    if !ok {
        app.db.audit(&u, "login.gagal", "", &ip);
        tokio::time::sleep(std::time::Duration::from_millis(600)).await;
        return err(StatusCode::UNAUTHORIZED, "Username atau password salah");
    }
    let user = user.unwrap();
    if auth::is_legacy_hash(&user.password_hash) {
        // password imported from GenieACS: switch to argon2 now that we know it
        let p = v.get("password").and_then(|x| x.as_str()).unwrap_or("").to_string();
        if let Ok(h) = tokio::task::spawn_blocking(move || auth::hash_password(&p)).await {
            app.db.update_user(user.id, None, Some(&h), None);
        }
    }
    let t = rand_hex(24);
    app.ui_tokens.lock().insert(
        t.clone(),
        UiSession { user_id: user.id, username: user.username.clone(), role: user.role.clone(), exp: now_ms() + TOKEN_TTL_MS },
    );
    app.db.touch_login(user.id);
    app.db.audit(&user.username, "login", "", &ip);
    (
        [(header::SET_COOKIE, format!("bhui={t}; Path=/; HttpOnly; SameSite=Strict; Max-Age=43200"))],
        Json(json!({"ok": true, "username": user.username, "role": user.role})),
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

async fn me(State(app): State<Arc<App>>, Extension(me): Extension<UiSession>) -> Json<Value> {
    let s = app.settings();
    Json(json!({
        "user": me,
        "version": env!("CARGO_PKG_VERSION"),
        "listen": {"cwmp": app.cfg.cwmp_listen, "nbi": app.cfg.nbi_listen, "ui": app.cfg.ui_listen, "fs": app.cfg.fs_listen},
        "publicHost": s.public_host,
        "fsUrl": app.cfg.fs_url,
        "nbiAuth": !s.nbi_username.is_empty(),
        "cwmpAuth": !s.cwmp_username.is_empty(),
        "acsUrl": s.acs_url,
        "crManaged": !s.cr_username.is_empty(),
        "informInterval": s.periodic_inform_interval,
        "db": app.cfg.db_path,
    }))
}

async fn change_own_password(State(app): State<Arc<App>>, Extension(me): Extension<UiSession>, body: Bytes) -> Response {
    let v = guard!(body_json(&body));
    let old = v.get("old").and_then(|x| x.as_str()).unwrap_or("").to_string();
    let new = v.get("new").and_then(|x| x.as_str()).unwrap_or("").to_string();
    if let Err(e) = auth::valid_password(&new) {
        return err(StatusCode::BAD_REQUEST, e);
    }
    let Some(user) = app.db.get_user(me.user_id) else { return err(StatusCode::NOT_FOUND, "user tidak ada") };
    let h = user.password_hash.clone();
    if !tokio::task::spawn_blocking(move || auth::verify_password(&old, &h)).await.unwrap_or(false) {
        return err(StatusCode::BAD_REQUEST, "Password lama salah");
    }
    let hash = tokio::task::spawn_blocking(move || auth::hash_password(&new)).await.unwrap();
    app.db.update_user(me.user_id, None, Some(&hash), None);
    app.db.audit(&me.username, "password.ganti", &me.username, "");
    Json(json!({"ok": true})).into_response()
}

// ------------------------------------------------------------------ dashboard + devices

/// Optical RX power in dBm; some ONTs report raw 0.1 µW units.
pub fn rx_dbm(v: &str) -> Option<f64> {
    let mut n: f64 = v.trim().parse().ok()?;
    if n > 0.0 {
        n = 10.0 * (n / 10000.0).log10();
    }
    (-50.0..=10.0).contains(&n).then_some(n)
}

async fn stats(State(app): State<Arc<App>>) -> Json<Value> {
    let now = now_ms();
    let app2 = app.clone();
    let out = tokio::task::spawn_blocking(move || {
        let db = &app2.db;
        let (total, on15, on1h, on24h) = db.stats(now);
        let devs = db.list_devices();
        let by_id: HashMap<&str, &crate::db::DeviceRow> = devs.iter().map(|d| (d.id.as_str(), d)).collect();
        // 48 buckets x 30 min = last 24 h of informs, oldest first
        let mut beats = vec![0u32; 48];
        let mut models: HashMap<String, u32> = HashMap::new();
        // devices registered per day, last 14 days (oldest first)
        let day = 86_400_000i64;
        let today0 = now - now.rem_euclid(day);
        let mut fresh = vec![0u32; 14];
        for d in &devs {
            let age = now - d.last_inform;
            if (0..IDLE_MS).contains(&age) {
                let b = (age / (30 * 60 * 1000)) as usize;
                beats[47 - b.min(47)] += 1;
            }
            let label = if d.product_class.is_empty() { d.oui.clone() } else { d.product_class.clone() };
            *models.entry(label).or_default() += 1;
            let ago_days = (today0 + day - 1 - d.registered).div_euclid(day);
            if (0..14).contains(&ago_days) {
                fresh[13 - ago_days as usize] += 1;
            }
        }
        let mut models: Vec<(String, u32)> = models.into_iter().collect();
        models.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));

        // optical power: first RX reading per device
        let mut rx: HashMap<String, f64> = HashMap::new();
        for (dev, _p, v, _) in db.params_like(&["%.RXPower".into(), "%.SignalRxPower".into(), "%RxOpticalPower".into()], None) {
            if let Some(n) = v.as_deref().and_then(rx_dbm) {
                rx.entry(dev).or_insert(n);
            }
        }
        // 1 dB bins from -8 down to -32 (edges clamp)
        let mut hist = vec![0u32; 25];
        let (mut good, mut warn, mut crit) = (0u32, 0u32, 0u32);
        for n in rx.values() {
            let i = ((-n) - 8.0).floor().clamp(0.0, 24.0) as usize;
            hist[i] += 1;
            if *n >= -24.0 { good += 1 } else if *n >= -27.0 { warn += 1 } else { crit += 1 }
        }
        let mut worst: Vec<(&String, &f64)> = rx.iter().filter(|(_, n)| **n < -24.0).collect();
        worst.sort_by(|a, b| a.1.partial_cmp(b.1).unwrap_or(std::cmp::Ordering::Equal));
        let worst: Vec<Value> = worst
            .into_iter()
            .take(8)
            .filter_map(|(id, n)| {
                let d = by_id.get(id.as_str())?;
                Some(json!({"id": id, "serial": d.serial, "model": d.product_class, "rx": (n * 10.0).round() / 10.0, "state": state_of(d.last_inform, now)}))
            })
            .collect();

        // firmware versions
        let mut fw: HashMap<String, u32> = HashMap::new();
        for (_, _, v, _) in db.params_like(&["%DeviceInfo.SoftwareVersion".into()], None) {
            if let Some(v) = v.filter(|v| !v.is_empty()) {
                *fw.entry(v).or_default() += 1;
            }
        }
        let mut fw: Vec<(String, u32)> = fw.into_iter().collect();
        fw.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));

        // WiFi clients currently associated (sum over SSIDs)
        let clients: i64 = db
            .params_like(&["%WLANConfiguration.%.TotalAssociations".into(), "%WiFi.AccessPoint.%.AssociatedDeviceNumberOfEntries".into()], None)
            .into_iter()
            .filter_map(|(_, _, v, _)| v.and_then(|v| v.parse::<i64>().ok()))
            .sum();

        let since = now - day;
        let tasks24 = db.count_by("SELECT status, COUNT(*) FROM tasks WHERE updated >= ?1 GROUP BY status", since);
        let fault_codes = db.count_by(
            "SELECT code || ' · ' || channel, COUNT(*) FROM faults WHERE ts >= ?1 GROUP BY code, channel ORDER BY 2 DESC LIMIT 6",
            now - 7 * day,
        );
        json!({
            "total": total, "online": on15, "online1h": on1h, "online24h": on24h,
            "heartbeat": beats,
            "models": models.iter().take(8).map(|(m, c)| json!({"name": m, "count": c})).collect::<Vec<_>>(),
            "modelCount": models.len(),
            "firmware": fw.iter().take(6).map(|(m, c)| json!({"name": m, "count": c})).collect::<Vec<_>>(),
            "firmwareCount": fw.len(),
            "fresh": fresh,
            "rx": {"bins": hist, "good": good, "warn": warn, "crit": crit, "measured": rx.len(),
                   "avg": if rx.is_empty() { Value::Null } else { json!(((rx.values().sum::<f64>() / rx.len() as f64) * 10.0).round() / 10.0) },
                   "worst": worst},
            "clients": clients,
            "tasks24": tasks24.into_iter().collect::<HashMap<_, _>>(),
            "faultCodes": fault_codes.iter().map(|(k, c)| json!({"name": k, "count": c})).collect::<Vec<_>>(),
        })
    })
    .await
    .unwrap_or_else(|_| json!({}));
    let mut out = out;
    out["pendingTasks"] = json!(app.db.count_pending_tasks());
    out["faults"] = json!(app.db.count_faults());
    out["sessions"] = json!(app.sessions.lock().len());
    out["uptime"] = json!(app.started.elapsed().as_secs());
    out["version"] = json!(env!("CARGO_PKG_VERSION"));
    out["now"] = json!(iso(now));
    Json(out)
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

fn state_of(last_inform: i64, now: i64) -> &'static str {
    let age = now - last_inform;
    if age < ONLINE_MS {
        "online"
    } else if age < IDLE_MS {
        "idle"
    } else {
        "offline"
    }
}

fn device_brief(d: &crate::db::DeviceRow, summary: Value, now: i64) -> Value {
    let mut v = json!({
        "id": d.id, "serial": d.serial, "oui": d.oui, "productClass": d.product_class,
        "manufacturer": d.manufacturer, "ip": d.ip, "tags": d.tags, "state": state_of(d.last_inform, now),
        "lastInform": iso(d.last_inform), "registered": iso(d.registered),
        "lastBoot": if d.last_boot > 0 { json!(iso(d.last_boot)) } else { Value::Null },
        "root": d.root,
    });
    if let (Value::Object(m), Value::Object(s)) = (&mut v, summary) {
        m.extend(s);
    }
    v
}

/// Device-list columns the UI can sort on (`sort=` query value).
#[derive(Clone, Copy, Debug, PartialEq)]
enum SortKey {
    Serial,
    Pppoe,
    WanIp,
    Ssid,
    Firmware,
    Rx,
    Uptime,
    Inform,
}

impl SortKey {
    fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "serial" => Self::Serial,
            "pppoe" => Self::Pppoe,
            "wanIp" => Self::WanIp,
            "ssid" => Self::Ssid,
            "firmware" => Self::Firmware,
            "rxPower" => Self::Rx,
            "uptime" => Self::Uptime,
            "lastInform" => Self::Inform,
            _ => return None,
        })
    }
    /// SUMMARY_LIKE patterns `summarize` needs for this column (empty = column is on the device row).
    fn patterns(self) -> &'static [&'static str] {
        let l = crate::db::SUMMARY_LIKE;
        match self {
            Self::Serial | Self::Inform => &[],
            Self::Pppoe => &l[0..2],
            Self::WanIp => &l[2..4],
            Self::Ssid => &l[4..6],
            Self::Firmware => &l[6..7],
            Self::Uptime => &l[7..8],
            Self::Rx => &l[8..9],
        }
    }
}

/// Sort value of one device: numbers order before text; `None` (no value) always goes last.
#[derive(Debug, PartialEq, PartialOrd)]
enum SortVal {
    Num(f64),
    Text(String),
}

fn sort_val(key: SortKey, d: &crate::db::DeviceRow, summary: Option<&Value>) -> Option<SortVal> {
    let field = |k: &str| summary.and_then(|s| s.get(k));
    let text = |v: Option<&Value>| v.and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(|s| SortVal::Text(s.to_lowercase()));
    match key {
        SortKey::Serial => Some(SortVal::Text(d.serial.to_lowercase())),
        SortKey::Inform => Some(SortVal::Num(d.last_inform as f64)),
        SortKey::Pppoe => text(field("pppoe")),
        SortKey::Firmware => text(field("firmware")),
        SortKey::Ssid => text(field("ssid").and_then(|v| v.get(0))),
        SortKey::WanIp => {
            let v = field("wanIp").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())?;
            Some(match v.parse::<std::net::Ipv4Addr>() {
                Ok(ip) => SortVal::Num(u32::from(ip) as f64),
                Err(_) => SortVal::Text(v.to_lowercase()),
            })
        }
        SortKey::Uptime => field("uptime").and_then(Value::as_u64).map(|n| SortVal::Num(n as f64)),
        SortKey::Rx => field("rxPower").and_then(Value::as_str).and_then(rx_dbm).map(SortVal::Num),
    }
}

/// Sort `devs` in place by `key` (`desc` reverses values only: devices without a value stay last).
/// Ties are broken by device id so paging is deterministic (no device on two pages, none skipped).
fn sort_devices(devs: &mut [crate::db::DeviceRow], key: SortKey, desc: bool, summaries: &HashMap<String, Value>) {
    use std::cmp::Ordering;
    let mut keyed: Vec<(Option<SortVal>, usize)> =
        devs.iter().enumerate().map(|(i, d)| (sort_val(key, d, summaries.get(&d.id)), i)).collect();
    keyed.sort_by(|(a, ia), (b, ib)| {
        let ord = match (a, b) {
            (None, None) => Ordering::Equal,
            (None, Some(_)) => Ordering::Greater,
            (Some(_), None) => Ordering::Less,
            (Some(x), Some(y)) => {
                let o = x.partial_cmp(y).unwrap_or(Ordering::Equal);
                if desc { o.reverse() } else { o }
            }
        };
        ord.then_with(|| devs[*ia].id.cmp(&devs[*ib].id))
    });
    let order: Vec<usize> = keyed.into_iter().map(|(_, i)| i).collect();
    let sorted: Vec<crate::db::DeviceRow> = order.iter().map(|&i| devs[i].clone()).collect();
    for (slot, d) in devs.iter_mut().zip(sorted) {
        *slot = d;
    }
}

async fn devices(State(app): State<Arc<App>>, RawQuery(raw): RawQuery) -> Json<Value> {
    let q = parse_query(raw.as_deref());
    let search = qget(&q, "q").unwrap_or("").trim().to_lowercase();
    let state = qget(&q, "state").unwrap_or("").to_string();
    let tag = qget(&q, "tag").unwrap_or("").to_string();
    let page: usize = qget(&q, "page").and_then(|s| s.parse().ok()).unwrap_or(1).max(1);
    let size: usize = qget(&q, "size").and_then(|s| s.parse().ok()).unwrap_or(50).clamp(1, 500);
    let sort = qget(&q, "sort").and_then(SortKey::parse);
    let desc = qget(&q, "dir") == Some("desc");
    let app2 = app.clone();
    let out = tokio::task::spawn_blocking(move || {
        let now = now_ms();
        let hits = if search.is_empty() { Default::default() } else { app2.db.search_values(&search) };
        let all = app2.db.list_devices();
        let mut counts = HashMap::from([("online", 0), ("idle", 0), ("offline", 0)]);
        let mut filtered: Vec<_> = all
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
                let s = state_of(d.last_inform, now);
                *counts.get_mut(s).unwrap() += 1;
                state.is_empty() || state == s
            })
            .collect();
        let total = filtered.len();
        // default order: last inform, newest first (from list_devices)
        if let Some(key) = sort {
            let mut summaries = HashMap::new();
            if !key.patterns().is_empty() {
                let ids: Vec<String> = filtered.iter().map(|d| d.id.clone()).collect();
                let mut rows: HashMap<String, Vec<(String, String)>> = HashMap::new();
                for (dev, path, val) in app2.db.summary_rows_like(&ids, key.patterns()) {
                    rows.entry(dev).or_default().push((path, val));
                }
                summaries = rows.into_iter().map(|(dev, r)| (dev, summarize(r))).collect();
            }
            sort_devices(&mut filtered, key, desc, &summaries);
        }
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
        return err(StatusCode::NOT_FOUND, "Perangkat tidak ditemukan");
    };
    let params = app.db.get_params(&id);
    let rows: Vec<(String, String)> =
        params.iter().filter_map(|p| p.value.clone().filter(|v| !v.is_empty()).map(|v| (p.path.clone(), v))).collect();
    let mut brief = device_brief(&d, summarize(rows), now_ms());
    brief["params"] = json!(params
        .iter()
        .map(|p| json!([p.path, p.value, p.typ, p.writable, p.object, p.ts]))
        .collect::<Vec<_>>());
    brief["vparams"] = json!(crate::rules::device_vparams(&app, &d, &params));
    brief["tasks"] = json!(app.db.list_tasks(Some(&id), 30).iter().map(tasks::task_json).collect::<Vec<_>>());
    brief["faults"] = json!(app
        .db
        .list_faults(Some(&id), 30)
        .into_iter()
        .map(|f| json!({"id": f.id, "channel": f.channel, "code": f.code, "message": f.message, "detail": f.detail, "timestamp": iso(f.ts)}))
        .collect::<Vec<_>>());
    Json(brief).into_response()
}

async fn delete_device(State(app): State<Arc<App>>, Extension(me): Extension<UiSession>, Path(id): Path<String>) -> Response {
    guard!(need(&me, "admin"));
    if app.db.delete_device(&id) {
        app.db.audit(&me.username, "perangkat.hapus", &id, "");
        StatusCode::OK.into_response()
    } else {
        err(StatusCode::NOT_FOUND, "Perangkat tidak ditemukan")
    }
}

fn describe_task(p: &Value) -> String {
    let name = p.get("name").and_then(|v| v.as_str()).unwrap_or("?");
    let mut d = name.to_string();
    if let Some(vals) = p.get("parameterValues").and_then(|v| v.as_array()) {
        let parts: Vec<String> = vals
            .iter()
            .filter_map(|x| x.as_array())
            .map(|a| {
                let n = a.first().and_then(|v| v.as_str()).unwrap_or("");
                let short = n.rsplit('.').next().unwrap_or(n);
                if short.to_lowercase().contains("pass") || short.to_lowercase().contains("key") {
                    format!("{short}=••••")
                } else {
                    format!("{short}={}", a.get(1).map(|v| v.to_string().trim_matches('"').to_string()).unwrap_or_default())
                }
            })
            .collect();
        d = format!("{name} {}", parts.join(", "));
    } else if let Some(o) = p.get("objectName").and_then(|v| v.as_str()) {
        d = format!("{name} {o}");
    }
    d
}

async fn post_task(
    State(app): State<Arc<App>>,
    Extension(me): Extension<UiSession>,
    Path(id): Path<String>,
    RawQuery(raw): RawQuery,
    body: Bytes,
) -> Response {
    guard!(need(&me, "operator"));
    let q = parse_query(raw.as_deref());
    let payload = guard!(body_json(&body));
    let name = payload.get("name").and_then(|v| v.as_str()).unwrap_or("");
    if name == "factoryReset" {
        guard!(need(&me, "admin"));
    }
    let cr = qget(&q, "connection_request").map(|v| v != "0").unwrap_or(true);
    let timeout = qget(&q, "timeout").and_then(|s| s.parse().ok()).or(Some(8000));
    app.db.audit(&me.username, "task", &id, &describe_task(&payload));
    let (code, body) = tasks::create_task(&app, &id, payload, cr, timeout).await;
    (code, Json(body)).into_response()
}

async fn summon(State(app): State<Arc<App>>, Extension(me): Extension<UiSession>, Path(id): Path<String>) -> Response {
    guard!(need(&me, "operator"));
    let Some(dev) = app.db.get_device(&id) else { return err(StatusCode::NOT_FOUND, "Perangkat tidak ditemukan") };
    let before = dev.last_inform;
    match tasks::summon(&app, &dev).await {
        Ok(()) => {
            app.db.audit(&me.username, "summon", &id, "");
            // give the CPE a moment to open its session so the UI shows fresh data
            for _ in 0..20 {
                tokio::time::sleep(std::time::Duration::from_millis(150)).await;
                if app.db.get_device(&id).map(|d| d.last_inform > before).unwrap_or(false) {
                    return Json(json!({"ok": true, "informed": true})).into_response();
                }
            }
            Json(json!({"ok": true, "informed": false})).into_response()
        }
        Err(e) => err(StatusCode::BAD_GATEWAY, e),
    }
}

fn tag_value(body: &Bytes) -> Option<String> {
    let v: Value = serde_json::from_slice(body).ok()?;
    let t = v.get("tag")?.as_str()?.trim().to_string();
    (!t.is_empty() && t.len() <= 64 && !t.contains(['/', '\\'])).then_some(t)
}

fn apply_tag(app: &App, id: &str, tag: &str, add: bool) -> bool {
    let Some(d) = app.db.get_device(id) else { return false };
    let mut tags = d.tags;
    if add {
        if !tags.iter().any(|t| t == tag) {
            tags.push(tag.to_string());
        }
    } else {
        tags.retain(|t| t != tag);
    }
    app.db.set_tags(id, &tags);
    true
}

async fn add_tag(State(app): State<Arc<App>>, Extension(me): Extension<UiSession>, Path(id): Path<String>, body: Bytes) -> Response {
    guard!(need(&me, "operator"));
    let Some(tag) = tag_value(&body) else { return err(StatusCode::BAD_REQUEST, "Tag tidak valid") };
    if !apply_tag(&app, &id, &tag, true) {
        return err(StatusCode::NOT_FOUND, "Perangkat tidak ditemukan");
    }
    app.db.audit(&me.username, "tag.tambah", &id, &tag);
    StatusCode::OK.into_response()
}

async fn remove_tag(State(app): State<Arc<App>>, Extension(me): Extension<UiSession>, Path((id, tag)): Path<(String, String)>) -> Response {
    guard!(need(&me, "operator"));
    if !apply_tag(&app, &id, &tag, false) {
        return err(StatusCode::NOT_FOUND, "Perangkat tidak ditemukan");
    }
    app.db.audit(&me.username, "tag.hapus", &id, &tag);
    StatusCode::OK.into_response()
}

async fn tags(State(app): State<Arc<App>>) -> Json<Value> {
    Json(json!(app.db.tag_counts().into_iter().map(|(t, c)| json!({"tag": t, "count": c})).collect::<Vec<_>>()))
}

/// Bulk actions on many devices: summon, refresh, reboot, tag, untag, delete.
async fn bulk(State(app): State<Arc<App>>, Extension(me): Extension<UiSession>, body: Bytes) -> Response {
    let v = guard!(body_json(&body));
    let action = v.get("action").and_then(|x| x.as_str()).unwrap_or("").to_string();
    let ids: Vec<String> = v
        .get("ids")
        .and_then(|x| x.as_array())
        .map(|a| a.iter().filter_map(|i| i.as_str().map(String::from)).collect())
        .unwrap_or_default();
    if ids.is_empty() || ids.len() > 1000 {
        return err(StatusCode::BAD_REQUEST, "Pilih 1–1000 perangkat");
    }
    guard!(need(&me, if action == "delete" { "admin" } else { "operator" }));
    let tag = v.get("tag").and_then(|x| x.as_str()).map(|t| t.trim().to_string()).filter(|t| !t.is_empty());
    let mut ok = 0usize;
    let mut failed: Vec<Value> = Vec::new();
    match action.as_str() {
        "tag" | "untag" => {
            let Some(tag) = tag else { return err(StatusCode::BAD_REQUEST, "Tag wajib diisi") };
            for id in &ids {
                if apply_tag(&app, id, &tag, action == "tag") { ok += 1 } else { failed.push(json!({"id": id, "error": "tidak ditemukan"})) }
            }
        }
        "delete" => {
            for id in &ids {
                if app.db.delete_device(id) { ok += 1 } else { failed.push(json!({"id": id, "error": "tidak ditemukan"})) }
            }
        }
        "summon" | "refresh" | "reboot" => {
            let sem = Arc::new(tokio::sync::Semaphore::new(32));
            let mut set = tokio::task::JoinSet::new();
            for id in ids.clone() {
                let app = app.clone();
                let sem = sem.clone();
                let action = action.clone();
                set.spawn(async move {
                    let _p = sem.acquire_owned().await;
                    let r: Result<(), String> = match action.as_str() {
                        "summon" => match app.db.get_device(&id) {
                            Some(d) => tasks::summon(&app, &d).await,
                            None => Err("tidak ditemukan".into()),
                        },
                        _ => {
                            let payload = if action == "reboot" {
                                json!({"name": "reboot"})
                            } else {
                                json!({"name": "refreshObject", "objectName": ""})
                            };
                            let (code, body) = tasks::create_task(&app, &id, payload, true, Some(0)).await;
                            if code.is_success() {
                                match body.get("connectionRequestError").and_then(|e| e.as_str()) {
                                    Some(e) => Err(format!("antri, summon gagal: {e}")),
                                    None => Ok(()),
                                }
                            } else {
                                Err(body.get("error").and_then(|e| e.as_str()).unwrap_or("gagal").to_string())
                            }
                        }
                    };
                    (id, r)
                });
            }
            while let Some(Ok((id, r))) = set.join_next().await {
                match r {
                    Ok(()) => ok += 1,
                    Err(e) => failed.push(json!({"id": id, "error": e})),
                }
            }
        }
        _ => return err(StatusCode::BAD_REQUEST, "Aksi tidak dikenal"),
    }
    app.db.audit(
        &me.username,
        &format!("massal.{action}"),
        &format!("{} perangkat", ids.len()),
        &format!("{ok} berhasil, {} gagal{}", failed.len(), v.get("tag").and_then(|t| t.as_str()).map(|t| format!(" · tag {t}")).unwrap_or_default()),
    );
    Json(json!({"ok": ok, "failed": failed})).into_response()
}

// ------------------------------------------------------------------ tasks + faults

async fn list_tasks(State(app): State<Arc<App>>) -> Json<Value> {
    Json(json!(app.db.list_tasks(None, 300).iter().map(tasks::task_json).collect::<Vec<_>>()))
}

async fn delete_task(State(app): State<Arc<App>>, Extension(me): Extension<UiSession>, Path(id): Path<i64>) -> Response {
    guard!(need(&me, "operator"));
    if app.db.delete_task(id) { StatusCode::OK.into_response() } else { err(StatusCode::NOT_FOUND, "task tidak ada") }
}

async fn retry_task(State(app): State<Arc<App>>, Extension(me): Extension<UiSession>, Path(id): Path<i64>) -> Response {
    guard!(need(&me, "operator"));
    if app.db.retry_task(id) { StatusCode::OK.into_response() } else { err(StatusCode::NOT_FOUND, "task tidak ada") }
}

async fn list_faults(State(app): State<Arc<App>>) -> Json<Value> {
    Json(json!(app
        .db
        .list_faults(None, 300)
        .into_iter()
        .map(|f| json!({"id": f.id, "device": f.device_id, "channel": f.channel, "code": f.code, "message": f.message, "detail": f.detail, "timestamp": iso(f.ts)}))
        .collect::<Vec<_>>()))
}

async fn delete_fault(State(app): State<Arc<App>>, Extension(me): Extension<UiSession>, Path(id): Path<i64>) -> Response {
    guard!(need(&me, "operator"));
    if app.db.delete_fault(id) { StatusCode::OK.into_response() } else { err(StatusCode::NOT_FOUND, "fault tidak ada") }
}

// ------------------------------------------------------------------ users (admin)

fn user_json(u: &crate::db::UserRow) -> Value {
    json!({"id": u.id, "username": u.username, "role": u.role, "disabled": u.disabled,
           "created": iso(u.created), "lastLogin": if u.last_login > 0 { json!(iso(u.last_login)) } else { Value::Null }})
}

async fn list_users(State(app): State<Arc<App>>, Extension(me): Extension<UiSession>) -> Response {
    guard!(need(&me, "admin"));
    Json(json!(app.db.list_users().iter().map(user_json).collect::<Vec<_>>())).into_response()
}

async fn create_user(State(app): State<Arc<App>>, Extension(me): Extension<UiSession>, body: Bytes) -> Response {
    guard!(need(&me, "admin"));
    let v = guard!(body_json(&body));
    let username = v.get("username").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
    let password = v.get("password").and_then(|x| x.as_str()).unwrap_or("").to_string();
    let role = v.get("role").and_then(|x| x.as_str()).unwrap_or("operator").to_string();
    if !auth::valid_username(&username) {
        return err(StatusCode::BAD_REQUEST, "Username 3–32 karakter: huruf, angka, titik, _ atau -");
    }
    if let Err(e) = auth::valid_password(&password) {
        return err(StatusCode::BAD_REQUEST, e);
    }
    if !auth::ROLES.contains(&role.as_str()) {
        return err(StatusCode::BAD_REQUEST, "Peran tidak valid");
    }
    if app.db.get_user_by_name(&username).is_some() {
        return err(StatusCode::CONFLICT, "Username sudah dipakai");
    }
    let hash = tokio::task::spawn_blocking(move || auth::hash_password(&password)).await.unwrap();
    match app.db.insert_user(&username, &hash, &role) {
        Ok(id) => {
            app.db.audit(&me.username, "user.tambah", &username, &role);
            (StatusCode::CREATED, Json(user_json(&app.db.get_user(id).unwrap()))).into_response()
        }
        Err(e) => err(StatusCode::BAD_REQUEST, e.to_string()),
    }
}

async fn update_user(State(app): State<Arc<App>>, Extension(me): Extension<UiSession>, Path(id): Path<i64>, body: Bytes) -> Response {
    guard!(need(&me, "admin"));
    let v = guard!(body_json(&body));
    let Some(user) = app.db.get_user(id) else { return err(StatusCode::NOT_FOUND, "user tidak ada") };
    let role = v.get("role").and_then(|x| x.as_str()).map(String::from);
    let disabled = v.get("disabled").and_then(|x| x.as_bool());
    let password = v.get("password").and_then(|x| x.as_str()).map(String::from);
    if let Some(r) = &role {
        if !auth::ROLES.contains(&r.as_str()) {
            return err(StatusCode::BAD_REQUEST, "Peran tidak valid");
        }
    }
    let loses_admin = user.role == "admin" && !user.disabled && (role.as_deref().map(|r| r != "admin").unwrap_or(false) || disabled == Some(true));
    if loses_admin && app.db.count_active_admins() <= 1 {
        return err(StatusCode::BAD_REQUEST, "Harus tersisa minimal satu admin aktif");
    }
    let hash = match password {
        Some(p) => {
            if let Err(e) = auth::valid_password(&p) {
                return err(StatusCode::BAD_REQUEST, e);
            }
            Some(tokio::task::spawn_blocking(move || auth::hash_password(&p)).await.unwrap())
        }
        None => None,
    };
    app.db.update_user(id, role.as_deref(), hash.as_deref(), disabled);
    if id != me.user_id || disabled == Some(true) || role.is_some() {
        app.logout_user(id);
    }
    let mut what = Vec::new();
    if let Some(r) = &role {
        what.push(format!("peran={r}"));
    }
    if let Some(d) = disabled {
        what.push(if d { "nonaktif".into() } else { "aktif".into() });
    }
    if hash.is_some() {
        what.push("reset password".into());
    }
    app.db.audit(&me.username, "user.ubah", &user.username, &what.join(", "));
    Json(user_json(&app.db.get_user(id).unwrap())).into_response()
}

async fn delete_user(State(app): State<Arc<App>>, Extension(me): Extension<UiSession>, Path(id): Path<i64>) -> Response {
    guard!(need(&me, "admin"));
    if id == me.user_id {
        return err(StatusCode::BAD_REQUEST, "Tidak bisa menghapus akun sendiri");
    }
    let Some(user) = app.db.get_user(id) else { return err(StatusCode::NOT_FOUND, "user tidak ada") };
    if user.role == "admin" && !user.disabled && app.db.count_active_admins() <= 1 {
        return err(StatusCode::BAD_REQUEST, "Harus tersisa minimal satu admin aktif");
    }
    app.db.delete_user(id);
    app.logout_user(id);
    app.db.audit(&me.username, "user.hapus", &user.username, "");
    StatusCode::OK.into_response()
}

// ------------------------------------------------------------------ settings + audit (admin)

async fn get_settings(State(app): State<Arc<App>>, Extension(me): Extension<UiSession>) -> Response {
    guard!(need(&me, "admin"));
    let s = app.settings();
    let mut v = serde_json::to_value(&s).unwrap();
    v["option43"] = json!(option43_hex(&s.acs_url));
    Json(v).into_response()
}

async fn put_settings(State(app): State<Arc<App>>, Extension(me): Extension<UiSession>, body: Bytes) -> Response {
    guard!(need(&me, "admin"));
    let v = guard!(body_json(&body));
    let Value::Object(m) = v else { return err(StatusCode::BAD_REQUEST, "objek JSON diharapkan") };
    let mut changed = Vec::new();
    let mut kv = HashMap::new();
    for (k, val) in m {
        if !KEYS.contains(&k.as_str()) {
            continue;
        }
        let s = match val {
            Value::String(s) => s.trim().to_string(),
            Value::Number(n) => n.to_string(),
            Value::Null => String::new(),
            _ => return err(StatusCode::BAD_REQUEST, format!("{k}: nilai tidak valid")),
        };
        if k == "periodicInformInterval" && !s.is_empty() && s.parse::<u32>().is_err() {
            return err(StatusCode::BAD_REQUEST, "Interval inform harus angka detik");
        }
        if k == "acsUrl" && !s.is_empty() && !(s.starts_with("http://") || s.starts_with("https://")) {
            return err(StatusCode::BAD_REQUEST, "ACS URL harus diawali http:// atau https://");
        }
        if app.settings().get(&k).as_deref() != Some(s.as_str()) {
            changed.push(if k.to_lowercase().contains("password") { format!("{k}=••••") } else { format!("{k}={s}") });
        }
        kv.insert(k, s);
    }
    for (k, s) in &kv {
        app.db.set_setting(k, s);
    }
    app.settings.write().apply(&kv);
    if !changed.is_empty() {
        app.db.audit(&me.username, "pengaturan.ubah", "", &changed.join(", "));
    }
    get_settings(State(app), Extension(me)).await
}

async fn list_audit(State(app): State<Arc<App>>, Extension(me): Extension<UiSession>) -> Response {
    guard!(need(&me, "admin"));
    Json(json!(app
        .db
        .list_audit(500)
        .into_iter()
        .map(|a| json!({"id": a.id, "ts": iso(a.ts), "user": a.username, "action": a.action, "target": a.target, "detail": a.detail}))
        .collect::<Vec<_>>()))
    .into_response()
}

// ------------------------------------------------------------------ files

async fn list_files(State(app): State<Arc<App>>) -> Json<Value> {
    Json(json!(crate::nbi::files_json(&app)))
}

async fn upload_file(
    State(app): State<Arc<App>>,
    Extension(me): Extension<UiSession>,
    Path(name): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    guard!(need(&me, "operator"));
    match crate::nbi::store_file(&app, &name, &body, &headers).await {
        Ok(()) => {
            app.db.audit(&me.username, "file.upload", &name, &format!("{} byte", body.len()));
            StatusCode::OK.into_response()
        }
        Err(r) => r,
    }
}

async fn delete_file(State(app): State<Arc<App>>, Extension(me): Extension<UiSession>, Path(name): Path<String>) -> Response {
    guard!(need(&me, "operator"));
    match crate::nbi::remove_file(&app, &name).await {
        Ok(()) => {
            app.db.audit(&me.username, "file.hapus", &name, "");
            StatusCode::OK.into_response()
        }
        Err(r) => r,
    }
}

#[cfg(test)]
mod sort_tests {
    use super::*;
    use crate::db::{Db, DeviceRow};

    fn dev(id: &str, serial: &str, last_inform: i64) -> DeviceRow {
        DeviceRow { id: id.into(), serial: serial.into(), last_inform, ..Default::default() }
    }
    fn sum(rows: &[(&str, &str)]) -> Value {
        summarize(rows.iter().map(|(p, v)| (p.to_string(), v.to_string())).collect())
    }
    fn order(devs: &[DeviceRow]) -> Vec<&str> {
        devs.iter().map(|d| d.id.as_str()).collect()
    }
    const PPP: &str = "InternetGatewayDevice.WANDevice.1.WANConnectionDevice.1.WANPPPConnection.1.Username";
    const IP: &str = "InternetGatewayDevice.WANDevice.1.WANConnectionDevice.1.WANPPPConnection.1.ExternalIPAddress";
    const RX: &str = "InternetGatewayDevice.WANDevice.1.X_GponInterafceConfig.RXPower";
    const UP: &str = "InternetGatewayDevice.DeviceInfo.UpTime";

    #[test]
    fn text_sort_az_za_missing_last_ties_by_id() {
        let mut devs = vec![dev("d", "S4", 1), dev("a", "S1", 1), dev("c", "S3", 1), dev("b", "S2", 1), dev("e", "S5", 1)];
        let s: HashMap<String, Value> = [
            ("a", sum(&[(PPP, "budi")])),
            ("b", sum(&[(PPP, "Andi")])),
            ("c", sum(&[(PPP, "citra")])),
            ("d", sum(&[(PPP, "andi")])), // same as b ignoring case: tie broken by id
            ("e", sum(&[])),              // no PPPoE
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
        sort_devices(&mut devs, SortKey::Pppoe, false, &s);
        assert_eq!(order(&devs), ["b", "d", "a", "c", "e"]);
        sort_devices(&mut devs, SortKey::Pppoe, true, &s);
        assert_eq!(order(&devs), ["c", "a", "b", "d", "e"], "Z-A, missing value still last, ties still by id");
        sort_devices(&mut devs, SortKey::Serial, true, &HashMap::new());
        assert_eq!(order(&devs), ["e", "d", "c", "b", "a"]);
    }

    #[test]
    fn numeric_columns_sort_by_number() {
        let mut devs = vec![dev("a", "A", 30), dev("b", "B", 10), dev("c", "C", 20), dev("d", "D", 5)];
        let s: HashMap<String, Value> = [
            // raw 0.1 uW (79 = -21.0 dBm) and dBm values must compare in dBm
            ("a", sum(&[(RX, "-25.5"), (IP, "10.0.0.20"), (UP, "100")])),
            ("b", sum(&[(RX, "79"), (IP, "10.0.0.3"), (UP, "9")])),
            ("c", sum(&[(RX, "-19.2"), (IP, "9.255.0.1"), (UP, "86400")])),
            ("d", sum(&[(RX, "nan"), (IP, "0.0.0.0")])),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
        sort_devices(&mut devs, SortKey::Rx, false, &s);
        assert_eq!(order(&devs), ["a", "b", "c", "d"], "-25.5 < -21.0 < -19.2, unreadable last");
        sort_devices(&mut devs, SortKey::WanIp, false, &s);
        assert_eq!(order(&devs), ["d", "c", "b", "a"], "IPs compare numerically, not as text");
        sort_devices(&mut devs, SortKey::Uptime, true, &s);
        assert_eq!(order(&devs), ["c", "a", "b", "d"]);
        sort_devices(&mut devs, SortKey::Inform, false, &HashMap::new());
        assert_eq!(order(&devs), ["d", "b", "c", "a"]);
    }

    #[test]
    fn unknown_sort_key_is_ignored() {
        assert_eq!(SortKey::parse("lastInform"), Some(SortKey::Inform));
        assert_eq!(SortKey::parse("id; DROP TABLE devices"), None);
        assert_eq!(SortKey::parse(""), None);
    }

    /// More devices than one IN(...) chunk: every row comes back, and pages of the sorted list
    /// cover each device exactly once.
    #[test]
    fn chunked_rows_and_stable_pages() {
        let db = Db::open(":memory:").unwrap();
        let n = 1234;
        let ids: Vec<String> = (0..n).map(|i| format!("dev{i:05}")).collect();
        for (i, id) in ids.iter().enumerate() {
            // every 3rd device shares the same PPPoE name to force ties
            db.upsert_values(id, &[(PPP.into(), format!("user{}", (i / 3) % 97), "xsd:string".into()), (UP.into(), "5".into(), "xsd:unsignedInt".into())], 1);
        }
        let rows = db.summary_rows_like(&ids, SortKey::Pppoe.patterns());
        assert_eq!(rows.len(), n, "one PPPoE row per device, none lost between chunks");
        let mut by: HashMap<String, Vec<(String, String)>> = HashMap::new();
        for (d, p, v) in rows {
            by.entry(d).or_default().push((p, v));
        }
        let s: HashMap<String, Value> = by.into_iter().map(|(d, r)| (d, summarize(r))).collect();
        let mut devs: Vec<DeviceRow> = ids.iter().rev().map(|id| dev(id, id, 1)).collect();
        sort_devices(&mut devs, SortKey::Pppoe, true, &s);
        let mut again = devs.clone();
        again.reverse();
        sort_devices(&mut again, SortKey::Pppoe, true, &s);
        assert_eq!(order(&devs), order(&again), "same input set -> same order whatever the starting order");
        let mut seen = std::collections::HashSet::new();
        for page in devs.chunks(50) {
            for d in page {
                assert!(seen.insert(d.id.clone()), "device on two pages");
            }
        }
        assert_eq!(seen.len(), n);
    }

    /// Timing of the sort path on a realistic size (2000 ONTs x 300 params); run with --ignored.
    #[test]
    #[ignore]
    fn bench_sort_2000_devices() {
        let db = Db::open(":memory:").unwrap();
        let ids: Vec<String> = (0..2000).map(|i| format!("dev{i:05}")).collect();
        for (i, id) in ids.iter().enumerate() {
            let mut vals: Vec<(String, String, String)> =
                (0..295).map(|k| (format!("InternetGatewayDevice.X.{k}.Value"), "x".into(), "xsd:string".into())).collect();
            vals.push((PPP.into(), format!("user{i}"), "xsd:string".into()));
            vals.push((IP.into(), format!("10.{}.{}.1", i / 250, i % 250), "xsd:string".into()));
            vals.push((RX.into(), format!("-{}.5", 15 + i % 15), "xsd:string".into()));
            vals.push((UP.into(), format!("{}", i * 37), "xsd:unsignedInt".into()));
            db.upsert_values(id, &vals, 1);
        }
        for key in [SortKey::Pppoe, SortKey::WanIp, SortKey::Rx, SortKey::Uptime] {
            let t = std::time::Instant::now();
            let mut by: HashMap<String, Vec<(String, String)>> = HashMap::new();
            for (d, p, v) in db.summary_rows_like(&ids, key.patterns()) {
                by.entry(d).or_default().push((p, v));
            }
            let s: HashMap<String, Value> = by.into_iter().map(|(d, r)| (d, summarize(r))).collect();
            let mut devs: Vec<DeviceRow> = ids.iter().map(|id| dev(id, id, 1)).collect();
            sort_devices(&mut devs, key, false, &s);
            eprintln!("BENCH {key:?}: {:?}", t.elapsed());
        }
    }
}

//! CWMP session engine: Inform handling, RPC queueing and response processing.

use crate::app::App;
use crate::db::InformInfo;
use crate::soap::{self, CpeMsg, Envelope, Inform};
use crate::util::{basic_auth_ok, device_id, now_ms, rand_hex};
use axum::body::Bytes;
use axum::extract::{ConnectInfo, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Router;
use serde_json::json;
use std::collections::{HashSet, VecDeque};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Hard cap on RPCs per session, protects against CPEs that loop.
const MAX_RPCS_PER_SESSION: u32 = 1000;

#[derive(Debug, Clone)]
pub enum Rpc {
    Gpv(Vec<String>),
    Gpn { path: String, next_level: bool },
    Spv(Vec<(String, String, String)>),
    Add(String),
    Del(String),
    Reboot,
    FactoryReset,
    Download { file_type: String, url: String, size: u64, target: String },
}

#[derive(Debug, Clone, PartialEq)]
pub enum Purpose {
    Task,
    Discovery,
    Summary,
    Provision,
    Preset,
}

#[derive(Debug, Clone)]
pub struct Step {
    pub rpc: Rpc,
    pub task_id: Option<i64>,
    /// Completing this step completes the task.
    pub last: bool,
    pub purpose: Purpose,
    /// addObject: parameter values (relative to the new instance) to set afterwards.
    pub follow: Option<Vec<(String, String, String)>>,
    /// addObject: a child object to add inside the new instance (relative name, values for it).
    pub nested: Option<(String, Option<Vec<(String, String, String)>>)>,
}

impl Step {
    pub fn new(rpc: Rpc, purpose: Purpose) -> Self {
        Self { rpc, task_id: None, last: false, purpose, follow: None, nested: None }
    }
}

pub struct Session {
    pub id: String,
    pub device_id: String,
    pub ns: String,
    pub root: String,
    pub conn_key: String,
    pub last: Instant,
    pub queue: VecDeque<Step>,
    pub current: Option<Step>,
    pub msg_id: u64,
    pub rpc_count: u32,
    pub loaded: HashSet<i64>,
}

pub fn router(app: Arc<App>) -> Router {
    Router::new().fallback(handle).with_state(app)
}

fn cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    headers.get_all(header::COOKIE).iter().find_map(|v| {
        v.to_str().ok()?.split(';').find_map(|kv| {
            let (k, v) = kv.trim().split_once('=')?;
            (k == name).then(|| v.to_string())
        })
    })
}

fn xml_resp(xml: String, set_cookie: Option<&str>) -> Response {
    let mut r = (StatusCode::OK, xml).into_response();
    let h = r.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/xml; charset=\"utf-8\""));
    h.insert("SOAPServer", HeaderValue::from_static("BillingHub-ACS"));
    if let Some(sid) = set_cookie {
        if let Ok(v) = HeaderValue::from_str(&format!("bhacs={sid}; Path=/")) {
            h.insert(header::SET_COOKIE, v);
        }
    }
    r
}

async fn handle(
    State(app): State<Arc<App>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    // Session handling is synchronous SQLite work. Run it on the blocking pool: on a small VPS/STB tokio has only
    // one or two async workers, and blocking them stalls every other connection (thousands of ONTs informing at
    // once then saw multi-second waits and connection resets).
    // All of it ends at one SQLite connection, so a few workers are enough; more only adds lock contention.
    static GATE: std::sync::OnceLock<tokio::sync::Semaphore> = std::sync::OnceLock::new();
    let gate = GATE.get_or_init(|| {
        let n = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(2);
        tokio::sync::Semaphore::new((n * 2).clamp(4, 16))
    });
    let Ok(_permit) = gate.acquire().await else { return StatusCode::SERVICE_UNAVAILABLE.into_response() };
    tokio::task::spawn_blocking(move || handle_sync(&app, addr, &headers, &body))
        .await
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

fn handle_sync(app: &Arc<App>, addr: SocketAddr, headers: &HeaderMap, body: &[u8]) -> Response {
    let st = app.settings();
    if !st.cwmp_username.is_empty() {
        let h = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok());
        if !basic_auth_ok(h, &st.cwmp_username, &st.cwmp_password) {
            return (
                StatusCode::UNAUTHORIZED,
                [(header::WWW_AUTHENTICATE, "Basic realm=\"BillingHub ACS\"")],
            )
                .into_response();
        }
    }
    let text = String::from_utf8_lossy(body);
    let env = match soap::parse(&text) {
        Ok(e) => e,
        Err(e) => {
            tracing::warn!(%addr, "invalid CWMP XML: {e}");
            return StatusCode::BAD_REQUEST.into_response();
        }
    };
    let conn_key = addr.to_string();
    let sid = cookie(headers, "bhacs").or_else(|| app.conn_index.lock().get(&conn_key).cloned());
    match env.msg {
        CpeMsg::Inform(inf) => start_session(app, inf, env.id, env.ns, addr, conn_key),
        _ => match sid {
            Some(sid) => continue_session(app, &sid, env),
            None => StatusCode::NO_CONTENT.into_response(),
        },
    }
}

fn start_session(
    app: &Arc<App>,
    inf: Inform,
    msg_id: Option<String>,
    ns: String,
    addr: SocketAddr,
    conn_key: String,
) -> Response {
    if inf.oui.is_empty() || inf.serial.is_empty() {
        tracing::warn!(%addr, "Inform without OUI/SerialNumber rejected");
        return StatusCode::BAD_REQUEST.into_response();
    }
    let now = now_ms();
    let id = device_id(&inf.oui, &inf.product_class, &inf.serial);
    let boot = inf.events.iter().any(|e| e.starts_with("1 "));
    let bootstrap = inf.events.iter().any(|e| e.starts_with("0 "));
    let root = if inf.params.iter().any(|p| p.0.starts_with("Device.")) {
        "Device."
    } else {
        "InternetGatewayDevice."
    };
    let ip = addr.ip().to_string();
    let (is_new, dev) = match app.db.inform_device(&InformInfo {
        id: &id,
        oui: &inf.oui,
        product_class: &inf.product_class,
        serial: &inf.serial,
        manufacturer: &inf.manufacturer,
        ip: &ip,
        root,
        boot,
        bootstrap,
        now,
    }) {
        Ok(x) => x,
        Err(e) => {
            tracing::error!("db error on inform: {e}");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };
    app.db.upsert_values(&id, &inf.params, now);
    end_device_sessions(app, &id);

    let sid = rand_hex(12);
    let mut s = Session {
        id: sid.clone(),
        device_id: id.clone(),
        ns: ns.clone(),
        root: root.to_string(),
        conn_key: conn_key.clone(),
        last: Instant::now(),
        queue: VecDeque::new(),
        current: None,
        msg_id: 0,
        rpc_count: 0,
        loaded: HashSet::new(),
    };

    // 1. provisioning (connection-request credentials, inform interval, ACS URL)
    let ph = app.settings().provision_hash();
    if !ph.is_empty() && (is_new || bootstrap || dev.provisioned != ph) {
        let vals = app.settings().provision_values(root);
        if !vals.is_empty() {
            s.queue.push_back(Step::new(Rpc::Spv(vals), Purpose::Provision));
        }
    }
    // 2. presets matching this inform
    let preset = crate::rules::preset_steps(app, &id, &inf.events);
    s.queue.extend(preset);
    // 3. queued tasks (NBI / UI)
    load_pending_tasks(app, &mut s);
    // 4. full discovery on first contact / bootstrap, otherwise periodic summary refresh
    if app.cfg.refresh_on_bootstrap && (is_new || bootstrap) {
        s.queue.push_back(Step::new(Rpc::Gpn { path: root.to_string(), next_level: false }, Purpose::Discovery));
        app.db.set_last_summary(&id, now);
    } else if app.cfg.summary_refresh_secs > 0 && now - dev.last_summary > app.cfg.summary_refresh_secs * 1000 {
        let leaves = app.db.leaf_paths(&id, &app.cfg.summary_prefixes(root));
        for chunk in leaves.chunks(app.cfg.gpv_chunk.max(1)) {
            s.queue.push_back(Step::new(Rpc::Gpv(chunk.to_vec()), Purpose::Summary));
        }
        app.db.set_last_summary(&id, now);
    }
    tracing::info!(device = %id, ip = %ip, events = ?inf.events, new = is_new, queued = s.queue.len(), "inform");

    app.conn_index.lock().insert(conn_key, sid.clone());
    app.sessions.lock().insert(sid.clone(), s);
    let xml = soap::envelope(&ns, msg_id.as_deref().unwrap_or("1"), &soap::inform_response());
    xml_resp(xml, Some(&sid))
}

fn continue_session(app: &Arc<App>, sid: &str, env: Envelope) -> Response {
    let Some(mut s) = app.sessions.lock().remove(sid) else {
        return StatusCode::NO_CONTENT.into_response();
    };
    s.last = Instant::now();
    let mut immediate: Option<String> = None;
    match env.msg {
        CpeMsg::Empty => {}
        CpeMsg::TransferComplete { command_key, fault_code, fault_string } => {
            if !fault_code.is_empty() && fault_code != "0" {
                app.db.insert_fault(&s.device_id, "transfer", &fault_code, &fault_string, &command_key);
            }
            immediate = Some(soap::transfer_complete_response());
        }
        CpeMsg::GetRpcMethods => immediate = Some(soap::get_rpc_methods_response()),
        CpeMsg::Fault { code, message, detail } => on_fault(app, &mut s, &code, &message, &detail),
        CpeMsg::Unknown(name) => tracing::warn!(device = %s.device_id, "unsupported CPE message {name}"),
        CpeMsg::Inform(_) => {}
        other => on_response(app, &mut s, other),
    }
    if let Some(body) = immediate {
        let xml = soap::envelope(&s.ns, env.id.as_deref().unwrap_or("1"), &body);
        app.sessions.lock().insert(sid.to_string(), s);
        return xml_resp(xml, None);
    }
    load_pending_tasks(app, &mut s);
    match next_rpc(&mut s) {
        Some(xml) => {
            app.sessions.lock().insert(sid.to_string(), s);
            xml_resp(xml, None)
        }
        None => {
            finish_session(app, s);
            StatusCode::NO_CONTENT.into_response()
        }
    }
}

fn next_rpc(s: &mut Session) -> Option<String> {
    if s.rpc_count >= MAX_RPCS_PER_SESSION {
        tracing::warn!(device = %s.device_id, "RPC cap reached, ending session");
        return None;
    }
    let step = s.queue.pop_front()?;
    s.msg_id += 1;
    s.rpc_count += 1;
    let key = format!("bh{}", s.msg_id);
    let body = match &step.rpc {
        Rpc::Gpv(n) => soap::gpv(n),
        Rpc::Gpn { path, next_level } => soap::gpn(path, *next_level),
        Rpc::Spv(v) => soap::spv(v, &key),
        Rpc::Add(o) => soap::add_object(o, &key),
        Rpc::Del(o) => soap::delete_object(o, &key),
        Rpc::Reboot => soap::reboot(&key),
        Rpc::FactoryReset => soap::factory_reset(),
        Rpc::Download { file_type, url, size, target } => soap::download(&key, file_type, url, *size, target),
    };
    let xml = soap::envelope(&s.ns, &s.msg_id.to_string(), &body);
    s.current = Some(step);
    Some(xml)
}

fn complete_task(app: &App, task_id: Option<i64>) {
    if let Some(t) = task_id {
        app.db.set_task_status(t, "done", None);
        app.task_notify.notify_waiters();
    }
}

fn on_response(app: &Arc<App>, s: &mut Session, msg: CpeMsg) {
    let Some(step) = s.current.take() else { return };
    let now = now_ms();
    let mut done = step.last;
    match (msg, &step.rpc) {
        (CpeMsg::GpvResponse(vals), _) => app.db.upsert_values(&s.device_id, &vals, now),
        (CpeMsg::GpnResponse(names), Rpc::Gpn { path, next_level }) => {
            let sync = (!*next_level && path.ends_with('.')).then_some(path.as_str());
            app.db.upsert_names(&s.device_id, &names, now, sync);
            let leaves: Vec<String> =
                names.iter().filter(|(n, _)| !n.ends_with('.')).map(|(n, _)| n.clone()).collect();
            if !leaves.is_empty() {
                let chunks: Vec<Vec<String>> =
                    leaves.chunks(app.cfg.gpv_chunk.max(1)).map(|c| c.to_vec()).collect();
                let n = chunks.len();
                for (i, c) in chunks.into_iter().enumerate().rev() {
                    s.queue.push_front(Step {
                        rpc: Rpc::Gpv(c),
                        task_id: step.task_id,
                        last: step.last && i == n - 1,
                        purpose: step.purpose.clone(),
                        follow: None,
                        nested: None,
                    });
                }
                done = false;
            }
        }
        (CpeMsg::SpvResponse(_), Rpc::Spv(vals)) => {
            app.db.upsert_values(&s.device_id, vals, now);
            if step.purpose == Purpose::Provision {
                app.db.set_provisioned(&s.device_id, &app.settings().provision_hash());
            }
        }
        (CpeMsg::AddObjectResponse { instance }, Rpc::Add(obj)) => {
            let new_path = format!("{obj}{instance}.");
            let mk = |rpc: Rpc| Step { rpc, task_id: step.task_id, last: false, purpose: step.purpose.clone(), follow: None, nested: None };
            let mut front = Vec::new();
            if let Some(vals) = step.follow.as_ref().filter(|v| !v.is_empty()) {
                front.push(mk(Rpc::Spv(
                    vals.iter().map(|(n, v, t)| (format!("{new_path}{n}"), v.clone(), t.clone())).collect(),
                )));
            }
            if let Some((child, vals)) = &step.nested {
                let mut c = child.trim_start_matches('.').to_string();
                if !c.ends_with('.') {
                    c.push('.');
                }
                let mut st = mk(Rpc::Add(format!("{new_path}{c}")));
                st.follow = vals.clone();
                front.push(st);
            }
            front.push(mk(Rpc::Gpn { path: new_path, next_level: false }));
            if let Some(l) = front.last_mut() {
                l.last = step.last;
            }
            for st in front.into_iter().rev() {
                s.queue.push_front(st);
            }
            done = false;
        }
        (CpeMsg::DeleteObjectResponse, Rpc::Del(obj)) => app.db.delete_prefix(&s.device_id, obj),
        (CpeMsg::RebootResponse, _) | (CpeMsg::FactoryResetResponse, _) | (CpeMsg::DownloadResponse(_), _) => {}
        (m, r) => tracing::warn!(device = %s.device_id, "unexpected response {m:?} for {r:?}"),
    }
    if done {
        complete_task(app, step.task_id);
    }
}

fn on_fault(app: &Arc<App>, s: &mut Session, code: &str, message: &str, detail: &str) {
    let step = s.current.take();
    // Background summary refresh / first-contact discovery: one stale name (a Hosts/Process instance that is gone),
    // a name the CPE lists in GetParameterNames but refuses to read (some ONTs, e.g. GM220-S), or a chunk too big
    // for the CPE makes it reject the whole GetParameterValues. Split the chunk instead of recording a fault and
    // losing the other values; a single name the CPE reports as invalid is dropped from the cache so it is not
    // asked for again.
    if let Some(st) = step
        .as_ref()
        .filter(|x| matches!(x.purpose, Purpose::Summary | Purpose::Discovery) && x.task_id.is_none())
    {
        if let Rpc::Gpv(names) = &st.rpc {
            if names.len() > 1 {
                let (a, b) = names.split_at(names.len() / 2);
                s.queue.push_front(Step::new(Rpc::Gpv(b.to_vec()), st.purpose.clone()));
                s.queue.push_front(Step::new(Rpc::Gpv(a.to_vec()), st.purpose.clone()));
                tracing::debug!(device = %s.device_id, code, n = names.len(), "read chunk rejected, splitting");
                return;
            }
            if let Some(name) = names.first() {
                if code == "9005" {
                    app.db.delete_param(&s.device_id, name);
                    tracing::info!(device = %s.device_id, param = %name, "parameter not readable on CPE, removed");
                } else {
                    tracing::warn!(device = %s.device_id, param = %name, code, message, "parameter read failed");
                }
                return;
            }
        }
    }
    let channel = match step.as_ref().map(|x| &x.purpose) {
        Some(Purpose::Task) => "task",
        Some(Purpose::Discovery) => "discovery",
        Some(Purpose::Summary) => "summary",
        Some(Purpose::Provision) => "provision",
        Some(Purpose::Preset) => "preset",
        None => "session",
    };
    tracing::warn!(device = %s.device_id, channel, code, message, "CPE fault");
    app.db.insert_fault(&s.device_id, channel, code, message, detail);
    if let Some(st) = step {
        if st.purpose == Purpose::Provision {
            // don't retry a rejected provisioning on every inform; next bootstrap retries
            app.db.set_provisioned(&s.device_id, &app.settings().provision_hash());
        }
        if let Some(t) = st.task_id {
            app.db.set_task_status(t, "fault", Some(&json!({"code": code, "message": message, "detail": detail})));
            s.queue.retain(|x| x.task_id != Some(t));
            app.task_notify.notify_waiters();
        }
    }
}

fn load_pending_tasks(app: &Arc<App>, s: &mut Session) {
    for t in app.db.pending_tasks(&s.device_id) {
        if !s.loaded.insert(t.id) {
            continue;
        }
        match crate::tasks::to_steps(app, &s.root, &t) {
            Ok(steps) => {
                app.db.set_task_status(t.id, "running", None);
                s.queue.extend(steps);
            }
            Err(e) => {
                app.db.set_task_status(t.id, "fault", Some(&json!({"code": "invalid", "message": e.to_string()})));
                app.task_notify.notify_waiters();
            }
        }
    }
}

fn finish_session(app: &App, s: Session) {
    {
        let mut idx = app.conn_index.lock();
        if idx.get(&s.conn_key) == Some(&s.id) {
            idx.remove(&s.conn_key);
        }
    }
    // anything still "running" was not completed in this session -> retry next time
    app.db.reset_running(&s.device_id);
    tracing::debug!(device = %s.device_id, rpcs = s.rpc_count, "session end");
}

fn end_device_sessions(app: &App, device_id: &str) {
    let old: Vec<Session> = {
        let mut map = app.sessions.lock();
        let ids: Vec<String> = map.iter().filter(|(_, s)| s.device_id == device_id).map(|(k, _)| k.clone()).collect();
        ids.into_iter().filter_map(|k| map.remove(&k)).collect()
    };
    for s in old {
        finish_session(app, s);
    }
}

/// Drop sessions idle longer than the configured timeout.
pub fn expire_sessions(app: &App) {
    let timeout = Duration::from_secs(app.cfg.session_timeout_secs);
    let old: Vec<Session> = {
        let mut map = app.sessions.lock();
        let ids: Vec<String> =
            map.iter().filter(|(_, s)| s.last.elapsed() > timeout).map(|(k, _)| k.clone()).collect();
        ids.into_iter().filter_map(|k| map.remove(&k)).collect()
    };
    for s in old {
        tracing::debug!(device = %s.device_id, "session timed out");
        finish_session(app, s);
    }
}

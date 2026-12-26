//! CWMP session engine: Inform handling, RPC queueing and response processing.

use crate::app::App;
use crate::db::InformInfo;
use crate::soap::{self, CpeMsg, Envelope, Inform};
use crate::util::{basic_auth_ok, device_id, legacy_device_id, md5_hex, now_ms, rand_hex};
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

const REALM: &str = "BillingHub ACS";
/// Nonces stay valid this long; they are stateless (timestamp + keyed hash), so any worker can check them.
const NONCE_TTL_SECS: u64 = 900;

fn nonce_secret() -> &'static str {
    static S: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    S.get_or_init(|| rand_hex(16))
}

fn nonce_at(ts: u64) -> String {
    format!("{ts:x}{}", &md5_hex(&format!("{}:{ts}", nonce_secret()))[..20])
}

fn new_nonce() -> String {
    nonce_at(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0))
}

fn nonce_valid(n: &str) -> bool {
    if n.len() <= 20 {
        return false;
    }
    let Ok(ts) = u64::from_str_radix(&n[..n.len() - 20], 16) else { return false };
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    ts <= now + 60 && now - ts.min(now) <= NONCE_TTL_SECS && crate::util::secure_eq(&nonce_at(ts), n)
}

/// Is this request part of a CWMP session that already started (and so already authenticated)?
fn in_session(app: &Arc<App>, headers: &HeaderMap, conn_key: &str) -> bool {
    let sid = cookie(headers, "bhacs").or_else(|| app.conn_index.lock().get(conn_key).cloned());
    sid.is_some_and(|s| app.sessions.lock().contains_key(&s))
}

/// Check an HTTP Digest Authorization header (RFC 2617/7616 MD5, MD5-sess; qop none, auth, auth-int)
/// against the expected credentials and a nonce this ACS issued.
pub fn digest_auth_ok(header: &str, user: &str, pass: &str, method: &str, body: &[u8]) -> bool {
    let (scheme, m) = crate::cr::parse_challenge(header);
    if scheme != "digest" {
        return false;
    }
    let g = |k: &str| m.get(k).map(String::as_str).unwrap_or("");
    if !crate::util::secure_eq(g("username"), user) || g("realm") != REALM || !nonce_valid(g("nonce")) {
        return false;
    }
    digest_response_ok(&m, pass, method, body)
}

/// The response hash check alone (no nonce / realm policy), split out so it can be tested with RFC vectors.
fn digest_response_ok(m: &std::collections::HashMap<String, String>, pass: &str, method: &str, body: &[u8]) -> bool {
    let g = |k: &str| m.get(k).map(String::as_str).unwrap_or("");
    let (user, realm, nonce, uri, qop) = (g("username"), g("realm"), g("nonce"), g("uri"), g("qop"));
    let mut ha1 = md5_hex(&format!("{user}:{realm}:{pass}"));
    match g("algorithm").to_ascii_lowercase().as_str() {
        "" | "md5" => {}
        "md5-sess" => ha1 = md5_hex(&format!("{ha1}:{nonce}:{}", g("cnonce"))),
        _ => return false,
    }
    let ha2 = match qop {
        "auth-int" => {
            use md5::{Digest, Md5};
            md5_hex(&format!("{method}:{uri}:{:x}", Md5::digest(body)))
        }
        _ => md5_hex(&format!("{method}:{uri}")),
    };
    // any other qop value is hashed as sent, like GenieACS (some firmwares send e.g. qop="aut")
    let expect = match qop {
        "" => md5_hex(&format!("{ha1}:{nonce}:{ha2}")),
        _ if g("nc").is_empty() || g("cnonce").is_empty() => return false,
        _ => md5_hex(&format!("{ha1}:{nonce}:{}:{}:{qop}:{ha2}", g("nc"), g("cnonce"))),
    };
    crate::util::secure_eq(&expect, &g("response").to_ascii_lowercase())
}

fn handle_sync(app: &Arc<App>, addr: SocketAddr, headers: &HeaderMap, body: &[u8]) -> Response {
    let st = app.settings();
    if !st.cwmp_username.is_empty() && !app.cfg.cwmp_auth_optional {
        let h = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok());
        let digest = app.cfg.cwmp_auth_digest;
        let ok = basic_auth_ok(h, &st.cwmp_username, &st.cwmp_password)
            || (digest && h.is_some_and(|h| digest_auth_ok(h, &st.cwmp_username, &st.cwmp_password, "POST", body)))
            // like GenieACS, credentials are checked when the session starts: a Digest CPE need not repeat them
            // on every request of a session that already authenticated
            || (digest && in_session(app, headers, &addr.to_string()));
        if !ok {
            let mut r = (StatusCode::UNAUTHORIZED, "Unauthorized").into_response();
            let hs = r.headers_mut();
            if digest {
                let d = format!(r#"Digest realm="{REALM}", qop="auth,auth-int", nonce="{}", algorithm=MD5"#, new_nonce());
                if let Ok(v) = HeaderValue::from_str(&d) {
                    hs.append(header::WWW_AUTHENTICATE, v);
                }
            }
            hs.append(header::WWW_AUTHENTICATE, HeaderValue::from_static("Basic realm=\"BillingHub ACS\""));
            return r;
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
    // GenieACS-format id; a device registered by an older version under the legacy id keeps that record
    let id = {
        let g = device_id(&inf.oui, &inf.product_class, &inf.serial);
        let l = legacy_device_id(&inf.oui, &inf.product_class, &inf.serial);
        if l != g && app.db.get_device(&g).is_none() && app.db.get_device(&l).is_some() { l } else { g }
    };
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

    // 1. provisioning (ACS credentials, connection-request credentials, inform interval, ACS URL): on first
    //    contact, bootstrap, when the values change and once a day (GenieACS `inform` provision, {value: daily})
    let pkey = provision_key(app, now);
    if !pkey.is_empty() && (is_new || bootstrap || dev.provisioned != pkey) {
        let vals = app.settings().provision_values(root, inf.manufacturer.eq_ignore_ascii_case("MikroTik"));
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
        app.refresh_marks.lock().entry(id.clone()).or_default().0 = now;
    } else {
        // 5. fast-changing values (RX power, uptime, WAN IP, WiFi clients, hosts), and new / gone hosts
        live_refresh(app, &mut s, root, now);
    }
    if is_new || bootstrap {
        app.refresh_marks.lock().insert(id.clone(), (now, now));
    }
    tracing::info!(device = %id, ip = %ip, events = ?inf.events, new = is_new, queued = s.queue.len(), "inform");

    app.conn_index.lock().insert(conn_key, sid.clone());
    app.sessions.lock().insert(sid.clone(), s);
    let xml = soap::envelope(&ns, msg_id.as_deref().unwrap_or("1"), &soap::inform_response());
    xml_resp(xml, Some(&sid))
}

/// Provisioning fingerprint plus the day number: devices are re-provisioned when the values change and daily.
fn provision_key(app: &App, now: i64) -> String {
    let ph = app.settings().provision_hash();
    if ph.is_empty() {
        return ph;
    }
    format!("{ph}|{}", now / 86_400_000)
}

/// Leaves re-read by the live refresh, relative to the data-model root (VP read paths are added).
const LIVE_IGD: &[&str] = &[
    "DeviceInfo.UpTime",
    "WANDevice.*.WANConnectionDevice.*.WANPPPConnection.*.ExternalIPAddress",
    "WANDevice.*.WANConnectionDevice.*.WANPPPConnection.*.ConnectionStatus",
    "WANDevice.*.WANConnectionDevice.*.WANPPPConnection.*.Uptime",
    "WANDevice.*.WANConnectionDevice.*.WANIPConnection.*.ExternalIPAddress",
    "WANDevice.*.WANConnectionDevice.*.WANIPConnection.*.ConnectionStatus",
    "LANDevice.1.WLANConfiguration.*.TotalAssociations",
    "LANDevice.1.WLANConfiguration.*.AssociatedDevice.*.AssociatedDeviceIPAddress",
    "LANDevice.1.WLANConfiguration.*.AssociatedDevice.*.AssociatedDeviceMACAddress",
    "LANDevice.1.Hosts.HostNumberOfEntries",
    "LANDevice.1.Hosts.Host.*.HostName",
    "LANDevice.1.Hosts.Host.*.IPAddress",
    "LANDevice.1.Hosts.Host.*.MACAddress",
    "LANDevice.1.Hosts.Host.*.InterfaceType",
    "LANDevice.1.Hosts.Host.*.Active",
];
const LIVE_TR181: &[&str] = &[
    "DeviceInfo.UpTime",
    "PPP.Interface.*.Status",
    "PPP.Interface.*.IPCP.LocalIPAddress",
    "IP.Interface.*.IPv4Address.*.IPAddress",
    "WiFi.AccessPoint.*.AssociatedDeviceNumberOfEntries",
    "Hosts.HostNumberOfEntries",
    "Hosts.Host.*.HostName",
    "Hosts.Host.*.IPAddress",
    "Hosts.Host.*.PhysAddress",
    "Hosts.Host.*.Active",
];
/// Virtual parameters whose sources are re-read by the live refresh (GenieACS default provision: every inform).
const LIVE_VPARAMS: &[&str] = &["RXPower", "gettemp", "pppoeIP", "IPTR069", "getdeviceuptime", "getpppuptime", "activedevices"];

fn live_refresh(app: &App, s: &mut Session, root: &str, now: i64) {
    let (live_due, hosts_due) = {
        let marks = app.refresh_marks.lock();
        let (l, h) = marks.get(&s.device_id).copied().unwrap_or((0, 0));
        (
            app.cfg.live_refresh_secs > 0 && now - l >= app.cfg.live_refresh_secs * 1000,
            app.cfg.hosts_refresh_secs > 0 && now - h >= app.cfg.hosts_refresh_secs * 1000,
        )
    };
    if !live_due && !hosts_due {
        return;
    }
    let igd = root != "Device.";
    // new / gone instances first (GetParameterNames syncs the subtree; its values are read right after)
    let mut discovered: Vec<String> = Vec::new();
    if hosts_due {
        let hosts = format!("{root}{}", if igd { "LANDevice.1.Hosts." } else { "Hosts." });
        let mut subtrees = vec![hosts];
        if igd {
            let rows = app.db.get_params_matching(
                &s.device_id,
                &[format!("{root}LANDevice.1.WLANConfiguration.*.TotalAssociations"), format!("{root}LANDevice.1.WLANConfiguration.*.AssociatedDevice.*.AssociatedDeviceMACAddress")],
            );
            let mut slots: Vec<String> = rows
                .iter()
                .filter(|r| !r.path.ends_with(".TotalAssociations") || r.value.as_deref().and_then(|v| v.trim().parse::<i64>().ok()).unwrap_or(0) > 0)
                .filter_map(|r| r.path.split('.').nth(4).map(|n| format!("{root}LANDevice.1.WLANConfiguration.{n}.AssociatedDevice.")))
                .collect();
            slots.sort();
            slots.dedup();
            subtrees.extend(slots);
        }
        for p in subtrees {
            // only subtrees the CPE has (an unknown path would fault)
            if app.db.get_param(&s.device_id, &p).is_some() {
                discovered.push(p.clone());
                s.queue.push_back(Step::new(Rpc::Gpn { path: p, next_level: false }, Purpose::Summary));
            }
        }
    }
    if live_due {
        let mut pats: Vec<String> = (if igd { LIVE_IGD } else { LIVE_TR181 }).iter().map(|p| format!("{root}{p}")).collect();
        for (name, def) in crate::rules::vparams(app) {
            if LIVE_VPARAMS.contains(&name.as_str()) {
                pats.extend(def.read.iter().filter(|p| p.starts_with(root)).cloned());
            }
        }
        pats.sort();
        pats.dedup();
        let leaves: Vec<String> = app
            .db
            .get_params_matching(&s.device_id, &pats)
            .into_iter()
            .map(|r| r.path)
            .filter(|p| !discovered.iter().any(|d| p.starts_with(d.as_str())))
            .collect();
        for chunk in leaves.chunks(app.cfg.gpv_chunk.max(1)) {
            s.queue.push_back(Step::new(Rpc::Gpv(chunk.to_vec()), Purpose::Summary));
        }
    }
    let mut marks = app.refresh_marks.lock();
    let m = marks.entry(s.device_id.clone()).or_default();
    if live_due {
        m.0 = now;
    }
    if hosts_due {
        m.1 = now;
    }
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
                app.db.set_provisioned(&s.device_id, &provision_key(app, now));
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
    // Provisioning rejected as a whole (one name the CPE does not have or will not set, e.g. 9005 / 9007 /
    // 9008): set the values one by one so the others still apply; a value rejected alone is only logged.
    if let Some(st) = step.as_ref().filter(|x| x.purpose == Purpose::Provision && x.task_id.is_none()) {
        if let Rpc::Spv(vals) = &st.rpc {
            if vals.len() > 1 {
                for v in vals.iter().rev() {
                    s.queue.push_front(Step::new(Rpc::Spv(vec![v.clone()]), Purpose::Provision));
                }
                tracing::debug!(device = %s.device_id, code, n = vals.len(), "provisioning rejected, setting values one by one");
                return;
            }
            tracing::info!(device = %s.device_id, param = ?vals.first().map(|v| &v.0), code, message, "provisioning value not accepted by CPE");
            app.db.set_provisioned(&s.device_id, &provision_key(app, now_ms()));
            return;
        }
    }
    // Preset values rejected as a whole: set them one by one; only a value rejected alone is a fault.
    if let Some(st) = step.as_ref().filter(|x| x.purpose == Purpose::Preset && x.task_id.is_none()) {
        if let Rpc::Spv(vals) = &st.rpc {
            if vals.len() > 1 {
                for v in vals.iter().rev() {
                    s.queue.push_front(Step::new(Rpc::Spv(vec![v.clone()]), Purpose::Preset));
                }
                return;
            }
            if let Some((path, value, _)) = vals.first() {
                crate::rules::preset_rejected(app, &s.device_id, path, value);
            }
        }
    }
    // Background GetParameterNames of a host / WiFi-client subtree the CPE refuses: nothing to record.
    if let Some(Rpc::Gpn { path, .. }) = step.as_ref().filter(|x| x.purpose == Purpose::Summary && x.task_id.is_none()).map(|x| &x.rpc) {
        tracing::debug!(device = %s.device_id, path = %path, code, "subtree discovery rejected");
        return;
    }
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
    // a task fault gets the GenieACS channel name "task_<id>" so `DELETE /faults/<device>:task_<id>` finds it
    let channel = match step.as_ref().and_then(|x| x.task_id) {
        Some(t) if channel == "task" => format!("task_{t}"),
        _ => channel.to_string(),
    };
    tracing::warn!(device = %s.device_id, channel = %channel, code, message, "CPE fault");
    app.db.insert_fault(&s.device_id, &channel, code, message, detail);
    if let Some(st) = step {
        if st.purpose == Purpose::Provision {
            // don't retry a rejected provisioning on every inform; retried tomorrow / on bootstrap
            app.db.set_provisioned(&s.device_id, &provision_key(app, now_ms()));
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

#[cfg(test)]
mod digest_tests {
    use super::*;

    fn map(h: &str) -> std::collections::HashMap<String, String> {
        crate::cr::parse_challenge(h).1
    }

    #[test]
    fn rfc2617_vector() {
        let m = map(r#"Digest username="Mufasa", realm="testrealm@host.com", nonce="dcd98b7102dd2f0e8b11d0f600bfb0c093", uri="/dir/index.html", qop=auth, nc=00000001, cnonce="0a4f113b", response="6629fae49393a05397450978507c4ef1", opaque="5ccc069c403ebaf9f0171e9517f40e41""#);
        assert!(digest_response_ok(&m, "Circle Of Life", "GET", b""));
        assert!(!digest_response_ok(&m, "salah", "GET", b""));
        assert!(!digest_response_ok(&m, "Circle Of Life", "POST", b""));
    }

    #[test]
    fn issued_nonce_roundtrip() {
        let ch = map(&format!(r#"Digest realm="{REALM}", qop="auth,auth-int", nonce="{}""#, new_nonce()));
        let h = crate::cr::digest_header("acs", "rahasia", "POST", "/", &ch);
        assert!(digest_auth_ok(&h, "acs", "rahasia", "POST", b"<x/>"));
        assert!(!digest_auth_ok(&h, "acs", "salah", "POST", b"<x/>"));
        assert!(!digest_auth_ok(&h, "lain", "rahasia", "POST", b"<x/>"));
        // no qop (RFC 2069 style CPEs)
        let ch2 = map(&format!(r#"Digest realm="{REALM}", nonce="{}""#, new_nonce()));
        assert!(digest_auth_ok(&crate::cr::digest_header("acs", "rahasia", "POST", "/", &ch2), "acs", "rahasia", "POST", b""));
        // a nonce we did not issue, or an expired one, is refused
        let forged = map(&format!(r#"Digest realm="{REALM}", qop="auth", nonce="{}""#, "65000000aaaaaaaaaaaaaaaaaaaa"));
        assert!(!digest_auth_ok(&crate::cr::digest_header("acs", "rahasia", "POST", "/", &forged), "acs", "rahasia", "POST", b""));
        let old = map(&format!(r#"Digest realm="{REALM}", qop="auth", nonce="{}""#, nonce_at(1_000_000)));
        assert!(!digest_auth_ok(&crate::cr::digest_header("acs", "rahasia", "POST", "/", &old), "acs", "rahasia", "POST", b""));
        assert!(!digest_auth_ok("Basic YWNzOnJhaGFzaWE=", "acs", "rahasia", "POST", b""));
    }

    #[test]
    fn auth_int_and_md5_sess() {
        let nonce = new_nonce();
        let (ha1, body) = (md5_hex(&format!("acs:{REALM}:rahasia")), b"<soap/>");
        use md5::{Digest, Md5};
        let ha2 = md5_hex(&format!("POST:/:{:x}", Md5::digest(body)));
        let resp = md5_hex(&format!("{ha1}:{nonce}:00000001:abcd:auth-int:{ha2}"));
        let h = format!(r#"Digest username="acs", realm="{REALM}", nonce="{nonce}", uri="/", qop=auth-int, nc=00000001, cnonce="abcd", response="{resp}""#);
        assert!(digest_auth_ok(&h, "acs", "rahasia", "POST", body));
        assert!(!digest_auth_ok(&h, "acs", "rahasia", "POST", b"<lain/>"), "auth-int covers the body");
        let sha1 = md5_hex(&format!("{ha1}:{nonce}:abcd"));
        let ha2 = md5_hex("POST:/");
        let resp = md5_hex(&format!("{sha1}:{nonce}:00000001:abcd:auth:{ha2}"));
        let h = format!(r#"Digest username="acs", realm="{REALM}", nonce="{nonce}", uri="/", algorithm=MD5-sess, qop=auth, nc=00000001, cnonce="abcd", response="{resp}""#);
        assert!(digest_auth_ok(&h, "acs", "rahasia", "POST", b""));
        // odd qop value hashed as sent (seen in the field: qop="aut")
        let resp = md5_hex(&format!("{ha1}:{nonce}:00000001:abcd:aut:{ha2}"));
        let h = format!(r#"Digest username="acs", realm="{REALM}", qop="aut", uri="/", nonce="{nonce}", nc=00000001, cnonce="abcd", response="{resp}""#);
        assert!(digest_auth_ok(&h, "acs", "rahasia", "POST", b""));
    }
}

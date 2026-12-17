//! VPN L2TP menu: MikroTik routers dial an L2TP tunnel to this server so Summon reaches
//! modems behind them. The ACS runs unprivileged, so it only edits the router list
//! (`<l2tp_dir>/routers.conf`); the root helper `billinghub-l2tp` (systemd path unit) applies
//! it to xl2tpd / chap-secrets / routes and reports back in `<l2tp_run_dir>/server` and
//! `<l2tp_run_dir>/peers/<name>`. File format is shared with deploy/setup-l2tp.sh.

use crate::app::App;
use crate::auth::UiSession;
use crate::ui::{body_json, err, guard, need};
use axum::body::Bytes;
use axum::extract::{Extension, Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use rand::Rng;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

pub const IFNAME: &str = "l2tp-acs";
pub const MARK: &str = "BillingHub ACS - Summon";
const DEFAULT_NET: &str = "10.255.255";
static LOCK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

#[derive(Debug, Clone, PartialEq)]
pub struct RouterEntry {
    pub name: String,
    pub password: String,
    pub subnets: Vec<String>,
    pub note: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct L2tpState {
    pub rev: u64,
    pub connect: String,
    pub net: String,
    pub routers: Vec<RouterEntry>,
}

impl Default for L2tpState {
    fn default() -> Self {
        Self { rev: 0, connect: String::new(), net: DEFAULT_NET.into(), routers: Vec::new() }
    }
}

// ------------------------------------------------------------------ validation

pub fn valid_name(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty() && b.len() <= 32 && b[0].is_ascii_alphanumeric() && b.iter().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b'-'))
}

fn valid_password(s: &str) -> bool {
    (8..=64).contains(&s.len()) && s.bytes().all(|c| c.is_ascii_alphanumeric())
}

fn valid_host(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= 253
        && b[0].is_ascii_alphanumeric()
        && b[b.len() - 1].is_ascii_alphanumeric()
        && b.iter().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-'))
}

fn valid_net(s: &str) -> bool {
    let p: Vec<&str> = s.split('.').collect();
    p.len() == 3 && p.iter().all(|o| !o.is_empty() && o.len() <= 3 && o.parse::<u16>().map(|n| n <= 255).unwrap_or(false))
}

fn clean_note(s: &str) -> String {
    s.chars().filter(|c| (' '..='~').contains(c)).take(80).collect::<String>().trim().to_string()
}

fn parse_ip(s: &str) -> Option<u32> {
    let p: Vec<&str> = s.split('.').collect();
    if p.len() != 4 {
        return None;
    }
    let mut v = 0u32;
    for o in p {
        if o.is_empty() || o.len() > 3 || !o.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        let n: u32 = o.parse().ok()?;
        if n > 255 {
            return None;
        }
        v = (v << 8) | n;
    }
    Some(v)
}

fn ip_str(v: u32) -> String {
    format!("{}.{}.{}.{}", v >> 24, (v >> 16) & 255, (v >> 8) & 255, v & 255)
}

/// "10.195.1.0/23" -> (first, last, "10.195.0.0/23"); a bare IP is a /32. Prefix 8..=32.
pub fn parse_cidr(s: &str) -> Option<(u32, u32, String)> {
    let (ip, prefix) = match s.split_once('/') {
        Some((ip, p)) => {
            if p.is_empty() || p.len() > 2 || !p.bytes().all(|c| c.is_ascii_digit()) {
                return None;
            }
            (ip, p.parse::<u32>().ok()?)
        }
        None => (s, 32),
    };
    if !(8..=32).contains(&prefix) {
        return None;
    }
    let v = parse_ip(ip)?;
    let mask = if prefix == 32 { u32::MAX } else { !(u32::MAX >> prefix) };
    let first = v & mask;
    Some((first, first | !mask, format!("{}/{}", ip_str(first), prefix)))
}

fn overlap(a: &str, b: &str) -> bool {
    match (parse_cidr(a), parse_cidr(b)) {
        (Some((a1, a2, _)), Some((b1, b2, _))) => a1 <= b2 && b1 <= a2,
        _ => false,
    }
}

/// Default IPv4 gateway of this server, from /proc/net/route (little-endian hex).
fn default_gateway() -> Option<String> {
    let txt = std::fs::read_to_string("/proc/net/route").ok()?;
    txt.lines().skip(1).find_map(|l| {
        let f: Vec<&str> = l.split_whitespace().collect();
        if f.len() > 2 && f[1] == "00000000" {
            let g = u32::from_str_radix(f[2], 16).ok()?;
            (g != 0).then(|| ip_str(g.swap_bytes()))
        } else {
            None
        }
    })
}

/// Parses and normalizes a subnet list ("a, b" / newline separated). Rejects subnets that cover
/// the server's internet gateway, the tunnel /24, or another router's subnets.
pub fn check_subnets(input: &str, net: &str, others: &[&RouterEntry], gateway: Option<&str>) -> Result<(Vec<String>, Vec<String>), String> {
    let mut out: Vec<String> = Vec::new();
    let mut notes = Vec::new();
    for raw in input.split(|c: char| c == ',' || c.is_whitespace()).filter(|s| !s.is_empty()) {
        let Some((_, _, n)) = parse_cidr(raw) else {
            return Err(format!("Format subnet salah: '{raw}'. Contoh benar: 10.195.0.0/23"));
        };
        if n != raw && format!("{raw}/32") != n {
            notes.push(format!("{raw} dirapikan menjadi {n}"));
        }
        if let Some(gw) = gateway {
            if overlap(&n, &format!("{gw}/32")) {
                return Err(format!("Subnet {n} mencakup gateway internet server ({gw}). Server bisa putus internet — pakai subnet yang lebih spesifik."));
            }
        }
        if overlap(&n, &format!("{net}.0/24")) {
            return Err(format!("Subnet {n} bentrok dengan jaringan tunnel {net}.0/24"));
        }
        for r in others {
            if let Some(s) = r.subnets.iter().find(|s| overlap(&n, s)) {
                return Err(format!("Subnet {n} bentrok dengan router {} ({s})", r.name));
            }
        }
        if !out.contains(&n) {
            out.push(n);
        }
    }
    if out.is_empty() {
        return Err("Isi minimal satu subnet IP modem, contoh 10.195.0.0/23".into());
    }
    if out.len() > 32 {
        return Err("Maksimal 32 subnet per router".into());
    }
    Ok((out, notes))
}

// ------------------------------------------------------------------ state file

pub fn parse_state(text: &str) -> L2tpState {
    let mut st = L2tpState::default();
    for line in text.lines().map(|l| l.trim_end_matches('\r')) {
        if let Some(v) = line.strip_prefix("rev=") {
            st.rev = v.trim().parse().unwrap_or(0);
        } else if let Some(v) = line.strip_prefix("connect=") {
            let v = v.trim();
            if v.is_empty() || valid_host(v) {
                st.connect = v.into();
            }
        } else if let Some(v) = line.strip_prefix("net=") {
            if valid_net(v.trim()) {
                st.net = v.trim().into();
            }
        } else if let Some(rest) = line.strip_prefix("router ") {
            let mut it = rest.split_whitespace();
            let (Some(name), Some(pass), Some(subs)) = (it.next(), it.next(), it.next()) else { continue };
            let note = clean_note(&it.collect::<Vec<_>>().join(" "));
            if valid_name(name) && valid_password(pass) && !st.routers.iter().any(|r| r.name == name) {
                let subnets = subs.split(',').filter_map(|s| parse_cidr(s).map(|c| c.2)).collect();
                st.routers.push(RouterEntry { name: name.into(), password: pass.into(), subnets, note });
            }
        }
    }
    st
}

pub fn render_state(st: &L2tpState) -> String {
    let mut s = String::from("# BillingHub ACS · L2TP Summon. Dikelola dari dashboard (menu VPN L2TP) atau billinghub-l2tp.\n");
    s += &format!("rev={}\nconnect={}\nnet={}\n", st.rev, st.connect, st.net);
    for r in &st.routers {
        s += &format!("router {} {} {} {}\n", r.name, r.password, r.subnets.join(","), r.note).trim_end().to_string();
        s.push('\n');
    }
    s
}

fn state_file(app: &App) -> PathBuf {
    app.cfg.l2tp_dir().join("routers.conf")
}

fn load(app: &App) -> L2tpState {
    std::fs::read_to_string(state_file(app)).map(|t| parse_state(&t)).unwrap_or_default()
}

/// Writes atomically (tmp + rename, mode 600) with rev+1; the helper's path unit picks it up.
fn save(app: &App, st: &mut L2tpState) -> Result<(), String> {
    let dir = app.cfg.l2tp_dir();
    std::fs::create_dir_all(&dir).map_err(|e| format!("Tidak bisa membuat {}: {e}", dir.display()))?;
    st.rev += 1;
    let tmp = dir.join(format!(".routers.{}", crate::util::rand_hex(4)));
    let write = || -> std::io::Result<()> {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        use std::io::Write;
        let mut f = opts.open(&tmp)?;
        f.write_all(render_state(st).as_bytes())?;
        f.sync_all()?;
        std::fs::rename(&tmp, state_file(app))
    };
    write().map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("Gagal menyimpan daftar router: {e}")
    })
}

fn random_password() -> String {
    rand::thread_rng().sample_iter(&rand::distributions::Alphanumeric).take(16).map(char::from).collect()
}

// ------------------------------------------------------------------ helper status

fn read_kv(path: &std::path::Path) -> Option<HashMap<String, String>> {
    let txt = std::fs::read_to_string(path).ok()?;
    Some(txt.lines().filter_map(|l| l.split_once('=')).map(|(k, v)| (k.trim().to_string(), v.trim().to_string())).collect())
}

struct Peer {
    iface: String,
    remote: String,
    from: String,
    since: i64,
}

fn peer(app: &App, name: &str) -> Option<Peer> {
    let txt = std::fs::read_to_string(PathBuf::from(&app.cfg.l2tp_run_dir).join("peers").join(name)).ok()?;
    let f: Vec<&str> = txt.split_whitespace().collect();
    let iface = f.first()?.to_string();
    if !iface.starts_with("ppp") || !iface[3..].bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    // the hook removes the file on disconnect; the interface check covers a crash / reboot
    if !std::path::Path::new("/sys/class/net").join(&iface).exists() {
        return None;
    }
    Some(Peer {
        remote: f.get(1).unwrap_or(&"").to_string(),
        from: f.get(2).filter(|s| **s != "-").unwrap_or(&"").to_string(),
        since: f.get(3).and_then(|s| s.parse().ok()).unwrap_or(0),
        iface,
    })
}

fn iface_bytes(iface: &str, which: &str) -> u64 {
    std::fs::read_to_string(format!("/sys/class/net/{iface}/statistics/{which}_bytes"))
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0)
}

/// RouterOS script; tested on v6.49 and v7.16 (same syntax for both). Safe to paste again:
/// the first three lines remove a previous BillingHub setup.
pub fn mikrotik_script(r: &RouterEntry, connect: &str) -> String {
    let mut s = format!(
        "/interface l2tp-client remove [find name={IFNAME}]\n\
         /ip firewall address-list remove [find list=bh-acs-modem]\n\
         /ip firewall filter remove [find comment=\"{MARK}\"]\n\
         /interface l2tp-client add name={IFNAME} connect-to={connect} user={} password={} use-ipsec=no profile=default add-default-route=no dial-on-demand=no keepalive-timeout=30 disabled=no comment=\"{MARK}\"\n",
        r.name, r.password
    );
    for n in &r.subnets {
        s += &format!("/ip firewall address-list add list=bh-acs-modem address={n} comment=\"{MARK}\"\n");
    }
    s += &format!(
        "/ip firewall filter add chain=forward in-interface={IFNAME} dst-address-list=bh-acs-modem action=accept comment=\"{MARK}\"\n\
         :do {{ /ip firewall filter move [find comment=\"{MARK}\"] destination=([find dynamic=no]->0) }} on-error={{}}\n"
    );
    s
}

const REMOVE_SCRIPT: &str = "/interface l2tp-client remove [find name=l2tp-acs]\n\
/ip firewall address-list remove [find list=bh-acs-modem]\n\
/ip firewall filter remove [find comment=\"BillingHub ACS - Summon\"]\n";

fn overview(app: &App) -> Value {
    let st = load(app);
    let run = PathBuf::from(&app.cfg.l2tp_run_dir);
    let server = read_kv(&run.join("server"));
    let s = server.clone().unwrap_or_default();
    let applied_rev: u64 = s.get("rev").and_then(|v| v.parse().ok()).unwrap_or(0);
    let public_ip = s.get("public_ip").cloned().unwrap_or_default();
    let connect = if !st.connect.is_empty() { st.connect.clone() } else { public_ip.clone() };
    let connect_or_placeholder = if connect.is_empty() { "IP-PUBLIK-SERVER".to_string() } else { connect.clone() };
    let routers: Vec<Value> = st
        .routers
        .iter()
        .map(|r| {
            let p = peer(app, &r.name);
            json!({
                "name": r.name,
                "password": r.password,
                "subnets": r.subnets,
                "note": r.note,
                "connected": p.is_some(),
                "iface": p.as_ref().map(|p| p.iface.clone()),
                "tunnelIp": p.as_ref().map(|p| p.remote.clone()),
                "from": p.as_ref().map(|p| p.from.clone()).filter(|s| !s.is_empty()),
                "since": p.as_ref().filter(|p| p.since > 0).map(|p| crate::util::iso(p.since * 1000)),
                "rx": p.as_ref().map(|p| iface_bytes(&p.iface, "rx")),
                "tx": p.as_ref().map(|p| iface_bytes(&p.iface, "tx")),
                "script": mikrotik_script(r, &connect_or_placeholder),
            })
        })
        .collect();
    json!({
        "helper": server.is_some(),
        "stateDir": app.cfg.l2tp_dir().display().to_string(),
        "rev": st.rev,
        "appliedRev": applied_rev,
        "applied": server.is_some() && applied_rev >= st.rev,
        "status": s.get("state").cloned().unwrap_or_default(),
        "message": s.get("message").cloned().unwrap_or_default(),
        "statusAt": s.get("ts").and_then(|v| v.parse::<i64>().ok()).map(|t| crate::util::iso(t * 1000)),
        "xl2tpd": s.get("xl2tpd").cloned().unwrap_or_default(),
        "installed": s.get("installed").map(|v| v == "yes").unwrap_or(false),
        "publicIp": public_ip,
        "connect": st.connect,
        "connectUsed": connect,
        "net": st.net,
        "serverIp": format!("{}.1", st.net),
        "routers": routers,
        "removeScript": REMOVE_SCRIPT,
    })
}

// ------------------------------------------------------------------ UI API (admin)

pub async fn ui_get(State(app): State<Arc<App>>, Extension(me): Extension<UiSession>) -> Response {
    guard!(need(&me, "admin"));
    Json(overview(&app)).into_response()
}

pub async fn ui_settings(State(app): State<Arc<App>>, Extension(me): Extension<UiSession>, body: Bytes) -> Response {
    guard!(need(&me, "admin"));
    let v = guard!(body_json(&body));
    let connect = v.get("connect").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
    if !connect.is_empty() && !valid_host(&connect) {
        return err(StatusCode::BAD_REQUEST, "Alamat server tidak valid (isi IP publik atau domain)");
    }
    {
        let _g = LOCK.lock();
        let mut st = load(&app);
        if st.connect != connect {
            st.connect = connect.clone();
            if let Err(e) = save(&app, &mut st) {
                return err(StatusCode::INTERNAL_SERVER_ERROR, e);
            }
            app.db.audit(&me.username, "l2tp.pengaturan", "", &format!("connect-to={}", if connect.is_empty() { "otomatis" } else { &connect }));
        }
    }
    Json(overview(&app)).into_response()
}

pub async fn ui_create(State(app): State<Arc<App>>, Extension(me): Extension<UiSession>, body: Bytes) -> Response {
    guard!(need(&me, "admin"));
    let v = guard!(body_json(&body));
    let name = v.get("name").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
    let subnets = v.get("subnets").and_then(|x| x.as_str()).unwrap_or("");
    let note = clean_note(v.get("note").and_then(|x| x.as_str()).unwrap_or(""));
    if !valid_name(&name) {
        return err(StatusCode::BAD_REQUEST, "Nama router 1–32 karakter: huruf, angka, titik, _ atau - (tanpa spasi)");
    }
    let gw = default_gateway();
    let _g = LOCK.lock();
    let mut st = load(&app);
    if st.routers.iter().any(|r| r.name.eq_ignore_ascii_case(&name)) {
        return err(StatusCode::CONFLICT, format!("Router '{name}' sudah ada"));
    }
    if st.routers.len() >= 200 {
        return err(StatusCode::BAD_REQUEST, "Maksimal 200 router");
    }
    let others: Vec<&RouterEntry> = st.routers.iter().collect();
    let (subs, notes) = match check_subnets(subnets, &st.net, &others, gw.as_deref()) {
        Ok(x) => x,
        Err(e) => return err(StatusCode::BAD_REQUEST, e),
    };
    st.routers.push(RouterEntry { name: name.clone(), password: random_password(), subnets: subs.clone(), note });
    if let Err(e) = save(&app, &mut st) {
        return err(StatusCode::INTERNAL_SERVER_ERROR, e);
    }
    app.db.audit(&me.username, "l2tp.tambah", &name, &subs.join(","));
    let mut out = overview(&app);
    out["notes"] = json!(notes);
    (StatusCode::CREATED, Json(out)).into_response()
}

pub async fn ui_update(State(app): State<Arc<App>>, Extension(me): Extension<UiSession>, Path(name): Path<String>, body: Bytes) -> Response {
    guard!(need(&me, "admin"));
    let v = guard!(body_json(&body));
    let gw = default_gateway();
    let _g = LOCK.lock();
    let mut st = load(&app);
    let Some(idx) = st.routers.iter().position(|r| r.name == name) else { return err(StatusCode::NOT_FOUND, "Router tidak ada") };
    let mut what = Vec::new();
    let mut notes: Vec<String> = Vec::new();
    if let Some(s) = v.get("subnets").and_then(|x| x.as_str()) {
        let others: Vec<&RouterEntry> = st.routers.iter().filter(|r| r.name != name).collect();
        match check_subnets(s, &st.net, &others, gw.as_deref()) {
            Ok((subs, n)) => {
                if subs != st.routers[idx].subnets {
                    what.push(format!("subnet={}", subs.join(",")));
                    st.routers[idx].subnets = subs;
                }
                notes = n;
            }
            Err(e) => return err(StatusCode::BAD_REQUEST, e),
        }
    }
    if let Some(n) = v.get("note").and_then(|x| x.as_str()) {
        let n = clean_note(n);
        if n != st.routers[idx].note {
            st.routers[idx].note = n;
            what.push("catatan".into());
        }
    }
    if v.get("newPassword").and_then(|x| x.as_bool()) == Some(true) {
        st.routers[idx].password = random_password();
        what.push("password baru".into());
    }
    if !what.is_empty() {
        if let Err(e) = save(&app, &mut st) {
            return err(StatusCode::INTERNAL_SERVER_ERROR, e);
        }
        app.db.audit(&me.username, "l2tp.ubah", &name, &what.join(", "));
    }
    let mut out = overview(&app);
    out["notes"] = json!(notes);
    Json(out).into_response()
}

pub async fn ui_delete(State(app): State<Arc<App>>, Extension(me): Extension<UiSession>, Path(name): Path<String>) -> Response {
    guard!(need(&me, "admin"));
    let _g = LOCK.lock();
    let mut st = load(&app);
    let before = st.routers.len();
    st.routers.retain(|r| r.name != name);
    if st.routers.len() == before {
        return err(StatusCode::NOT_FOUND, "Router tidak ada");
    }
    if let Err(e) = save(&app, &mut st) {
        return err(StatusCode::INTERNAL_SERVER_ERROR, e);
    }
    app.db.audit(&me.username, "l2tp.hapus", &name, "");
    Json(overview(&app)).into_response()
}

/// Ping a modem IP from the ACS server (checks the tunnel route).
pub async fn ui_ping(Extension(me): Extension<UiSession>, body: Bytes) -> Response {
    guard!(need(&me, "admin"));
    let v = guard!(body_json(&body));
    let host = v.get("host").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
    if parse_ip(&host).is_none() {
        return err(StatusCode::BAD_REQUEST, "Isi IP modem, contoh 10.195.0.25");
    }
    let r = crate::nbi::ping(Path(host)).await;
    let ok = r.status() == StatusCode::OK;
    let bytes = axum::body::to_bytes(r.into_body(), 64 * 1024).await.unwrap_or_default();
    let text = String::from_utf8_lossy(&bytes).to_string();
    Json(json!({"ok": ok, "output": text})).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cidr_normalize_and_overlap() {
        assert_eq!(parse_cidr("10.195.1.0/23").unwrap().2, "10.195.0.0/23");
        assert_eq!(parse_cidr("10.1.1.1").unwrap().2, "10.1.1.1/32");
        assert!(parse_cidr("10.1.1.256/24").is_none());
        assert!(parse_cidr("10.0.0.0/7").is_none());
        assert!(parse_cidr("10.0.0.0/").is_none());
        assert!(overlap("10.0.0.0/8", "10.195.0.0/23"));
        assert!(!overlap("10.195.0.0/23", "10.195.2.0/24"));
    }

    #[test]
    fn subnet_rules() {
        let r = RouterEntry { name: "a".into(), password: "x".repeat(16), subnets: vec!["10.195.0.0/23".into()], note: String::new() };
        assert!(check_subnets("10.0.0.0/8", DEFAULT_NET, &[], Some("10.0.0.1")).unwrap_err().contains("gateway"));
        assert!(check_subnets("10.255.255.0/25", DEFAULT_NET, &[], None).unwrap_err().contains("tunnel"));
        assert!(check_subnets("10.195.1.0/24", DEFAULT_NET, &[&r], None).unwrap_err().contains("router a"));
        let (s, notes) = check_subnets("10.200.1.0/22, 10.201.0.0/24\n10.200.0.0/22", DEFAULT_NET, &[&r], None).unwrap();
        assert_eq!(s, vec!["10.200.0.0/22", "10.201.0.0/24"]);
        assert_eq!(notes.len(), 1);
        assert!(check_subnets(" , ", DEFAULT_NET, &[], None).is_err());
    }

    #[test]
    fn state_roundtrip_and_hostile_lines() {
        let st = L2tpState {
            rev: 4,
            connect: "203.0.113.5".into(),
            net: "10.255.255".into(),
            routers: vec![RouterEntry { name: "mt-pusat".into(), password: "Abcdefgh12345678".into(), subnets: vec!["10.195.0.0/23".into(), "10.200.0.0/22".into()], note: "Kantor pusat".into() }],
        };
        assert_eq!(parse_state(&render_state(&st)), st);
        let bad = "rev=2\nconnect=1.2.3.4;reboot\nnet=10.300.1\nrouter \"x\" Abcdefgh12345678 10.1.0.0/24\nrouter ok short 10.1.0.0/24\nrouter ok2 Abcdefgh12345678 10.2.0.0/24 note\n";
        let p = parse_state(bad);
        assert_eq!(p.connect, "");
        assert_eq!(p.net, DEFAULT_NET);
        assert_eq!(p.routers.len(), 1);
        assert_eq!(p.routers[0].name, "ok2");
    }

    #[test]
    fn script_contains_everything() {
        let r = RouterEntry { name: "mt1".into(), password: "Abcdefgh12345678".into(), subnets: vec!["10.195.0.0/23".into()], note: String::new() };
        let s = mikrotik_script(&r, "203.0.113.5");
        assert!(s.contains("connect-to=203.0.113.5 user=mt1 password=Abcdefgh12345678"));
        assert!(s.contains("address=10.195.0.0/23"));
        assert!(s.contains("destination=([find dynamic=no]->0) } on-error={}"));
        assert_eq!(s.lines().count(), 7);
    }
}

//! Declarative virtual parameters and presets.
//!
//! GenieACS implements both as JavaScript. Here they are data:
//! * a virtual parameter is an ordered list of candidate paths to read (first non-empty wins)
//!   and a list of paths to write (every existing match is set). `*` matches one path segment.
//! * a preset is a precondition (Mongo-style filter), a list of inform events and actions
//!   (set value, refresh, tag/untag) applied during the device session.
//! Both are exposed to the NBI as `VirtualParameters.<name>` and `/presets`, so billing systems
//! written for GenieACS keep working.

use crate::app::App;
use crate::auth::UiSession;
use crate::cwmp::{Purpose, Rpc, Step};
use crate::db::{DeviceRow, ParamRow};
use crate::ui::{err, guard, need};
use axum::body::Bytes;
use axum::extract::{Extension, Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;

pub const VP_ROOT: &str = "VirtualParameters.";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct VDef {
    pub description: String,
    /// Candidate paths in priority order; the first non-empty value is returned.
    pub read: Vec<String>,
    /// Paths written on set. Every existing matching parameter is set.
    pub write: Vec<String>,
    /// Values treated as empty (e.g. "0.0.0.0").
    pub ignore: Vec<String>,
    /// Value conversion, like the GenieACS scripts of the same name did: "" (as read), "dbm" (raw optical
    /// power in 0.1 uW -> dBm), "temp" (raw transceiver reading -> deg C), "duration" (seconds -> "1d 02:03:04"),
    /// "ponmode" (WANAccessType -> GPON/EPON/Ethernet), "serial" (hex vendor id -> text), "sum" (total of
    /// every value matched by the first read path that matches anything).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub format: String,
}

pub const FORMATS: &[&str] = &["", "dbm", "temp", "duration", "ponmode", "serial", "sum"];

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum Action {
    /// Ensure a parameter (or VirtualParameters.x) has this value.
    Value {
        name: String,
        value: String,
        #[serde(default, rename = "valueType")]
        value_type: String,
    },
    /// Re-read a parameter or subtree (path ending with ".").
    Refresh { name: String },
    Tag { name: String },
    Untag { name: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct PDef {
    pub description: String,
    pub enabled: bool,
    pub weight: i64,
    /// Mongo-style filter on the device document; empty = all devices.
    pub precondition: Value,
    /// Inform event codes ("0 BOOTSTRAP", "1 BOOT", "2 PERIODIC", "6 CONNECTION REQUEST", ...).
    /// Empty = every inform.
    pub events: Vec<String>,
    pub actions: Vec<Action>,
}

impl Default for PDef {
    fn default() -> Self {
        Self { description: String::new(), enabled: true, weight: 0, precondition: json!({}), events: vec![], actions: vec![] }
    }
}

// ------------------------------------------------------------------ path matching

/// `*` matches exactly one segment.
pub fn pat_match(pat: &str, path: &str) -> bool {
    let (mut a, mut b) = (pat.split('.'), path.split('.'));
    loop {
        match (a.next(), b.next()) {
            (None, None) => return true,
            (Some(x), Some(y)) if x == "*" || x == y => {}
            _ => return false,
        }
    }
}

fn sort_key(path: &str) -> Vec<(u64, String)> {
    path.split('.').map(|s| (s.parse::<u64>().unwrap_or(u64::MAX), s.to_string())).collect()
}

/// (value, type) for a definition given a device's parameter rows.
pub fn vp_value<'a, I>(def: &VDef, rows: I) -> Option<(String, String, i64)>
where
    I: Iterator<Item = (&'a str, Option<&'a str>, &'a str, i64)> + Clone,
{
    if def.format == "sum" {
        let mut seen = std::collections::HashSet::new();
        for pat in &def.read {
            let (mut total, mut any, mut ts) = (0f64, false, 0i64);
            for (p, v, _, t) in rows.clone().filter(|(p, _, _, _)| pat_match(pat, p)) {
                if let Some(n) = v.and_then(|v| v.trim().parse::<f64>().ok()) {
                    if seen.insert(p) {
                        total += n;
                        any = true;
                        ts = ts.max(t);
                    }
                }
            }
            if any {
                return Some((fmt_num(total), "xsd:int".into(), ts));
            }
        }
        return None;
    }
    for pat in &def.read {
        let mut hits: Vec<_> = rows.clone().filter(|(p, _, _, _)| pat_match(pat, p)).collect();
        hits.sort_by_key(|(p, ..)| sort_key(p));
        for (_, v, t, ts) in hits {
            if let Some(v) = v {
                if !v.is_empty() && !def.ignore.iter().any(|i| i == v) {
                    if def.format.is_empty() {
                        return Some((v.to_string(), t.to_string(), ts));
                    }
                    if let Some(c) = convert(&def.format, v) {
                        return Some((c, "xsd:string".into(), ts));
                    }
                }
            }
        }
    }
    None
}

fn fmt_num(n: f64) -> String {
    if n.fract() == 0.0 && n.abs() < 1e15 {
        format!("{}", n as i64)
    } else {
        format!("{n}")
    }
}

/// Leading number of a value such as "-14.012095 dBm" or "40".
fn lead_num(v: &str) -> Option<f64> {
    let s = v.trim();
    let end = s.find(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-' || c == '+')).unwrap_or(s.len());
    s[..end].parse().ok()
}

/// Same conversions as the BillingHub GenieACS virtual parameter scripts. None = not a usable value
/// (the next candidate path is tried).
pub fn convert(format: &str, v: &str) -> Option<String> {
    match format {
        "dbm" => {
            let mut n = lead_num(v)?;
            if n == 0.0 {
                return None;
            }
            if n > 0.0 {
                // EPON/CMCC/CT-COM/ZTE report 0.1 uW: dBm = 30 + 10*log10(n * 1e-7)
                n = ((30.0 + 10.0 * (n * 1e-7).log10()) * 100.0).ceil() / 100.0;
            }
            (-50.0..=10.0).contains(&n).then(|| format!("{:.2}", n))
        }
        "temp" => {
            let n = lead_num(v)?;
            if n < 150.0 {
                return Some(fmt_num(n));
            }
            // linear fit of raw transceiver readings to deg C used by the GenieACS `gettemp` script
            const X: [f64; 6] = [11509.0, 11876.0, 10866.0, 10592.0, 11142.0, 11968.0];
            const Y: [f64; 6] = [45.0, 46.0, 42.0, 41.0, 43.0, 46.0];
            let k = X.len() as f64;
            let (sx, sy) = (X.iter().sum::<f64>(), Y.iter().sum::<f64>());
            let sxy: f64 = X.iter().zip(Y.iter()).map(|(a, b)| a * b).sum();
            let sx2: f64 = X.iter().map(|a| a * a).sum();
            let slope = (k * sxy - sx * sy) / (k * sx2 - sx * sx);
            let icpt = (sy - slope * sx) / k;
            Some(format!("{:.0}", slope * n + icpt))
        }
        "duration" => {
            let s = lead_num(v)?;
            if s < 0.0 {
                return None;
            }
            let s = s as u64;
            Some(format!("{}d {:02}:{:02}:{:02}", s / 86400, s % 86400 / 3600, s % 3600 / 60, s % 60))
        }
        "ponmode" => {
            let u = v.to_uppercase();
            Some(if u.contains("EPON") { "EPON" } else if u.contains("PON") { "GPON" } else { "Ethernet" }.to_string())
        }
        "serial" => {
            let s = v.trim();
            let hex = s.len() >= 16 && s.chars().all(|c| c.is_ascii_hexdigit());
            if hex && !s.to_ascii_lowercase().contains("40ee15") {
                let vendor: Option<String> = (0..4).map(|i| u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok().map(char::from)).collect();
                if let Some(vendor) = vendor.filter(|x| x.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())) {
                    return Some(format!("{vendor}{}", &s[8..]));
                }
            }
            Some(s.to_string())
        }
        _ => Some(v.to_string()),
    }
}

pub fn vparams(app: &App) -> Vec<(String, VDef)> {
    app.db
        .list_rules("vparam")
        .into_iter()
        .filter_map(|(n, v)| serde_json::from_value(v).ok().map(|d| (n, d)))
        .collect()
}

pub fn presets(app: &App) -> Vec<(String, PDef)> {
    let mut v: Vec<(String, PDef)> = app
        .db
        .list_rules("preset")
        .into_iter()
        .filter_map(|(n, v)| serde_json::from_value(v).ok().map(|d| (n, d)))
        .collect();
    v.sort_by_key(|(n, d)| (d.weight, n.clone()));
    v
}

/// Virtual parameter rows ("VirtualParameters.<name>") for many devices, for NBI queries/projections.
pub fn vp_rows(app: &App, names: &[String], device: Option<&str>) -> HashMap<(String, String), ParamRow> {
    let defs: Vec<(String, VDef)> = vparams(app).into_iter().filter(|(n, _)| names.is_empty() || names.contains(n)).collect();
    if defs.is_empty() {
        return HashMap::new();
    }
    let ids: Vec<String> = match device {
        Some(d) => vec![d.to_string()],
        None => app.db.list_devices().into_iter().map(|d| d.id).collect(),
    };
    let mut out = HashMap::new();
    for id in ids {
        for row in vp_rows_for(app, &defs, &id) {
            out.insert((id.clone(), row.path.clone()), row);
        }
    }
    out
}

/// Names of the virtual parameters a NBI projection asks for: `None` = all of them
/// (no projection, or `VirtualParameters` itself), empty = none.
pub fn projected_vparams(projection: Option<&[String]>) -> Option<Vec<String>> {
    let p = projection?;
    let mut names = Vec::new();
    for x in p {
        let x = x.strip_suffix("._value").unwrap_or(x).trim_end_matches('.');
        if x == "VirtualParameters" {
            return None;
        }
        if let Some(n) = x.strip_prefix(VP_ROOT) {
            let n = n.split('.').next().unwrap_or(n).to_string();
            if !n.is_empty() && !names.contains(&n) {
                names.push(n);
            }
        }
    }
    Some(names)
}

/// Literal subtrees that hold every path the definitions read (the part of each pattern before its first `*`).
/// `None` when a pattern starts with `*` and the whole device has to be read.
fn read_prefixes(defs: &[(String, VDef)]) -> Option<Vec<String>> {
    let mut pre: Vec<String> = Vec::new();
    for (_, d) in defs {
        for pat in &d.read {
            let lit: Vec<&str> = pat.split('.').take_while(|s| *s != "*").collect();
            if lit.is_empty() || lit[0].is_empty() {
                return None;
            }
            pre.push(lit.join("."));
        }
    }
    pre.sort();
    pre.dedup();
    // drop subtrees already covered by a shorter one
    let mut out: Vec<String> = Vec::new();
    for p in pre {
        if !out.iter().any(|q| p == *q || p.starts_with(&format!("{q}."))) {
            out.push(p);
        }
    }
    Some(out)
}

/// Virtual parameter rows of one device. Reads only the subtrees the definitions point at, through the
/// (device_id, path) primary key, and matches the patterns here instead of with SQL LIKE over every row.
pub fn vp_rows_for(app: &App, defs: &[(String, VDef)], device: &str) -> Vec<ParamRow> {
    if defs.is_empty() {
        return vec![];
    }
    let rows = match read_prefixes(defs) {
        Some(p) => app.db.get_params_under(device, &p),
        None => app.db.get_params(device),
    };
    let mut out = Vec::new();
    for (name, def) in defs {
        let it = rows.iter().filter(|r| !r.object).map(|r| (r.path.as_str(), r.value.as_deref(), r.typ.as_str(), 0i64));
        if let Some((v, t, _)) = vp_value(def, it) {
            out.push(ParamRow {
                path: format!("{VP_ROOT}{name}"),
                value: Some(v),
                typ: t,
                writable: Some(!def.write.is_empty()),
                object: false,
                ts: 0,
            });
        }
    }
    out
}

/// Virtual parameter values of one device for the UI.
pub fn device_vparams(app: &App, _dev: &DeviceRow, params: &[ParamRow]) -> Vec<Value> {
    vparams(app)
        .into_iter()
        .map(|(name, def)| {
            let it = params.iter().filter(|p| !p.object).map(|p| (p.path.as_str(), p.value.as_deref(), p.typ.as_str(), p.ts));
            let v = vp_value(&def, it);
            json!({"name": name, "description": def.description, "value": v.as_ref().map(|x| &x.0), "writable": !def.write.is_empty()})
        })
        .collect()
}

fn vdef(app: &App, name: &str) -> Option<VDef> {
    vparams(app).into_iter().find(|(n, _)| n == name).map(|(_, d)| d)
}

/// setParameterValues on a virtual parameter -> concrete (path, value, type) writes.
pub fn expand_set(app: &App, device_id: &str, name: &str, value: &str, typ: &str) -> anyhow::Result<Vec<(String, String, String)>> {
    let def = vdef(app, name).ok_or_else(|| anyhow::anyhow!("virtual parameter `{name}` tidak ada"))?;
    if def.write.is_empty() {
        anyhow::bail!("virtual parameter `{name}` hanya-baca");
    }
    let params = app.db.get_params(device_id);
    let mut out: Vec<(String, String, String)> = params
        .iter()
        .filter(|p| !p.object && p.writable != Some(false) && def.write.iter().any(|w| pat_match(w, &p.path)))
        .map(|p| (p.path.clone(), value.to_string(), if p.typ.starts_with("xsd:") { p.typ.clone() } else { typ.to_string() }))
        .collect();
    if out.is_empty() {
        out = def.write.iter().filter(|w| !w.contains('*')).map(|w| (w.clone(), value.to_string(), typ.to_string())).collect();
    }
    if out.is_empty() {
        anyhow::bail!("tidak ada parameter tujuan untuk `{name}` di perangkat ini (sinkronkan dulu)");
    }
    out.sort();
    out.dedup_by(|a, b| a.0 == b.0);
    Ok(out)
}

/// getParameterValues / refresh on virtual parameters -> concrete parameter names.
pub fn expand_get(app: &App, device_id: &str, names: &[String]) -> Vec<String> {
    let params = app.db.get_params(device_id);
    let mut out = Vec::new();
    for (name, def) in vparams(app) {
        if !names.is_empty() && !names.contains(&name) {
            continue;
        }
        let mut hit: Vec<String> = params
            .iter()
            .filter(|p| !p.object && def.read.iter().any(|r| pat_match(r, &p.path)))
            .map(|p| p.path.clone())
            .collect();
        if hit.is_empty() {
            hit = def.read.iter().filter(|r| !r.contains('*')).cloned().collect();
        }
        out.extend(hit);
    }
    out.sort();
    out.dedup();
    out
}

// ------------------------------------------------------------------ presets at inform

fn event_matches(want: &[String], got: &[String]) -> bool {
    want.is_empty()
        || want.iter().any(|w| {
            let code = w.split_whitespace().next().unwrap_or(w);
            got.iter().any(|g| g == w || g.split_whitespace().next() == Some(code))
        })
}

/// Steps contributed by matching presets for this inform.
pub fn preset_steps(app: &App, device_id: &str, events: &[String]) -> Vec<Step> {
    let list = presets(app);
    if list.is_empty() {
        return vec![];
    }
    let Some(dev) = app.db.get_device(device_id) else { return vec![] };
    let params = app.db.get_params(device_id);
    let mut pmap: crate::query::ParamMap = params.iter().map(|p| ((device_id.to_string(), p.path.clone()), p.clone())).collect();
    pmap.extend(vp_rows(app, &[], Some(device_id)));
    let mut spv: Vec<(String, String, String)> = Vec::new();
    let mut steps = Vec::new();
    let mut tags = dev.tags.clone();
    for (name, p) in list {
        if !p.enabled || !event_matches(&p.events, events) {
            continue;
        }
        let pre = match &p.precondition {
            Value::String(s) if s.trim().is_empty() => json!({}),
            Value::String(s) => serde_json::from_str(s).unwrap_or(json!({"_never": true})),
            v => v.clone(),
        };
        let cur = DeviceRow { tags: tags.clone(), ..dev.clone() };
        if !crate::query::eval(&pre, &cur, &pmap) {
            continue;
        }
        tracing::debug!(device = device_id, preset = %name, "preset applies");
        for a in &p.actions {
            match a {
                Action::Value { name, value, value_type } => {
                    let typ = if value_type.is_empty() { "xsd:string".to_string() } else { value_type.clone() };
                    let targets = if let Some(vp) = name.strip_prefix(VP_ROOT) {
                        expand_set(app, device_id, vp, value, &typ).unwrap_or_default()
                    } else {
                        let t = params.iter().find(|x| &x.path == name).map(|x| x.typ.clone()).filter(|t| t.starts_with("xsd:")).unwrap_or(typ);
                        vec![(name.clone(), value.clone(), t)]
                    };
                    for (path, v, t) in targets {
                        let current = params.iter().find(|x| x.path == path).and_then(|x| x.value.clone());
                        if current.as_deref() != Some(v.as_str()) && !spv.iter().any(|x| x.0 == path) {
                            spv.push((path, v, t));
                        }
                    }
                }
                Action::Refresh { name } => {
                    let rpc = if let Some(vp) = name.strip_prefix(VP_ROOT) {
                        Rpc::Gpv(expand_get(app, device_id, &[vp.to_string()]))
                    } else if name.ends_with('.') {
                        Rpc::Gpn { path: name.clone(), next_level: false }
                    } else {
                        Rpc::Gpv(vec![name.clone()])
                    };
                    if !matches!(&rpc, Rpc::Gpv(v) if v.is_empty()) {
                        steps.push(Step::new(rpc, Purpose::Preset));
                    }
                }
                Action::Tag { name } => {
                    if !tags.contains(name) {
                        tags.push(name.clone());
                    }
                }
                Action::Untag { name } => tags.retain(|t| t != name),
            }
        }
    }
    if tags != dev.tags {
        app.db.set_tags(device_id, &tags);
    }
    if !spv.is_empty() {
        steps.insert(0, Step::new(Rpc::Spv(spv), Purpose::Preset));
    }
    steps
}

// ------------------------------------------------------------------ defaults + import

fn vp(desc: &str, read: &[&str], write: &[&str], ignore: &[&str]) -> Value {
    json!({"description": desc, "read": read, "write": write, "ignore": ignore})
}

fn vpf(desc: &str, read: &[&str], ignore: &[&str], format: &str) -> Value {
    json!({"description": desc, "read": read, "write": [], "ignore": ignore, "format": format})
}

/// Bump when `default_vparams` changes; existing installs pick the change up once (see `upgrade_defaults`).
const VP_DEFAULTS_REV: u32 = 2;

/// Virtual parameters compatible with the BillingHub GenieACS setup (same names, same output).
pub fn default_vparams() -> Vec<(&'static str, Value)> {
    const W: &str = "InternetGatewayDevice.WANDevice.*.WANConnectionDevice.*.";
    const L: &str = "InternetGatewayDevice.LANDevice.1.WLANConfiguration.";
    const IGD: &str = "InternetGatewayDevice.";
    let ppp_user = format!("{W}WANPPPConnection.*.Username");
    let ppp_ip = format!("{W}WANPPPConnection.*.ExternalIPAddress");
    let ppp_mac = format!("{W}WANPPPConnection.*.MACAddress");
    let lan_mac = format!("{IGD}LANDevice.1.LANHostConfigManagement.MACAddress");
    let cu_sn = format!("{IGD}DeviceInfo.X_CU_SerialNumber");
    let rx: Vec<String> = [
        "WANDevice.*.X_ZTE-COM_WANPONInterfaceConfig.RXPower",
        "WANDevice.*.X_CMCC_EponInterfaceConfig.RXPower",
        "WANDevice.*.X_CMCC_GponInterfaceConfig.RXPower",
        "WANDevice.*.X_CT-COM_EponInterfaceConfig.RXPower",
        "WANDevice.*.X_CT-COM_GponInterfaceConfig.RXPower",
        "WANDevice.*.X_CU_WANEPONInterfaceConfig.OpticalTransceiver.RXPower",
        "WANDevice.*.X_CU_WANGPONInterfaceConfig.OpticalTransceiver.RXPower",
        "WANDevice.*.X_GponInterafceConfig.RXPower",
        "WANDevice.*.X_FH_GponInterfaceConfig.RXPower",
        "X_ALU_OntOpticalParam.RXPower",
        "DeviceInfo.XponInterface.RXPower",
    ]
    .iter()
    .map(|p| format!("{IGD}{p}"))
    .chain(["Device.Optical.Interface.*.Stats.SignalRxPower".to_string()])
    .collect();
    let temp: Vec<String> = [
        "WANDevice.*.X_CU_WANEPONInterfaceConfig.OpticalTransceiver.Temperature",
        "WANDevice.*.X_CU_WANGPONInterfaceConfig.OpticalTransceiver.Temperature",
        "WANDevice.*.X_ZTE-COM_WANPONInterfaceConfig.TransceiverTemperature",
        "WANDevice.*.X_CMCC_EponInterfaceConfig.TransceiverTemperature",
        "WANDevice.*.X_CMCC_GponInterfaceConfig.TransceiverTemperature",
        "WANDevice.*.X_GponInterafceConfig.TransceiverTemperature",
        "WANDevice.*.X_CT-COM_EponInterfaceConfig.TransceiverTemperature",
        "WANDevice.*.X_CT-COM_GponInterfaceConfig.TransceiverTemperature",
        "WANDevice.*.X_FH_GponInterfaceConfig.TransceiverTemperature",
    ]
    .iter()
    .map(|p| format!("{IGD}{p}"))
    .collect();
    fn r(v: &[String]) -> Vec<&str> {
        v.iter().map(|s| s.as_str()).collect()
    }
    vec![
        ("pppoeUsername", vp("Username PPPoE (semua slot WAN)", &[&ppp_user, "Device.PPP.Interface.*.Username"], &[&ppp_user, "Device.PPP.Interface.*.Username"], &[])),
        ("pppoePassword", vp("Password PPPoE", &[&format!("{W}WANPPPConnection.*.Password"), "Device.PPP.Interface.*.Password"], &[&format!("{W}WANPPPConnection.*.Password"), "Device.PPP.Interface.*.Password"], &[])),
        (
            "pppoeUsername2",
            vpf(
                "Username PPPoE, cadangan dari info layanan / serial",
                &[&ppp_user, "Device.PPP.Interface.*.Username", "InternetGatewayDevice.X_CT-COM_UserInfo.UserName", "InternetGatewayDevice.X_CU_UserInfo.UserName", "InternetGatewayDevice.X_CMCC_UserInfo.ServiceName", "InternetGatewayDevice.X_CMCC_UserInfo.UserName", "InternetGatewayDevice.DeviceInfo.X_HW_ServiceInfo.UserName", "InternetGatewayDevice.DeviceInfo.SerialNumber", "Device.DeviceInfo.SerialNumber"],
                &["admin", "default", "root", "user"],
                "",
            ),
        ),
        ("getSSID", vp("SSID utama", &[&format!("{L}1.SSID"), &format!("{L}*.SSID"), "Device.WiFi.SSID.1.SSID"], &[&format!("{L}1.SSID"), "Device.WiFi.SSID.1.SSID"], &[])),
        ("WlanPassword", vp("Password WiFi (semua SSID)", &[&format!("{L}*.KeyPassphrase"), &format!("{L}*.PreSharedKey.1.KeyPassphrase"), &format!("{L}*.PreSharedKey.1.PreSharedKey"), "Device.WiFi.AccessPoint.*.Security.KeyPassphrase"], &[&format!("{L}*.KeyPassphrase"), &format!("{L}*.PreSharedKey.1.KeyPassphrase"), "Device.WiFi.AccessPoint.*.Security.KeyPassphrase"], &["(write-only)", "(hidden)", "blank"])),
        (
            "activedevices",
            vpf(
                "Jumlah klien WiFi (semua SSID)",
                &[&format!("{L}*.TotalAssociations"), &format!("{L}*.WLAN_AssociatedDeviceNumberOfEntries"), "Device.WiFi.AccessPoint.*.AssociatedDeviceNumberOfEntries", &format!("{L}1.TotalAssociations"), "Device.WiFi.AccessPoint.1.AssociatedDeviceNumberOfEntries"],
                &[],
                "sum",
            ),
        ),
        ("IPTR069", vp("IP WAN / TR-069", &[&ppp_ip, &format!("{W}WANIPConnection.*.ExternalIPAddress"), "Device.IP.Interface.*.IPv4Address.*.IPAddress"], &[], &["0.0.0.0"])),
        ("pppoeIP", vp("IP WAN PPPoE", &[&ppp_ip, "Device.IP.Interface.*.IPv4Address.*.IPAddress"], &[], &["0.0.0.0"])),
        ("pppoeMac", vp("MAC WAN PPPoE", &[&ppp_mac], &[], &[])),
        ("MacAddress", vp("MAC perangkat", &[&ppp_mac, &format!("{W}WANIPConnection.*.MACAddress"), "InternetGatewayDevice.LANDevice.1.LANEthernetInterfaceConfig.1.MACAddress", "Device.Ethernet.Interface.1.MACAddress"], &[], &[])),
        ("PonMac", vp("MAC PON", &[&cu_sn, &lan_mac, &ppp_mac], &[], &["00:00:00:00:00:00"])),
        ("displayMac", vp("MAC untuk ditampilkan", &[&ppp_mac, &lan_mac, &cu_sn, "Device.Ethernet.Interface.1.MACAddress"], &[], &["00:00:00:00:00:00", "0:0:0:0:0:0"])),
        ("RXPower", vpf("Redaman optik (dBm)", &r(&rx), &[], "dbm")),
        ("gettemp", vpf("Suhu modul optik (°C)", &r(&temp), &[], "temp")),
        ("getponmode", vpf("Mode PON (GPON / EPON)", &["InternetGatewayDevice.WANDevice.*.WANCommonInterfaceConfig.WANAccessType", "InternetGatewayDevice.DeviceInfo.X_HW_UpPortMode"], &[], "ponmode")),
        ("getdeviceuptime", vpf("Uptime perangkat", &["InternetGatewayDevice.DeviceInfo.UpTime", "Device.DeviceInfo.UpTime"], &[], "duration")),
        ("getpppuptime", vpf("Uptime PPPoE", &[&format!("{W}WANPPPConnection.*.Uptime"), "Device.PPP.Interface.*.X_MIKROTIK_Uptime"], &[], "duration")),
        ("getSerialNumber", vpf("Serial number (teks)", &["InternetGatewayDevice.DeviceInfo.SerialNumber", "Device.DeviceInfo.SerialNumber"], &[], "serial")),
        ("superAdmin", vp("Username admin web ONT", &["InternetGatewayDevice.UserInterface.X_HW_WebUserInfo.2.UserName", "InternetGatewayDevice.X_ZTE-COM_UserInterface.X_ZTE-COM_WebUserInfo.AdminName", "InternetGatewayDevice.UserInterface.X_ZTE-COM_WebUserInfo.AdminName", "InternetGatewayDevice.X_CU_Function.Web.AdminName", "InternetGatewayDevice.User.1.Username"], &["InternetGatewayDevice.UserInterface.X_HW_WebUserInfo.2.UserName", "InternetGatewayDevice.X_ZTE-COM_UserInterface.X_ZTE-COM_WebUserInfo.AdminName", "InternetGatewayDevice.UserInterface.X_ZTE-COM_WebUserInfo.AdminName", "InternetGatewayDevice.X_CU_Function.Web.AdminName", "InternetGatewayDevice.User.1.Username"], &[])),
    ]
}

pub fn seed_defaults(app: &App) {
    if app.db.count_rules("vparam") == 0 {
        for (n, d) in default_vparams() {
            app.db.put_rule("vparam", n, &d);
        }
        app.db.set_setting("vparamDefaultsRev", &VP_DEFAULTS_REV.to_string());
        return;
    }
    upgrade_defaults(app);
}

/// Once per `VP_DEFAULTS_REV`: add built-in virtual parameters that are missing, and refresh a built-in one
/// only while it still looks untouched (no conversion yet, and every read/write path is one the new default
/// also has). Virtual parameters an admin wrote or extended are left alone.
pub fn upgrade_defaults(app: &App) {
    let rev: u32 = app.db.get_settings().get("vparamDefaultsRev").and_then(|v| v.parse().ok()).unwrap_or(1);
    if rev >= VP_DEFAULTS_REV {
        return;
    }
    let have: HashMap<String, Value> = app.db.list_rules("vparam").into_iter().collect();
    let strs = |v: &Value, k: &str| -> Vec<String> { v[k].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default() };
    for (name, def) in default_vparams() {
        let replace = match have.get(name) {
            None => true,
            Some(old) => {
                let untouched_format = old.get("format").and_then(|f| f.as_str()).unwrap_or("").is_empty();
                let (nr, nw) = (strs(&def, "read"), strs(&def, "write"));
                untouched_format && strs(old, "read").iter().all(|p| nr.contains(p)) && strs(old, "write").iter().all(|p| nw.contains(p)) && old != &def
            }
        };
        if replace {
            app.db.put_rule("vparam", name, &def);
            tracing::info!(vparam = name, "built-in virtual parameter added/updated");
        }
    }
    app.db.set_setting("vparamDefaultsRev", &VP_DEFAULTS_REV.to_string());
}

/// Accept both our preset format and the GenieACS one ({precondition: "<json string>",
/// events: {"0 BOOTSTRAP": true}, configurations: [{type: "value", name, value}]}).
pub fn parse_preset(v: &Value) -> Result<PDef, String> {
    if v.get("configurations").is_some() {
        let mut p = PDef { weight: v.get("weight").and_then(|w| w.as_i64()).unwrap_or(0), ..Default::default() };
        p.precondition = match v.get("precondition") {
            Some(Value::String(s)) if !s.trim().is_empty() => serde_json::from_str(s).map_err(|e| format!("precondition: {e}"))?,
            Some(Value::Object(o)) => Value::Object(o.clone()),
            _ => json!({}),
        };
        if let Some(Value::Object(ev)) = v.get("events") {
            p.events = ev.iter().filter(|(_, on)| on.as_bool().unwrap_or(false)).map(|(k, _)| k.clone()).collect();
        }
        for c in v["configurations"].as_array().cloned().unwrap_or_default() {
            match c.get("type").and_then(|t| t.as_str()) {
                Some("value") => p.actions.push(Action::Value {
                    name: c["name"].as_str().unwrap_or_default().to_string(),
                    value: match &c["value"] { Value::String(s) => s.clone(), o => o.to_string() },
                    value_type: String::new(),
                }),
                Some("provision") => return Err("provision JavaScript belum didukung; gunakan aksi value/refresh/tag".into()),
                Some(other) => return Err(format!("configuration type `{other}` belum didukung")),
                None => {}
            }
        }
        return Ok(p);
    }
    serde_json::from_value(v.clone()).map_err(|e| e.to_string())
}

fn valid_name(n: &str) -> bool {
    !n.is_empty() && n.len() <= 64 && n.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
}

pub fn put_vparam(app: &App, name: &str, body: &[u8]) -> Result<(), String> {
    if !valid_name(name) {
        return Err("nama hanya huruf, angka, _ atau -".into());
    }
    let v: Value = serde_json::from_slice(body).map_err(|_| "body harus JSON {read:[...], write:[...]} (script JavaScript belum didukung)".to_string())?;
    let d: VDef = serde_json::from_value(v).map_err(|e| e.to_string())?;
    if d.read.is_empty() {
        return Err("`read` minimal satu path".into());
    }
    if !FORMATS.contains(&d.format.as_str()) {
        return Err(format!("`format` harus salah satu dari: {}", FORMATS[1..].join(", ")));
    }
    app.db.put_rule("vparam", name, &serde_json::to_value(&d).unwrap());
    Ok(())
}

pub fn put_preset(app: &App, name: &str, body: &[u8]) -> Result<(), String> {
    if !valid_name(name) {
        return Err("nama hanya huruf, angka, _ atau -".into());
    }
    let v: Value = serde_json::from_slice(body).map_err(|e| format!("JSON tidak valid: {e}"))?;
    let p = parse_preset(&v)?;
    app.db.put_rule("preset", name, &serde_json::to_value(&p).unwrap());
    Ok(())
}

// ------------------------------------------------------------------ UI handlers

pub async fn ui_list_vparams(State(app): State<Arc<App>>) -> Json<Value> {
    Json(json!(vparams(&app).into_iter().map(|(n, d)| { let mut v = serde_json::to_value(d).unwrap(); v["name"] = json!(n); v }).collect::<Vec<_>>()))
}

pub async fn ui_put_vparam(State(app): State<Arc<App>>, Extension(me): Extension<UiSession>, Path(name): Path<String>, body: Bytes) -> Response {
    guard!(need(&me, "admin"));
    match put_vparam(&app, &name, &body) {
        Ok(()) => {
            app.db.audit(&me.username, "vparam.simpan", &name, "");
            StatusCode::OK.into_response()
        }
        Err(e) => err(StatusCode::BAD_REQUEST, e),
    }
}

pub async fn ui_delete_vparam(State(app): State<Arc<App>>, Extension(me): Extension<UiSession>, Path(name): Path<String>) -> Response {
    guard!(need(&me, "admin"));
    app.db.delete_rule("vparam", &name);
    app.db.audit(&me.username, "vparam.hapus", &name, "");
    StatusCode::OK.into_response()
}

pub async fn ui_list_presets(State(app): State<Arc<App>>) -> Json<Value> {
    Json(json!(presets(&app).into_iter().map(|(n, d)| { let mut v = serde_json::to_value(d).unwrap(); v["name"] = json!(n); v }).collect::<Vec<_>>()))
}

pub async fn ui_put_preset(State(app): State<Arc<App>>, Extension(me): Extension<UiSession>, Path(name): Path<String>, body: Bytes) -> Response {
    guard!(need(&me, "admin"));
    match put_preset(&app, &name, &body) {
        Ok(()) => {
            app.db.audit(&me.username, "preset.simpan", &name, "");
            StatusCode::OK.into_response()
        }
        Err(e) => err(StatusCode::BAD_REQUEST, e),
    }
}

pub async fn ui_delete_preset(State(app): State<Arc<App>>, Extension(me): Extension<UiSession>, Path(name): Path<String>) -> Response {
    guard!(need(&me, "admin"));
    app.db.delete_rule("preset", &name);
    app.db.audit(&me.username, "preset.hapus", &name, "");
    StatusCode::OK.into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn wildcard() {
        assert!(pat_match("A.*.C", "A.7.C"));
        assert!(!pat_match("A.*.C", "A.7.D"));
        assert!(!pat_match("A.*", "A.1.C"));
    }
    #[test]
    fn picks_first_candidate() {
        let def = VDef { read: vec!["X.*.U".into(), "Y.U".into()], ignore: vec!["0.0.0.0".into()], ..Default::default() };
        let rows = [("X.2.U", Some("b"), "xsd:string", 0), ("X.10.U", Some("c"), "xsd:string", 0), ("X.1.U", Some(""), "xsd:string", 0), ("Y.U", Some("y"), "xsd:string", 0)];
        assert_eq!(vp_value(&def, rows.iter().copied()).unwrap().0, "b", "numeric order, skip empty");
        let rows = [("X.1.U", Some("0.0.0.0"), "xsd:string", 0), ("Y.U", Some("y"), "xsd:string", 0)];
        assert_eq!(vp_value(&def, rows.iter().copied()).unwrap().0, "y");
    }
    #[test]
    fn vp_prefixes_and_projection() {
        let d = |r: &[&str]| VDef { read: r.iter().map(|s| s.to_string()).collect(), ..Default::default() };
        let defs = vec![
            ("a".to_string(), d(&["IGD.WANDevice.*.X.RXPower", "IGD.WANDevice.1.Y", "Device.Optical.Interface.*.P"])),
            ("b".to_string(), d(&["IGD.LANDevice.1.WLANConfiguration.1.SSID", "IGD.WANDeviceX.Z"])),
        ];
        assert_eq!(
            read_prefixes(&defs).unwrap(),
            vec!["Device.Optical.Interface", "IGD.LANDevice.1.WLANConfiguration.1.SSID", "IGD.WANDevice", "IGD.WANDeviceX.Z"]
        );
        assert!(read_prefixes(&[("c".into(), d(&["*.X"]))]).is_none(), "leading wildcard reads the whole device");

        let p = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(projected_vparams(None), None);
        assert_eq!(projected_vparams(Some(&p(&["_id", "VirtualParameters"]))), None);
        assert_eq!(projected_vparams(Some(&p(&["VirtualParameters."]))), None);
        assert_eq!(
            projected_vparams(Some(&p(&["_id", "VirtualParameters.RXPower", "VirtualParameters.pppoeUsername._value", "VirtualParameters.RXPower"]))),
            Some(vec!["RXPower".to_string(), "pppoeUsername".to_string()])
        );
        assert_eq!(projected_vparams(Some(&p(&["_id", "InternetGatewayDevice.DeviceInfo"]))), Some(vec![]));
    }
    #[test]
    fn genieacs_preset_import() {
        let v = json!({"weight": 0, "precondition": "{\"_tags\": \"test\"}", "events": {"1 BOOT": true},
            "configurations": [{"type": "value", "name": "InternetGatewayDevice.ManagementServer.PeriodicInformInterval", "value": "300"}]});
        let p = parse_preset(&v).unwrap();
        assert_eq!(p.events, vec!["1 BOOT"]);
        assert_eq!(p.precondition, json!({"_tags": "test"}));
        assert!(matches!(&p.actions[0], Action::Value { value, .. } if value == "300"));
        assert!(event_matches(&p.events, &["1 BOOT".into(), "M Reboot".into()]));
        assert!(!event_matches(&p.events, &["2 PERIODIC".into()]));
    }
    #[test]
    fn conversions_match_genieacs_scripts() {
        assert_eq!(convert("dbm", "40").as_deref(), Some("-23.97"), "EPON raw 0.1 uW");
        assert_eq!(convert("dbm", "157").as_deref(), Some("-18.04"));
        assert_eq!(convert("dbm", "-14.012095 dBm").as_deref(), Some("-14.01"), "G300L string with unit");
        assert_eq!(convert("dbm", "-20.5").as_deref(), Some("-20.50"));
        assert_eq!(convert("dbm", "0"), None, "no light / no reading");
        assert_eq!(convert("dbm", "abc"), None);
        assert_eq!(convert("temp", "45").as_deref(), Some("45"));
        let t: i64 = convert("temp", "10957").unwrap().parse().unwrap();
        assert!((38..=44).contains(&t), "raw transceiver reading -> about 40 C, got {t}");
        assert_eq!(convert("duration", "975920").as_deref(), Some("11d 07:05:20"));
        assert_eq!(convert("duration", "59").as_deref(), Some("0d 00:00:59"));
        assert_eq!(convert("ponmode", "EPON").as_deref(), Some("EPON"));
        assert_eq!(convert("ponmode", "GPON").as_deref(), Some("GPON"));
        assert_eq!(convert("ponmode", "xPON").as_deref(), Some("GPON"));
        assert_eq!(convert("ponmode", "Ethernet").as_deref(), Some("Ethernet"));
        assert_eq!(convert("serial", "48575443DF6A2308").as_deref(), Some("HWTCDF6A2308"), "GPON vendor id");
        assert_eq!(convert("serial", "ZTEGC1234567").as_deref(), Some("ZTEGC1234567"));
        assert_eq!(convert("serial", "1c25e1aabbccddee").as_deref(), Some("1c25e1aabbccddee"), "not a vendor id");

        let def = VDef { read: vec!["A.*.N".into(), "B.*.N".into()], format: "sum".into(), ..Default::default() };
        let rows = [("A.1.N", Some("2"), "xsd:unsignedInt", 0), ("A.2.N", Some("3"), "xsd:unsignedInt", 0), ("B.1.N", Some("9"), "xsd:unsignedInt", 0)];
        assert_eq!(vp_value(&def, rows.iter().copied()).unwrap().0, "5", "sum of the first matching read path");
        let def = VDef { read: vec!["A.*.R".into(), "B.R".into()], format: "dbm".into(), ..Default::default() };
        let rows = [("A.1.R", Some("0"), "xsd:int", 0), ("B.R", Some("40"), "xsd:int", 0)];
        assert_eq!(vp_value(&def, rows.iter().copied()).unwrap().0, "-23.97", "unusable candidate skipped");
    }

    #[test]
    fn defaults_upgrade_keeps_admin_changes() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = crate::Config::default();
        cfg.db_path = dir.path().join("t.db").display().to_string();
        let app = crate::app::App::new(cfg).unwrap();
        // fresh install: every default, conversions on
        let rx: VDef = serde_json::from_value(app.db.list_rules("vparam").into_iter().find(|(n, _)| n == "RXPower").unwrap().1).unwrap();
        assert_eq!(rx.format, "dbm");
        // an install from before: old RXPower, a customised getSSID, no gettemp
        app.db.put_rule("vparam", "RXPower", &vp("Redaman optik (dBm)", &["InternetGatewayDevice.WANDevice.*.X_GponInterafceConfig.RXPower", "InternetGatewayDevice.DeviceInfo.XponInterface.RXPower"], &[], &[]));
        app.db.put_rule("vparam", "getSSID", &vp("custom", &["X.Custom.SSID"], &[], &[]));
        app.db.delete_rule("vparam", "gettemp");
        app.db.set_setting("vparamDefaultsRev", "1");
        upgrade_defaults(&app);
        let all: HashMap<String, Value> = app.db.list_rules("vparam").into_iter().collect();
        assert_eq!(all["RXPower"]["format"], json!("dbm"), "untouched built-in upgraded");
        assert_eq!(all["getSSID"]["read"], json!(["X.Custom.SSID"]), "admin change kept");
        assert!(all.contains_key("gettemp"), "missing built-in added");
        // runs once per revision
        app.db.delete_rule("vparam", "gettemp");
        upgrade_defaults(&app);
        assert!(!app.db.list_rules("vparam").iter().any(|(n, _)| n == "gettemp"), "not re-added on every start");
    }
}

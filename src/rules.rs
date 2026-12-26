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

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct VDef {
    pub description: String,
    /// Candidate paths in priority order; the first non-empty value is returned. `DeviceID.SerialNumber`,
    /// `DeviceID.OUI`, `DeviceID.ProductClass` and `DeviceID.Manufacturer` read the device identity.
    pub read: Vec<String>,
    /// Paths written on set. Every existing matching parameter is set.
    pub write: Vec<String>,
    /// Values treated as empty (e.g. "0.0.0.0").
    pub ignore: Vec<String>,
    /// Value conversion, like the GenieACS scripts of the same name did: "" (as read), "dbm" (raw optical
    /// power in 0.1 uW -> dBm), "temp" (raw transceiver reading -> deg C), "duration" (seconds -> "1d 02:03:04"),
    /// "ponmode" (WANAccessType -> GPON/EPON/Ethernet), "serial" (hex vendor id -> text), "urlhost" (host of a
    /// URL value, other values as read), "sum" (total of the first read path that matches anything),
    /// "wlanSsid" / "wlanClients" (SSID / client count of the primary WiFi slot: slot 1 unless disabled, else
    /// the enabled slot with most clients), "wlanSsidList" (enabled SSIDs joined with ", ").
    #[serde(skip_serializing_if = "String::is_empty")]
    pub format: String,
    /// `ignore` applies only to read candidates from this index on (0 = all).
    #[serde(skip_serializing_if = "is_zero")]
    pub ignore_from: usize,
    /// Values shorter than this many characters are treated as empty (0 = no limit), e.g. 8 for WiFi
    /// passwords, so a vendor field holding "128" is not shown as the password.
    #[serde(skip_serializing_if = "is_zero")]
    pub min_len: usize,
    /// Skip a candidate whose sibling `ConnectionType` is bridged (PPPoE_Bridged / IP_Bridged / bridge).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub skip_bridged: bool,
    /// Value when no candidate gives one (GenieACS scripts return "", "N/A", "Ethernet" or 0).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<Value>,
    /// Device-specific rules tried first: the first case whose `when` matches replaces `read` (or gives `value`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub cases: Vec<VCase>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct VCase {
    /// path -> expected value (case-insensitive), e.g. {"DeviceID.Manufacturer": "ZIONCOM"}
    pub when: std::collections::BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub read: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

pub const FORMATS: &[&str] = &["", "dbm", "temp", "duration", "ponmode", "serial", "urlhost", "sum", "wlanSsid", "wlanClients", "wlanSsidList"];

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

type Row<'a> = (&'a str, Option<&'a str>, &'a str, i64);

/// One device's parameter rows sorted by path, for virtual parameter evaluation: exact names by binary search,
/// patterns over the range of their literal prefix only (not a scan of every row).
pub struct Rows<'a> {
    v: Vec<Row<'a>>,
}

impl<'a> Rows<'a> {
    pub fn new(it: impl Iterator<Item = Row<'a>>) -> Self {
        let mut v: Vec<Row<'a>> = it.collect();
        v.sort_by(|a, b| a.0.cmp(b.0));
        v.dedup_by(|a, b| a.0 == b.0);
        Rows { v }
    }

    pub fn from_params(params: impl Iterator<Item = &'a ParamRow>) -> Self {
        Self::new(params.filter(|p| !p.object).map(|p| (p.path.as_str(), p.value.as_deref(), p.typ.as_str(), p.ts)))
    }

    fn get(&self, path: &str) -> Option<&'a str> {
        self.v.binary_search_by(|r| r.0.cmp(path)).ok().and_then(|i| self.v[i].1)
    }

    fn matching<'s>(&'s self, pat: &'s str) -> impl Iterator<Item = Row<'a>> + 's {
        let lit = match pat.find('*') {
            Some(i) => &pat[..i],
            None => pat,
        };
        let start = self.v.partition_point(|r| r.0 < lit);
        self.v[start..].iter().take_while(move |r| r.0.starts_with(lit)).filter(move |r| pat_match(pat, r.0)).copied()
    }

    fn any(&self, f: impl Fn(&Row<'a>) -> bool) -> bool {
        self.v.iter().any(f)
    }
}

/// (value, type, timestamp) for a definition given a device's parameter rows (plus `DeviceID.*` rows).
pub fn vp_value<'a, I>(def: &VDef, rows: I) -> Option<(String, String, i64)>
where
    I: Iterator<Item = Row<'a>>,
{
    vp_eval(def, &Rows::new(rows))
}

pub fn vp_eval(def: &VDef, rows: &Rows) -> Option<(String, String, i64)> {
    vp_lookup(def, rows).or_else(|| {
        def.default.as_ref().map(|d| match d {
            Value::Number(n) => (n.to_string(), "xsd:int".to_string(), 0),
            Value::Bool(b) => (b.to_string(), "xsd:boolean".to_string(), 0),
            Value::String(s) => (s.clone(), "xsd:string".to_string(), 0),
            other => (other.to_string(), "xsd:string".to_string(), 0),
        })
    })
}

fn bridged(rows: &Rows, path: &str) -> bool {
    let Some((parent, _)) = path.rsplit_once('.') else { return false };
    matches!(rows.get(&format!("{parent}.ConnectionType")), Some(ct) if ct == "PPPoE_Bridged" || ct == "IP_Bridged" || ct.eq_ignore_ascii_case("bridge"))
}

fn vp_lookup(def: &VDef, rows: &Rows) -> Option<(String, String, i64)> {
    let mut read = &def.read;
    for c in &def.cases {
        let hit = !c.when.is_empty() && c.when.iter().all(|(p, want)| rows.get(p).map(|v| v.eq_ignore_ascii_case(want)).unwrap_or(false));
        if hit {
            if let Some(v) = &c.value {
                return Some((v.clone(), "xsd:string".into(), 0));
            }
            read = &c.read;
            break;
        }
    }
    match def.format.as_str() {
        "sum" => {
            let mut seen = std::collections::HashSet::new();
            for pat in read {
                let (mut total, mut any, mut ts) = (0f64, false, 0i64);
                for (p, v, _, t) in rows.matching(pat) {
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
        "wlanSsid" | "wlanClients" | "wlanSsidList" => return wlan(&def.format, rows),
        _ => {}
    }
    for (i, pat) in read.iter().enumerate() {
        let mut hits: Vec<_> = rows.matching(pat).collect();
        hits.sort_by_key(|(p, ..)| sort_key(p));
        for (p, v, t, ts) in hits {
            let Some(v) = v else { continue };
            let v = v.trim();
            if v.is_empty() || v.chars().count() < def.min_len || (i >= def.ignore_from && def.ignore.iter().any(|x| x.eq_ignore_ascii_case(v))) {
                continue;
            }
            if def.skip_bridged && bridged(rows, p) {
                continue;
            }
            if def.format.is_empty() {
                return Some((v.to_string(), t.to_string(), ts));
            }
            let conv = if def.format == "serial" {
                let epon = rows.any(|(p, v, ..)| p.ends_with(".WANCommonInterfaceConfig.WANAccessType") && v.map(|v| v.to_uppercase().contains("EPON")).unwrap_or(false));
                if epon { Some(v.to_string()) } else { convert("serial", v) }
            } else {
                convert(&def.format, v)
            };
            if let Some(c) = conv {
                return Some((c, "xsd:string".into(), ts));
            }
        }
    }
    None
}

/// GenieACS getSSID / activedevices logic over InternetGatewayDevice.LANDevice.1.WLANConfiguration.{1..8}.
fn wlan(mode: &str, rows: &Rows) -> Option<(String, String, i64)> {
    const L: &str = "InternetGatewayDevice.LANDevice.1.WLANConfiguration.";
    let get = |slot: u32, leaf: &str| rows.get(&format!("{L}{slot}.{leaf}")).map(|v| v.trim().to_string());
    let ssid = |slot: u32| get(slot, "SSID").filter(|s| !s.is_empty());
    let enable = |slot: u32| get(slot, "Enable").map(|v| v == "1" || v.eq_ignore_ascii_case("true"));
    let assoc = |slot: u32| get(slot, "TotalAssociations").and_then(|v| v.parse::<f64>().ok()).unwrap_or(0.0);
    let any_igd = (1..=8).any(|i| ssid(i).is_some() || get(i, "TotalAssociations").is_some());
    if mode == "wlanSsidList" {
        let mut list: Vec<String> = (1..=8).filter(|&i| enable(i) == Some(true)).filter_map(ssid).collect();
        for i in 1..=8 {
            let en = rows.get(&format!("Device.WiFi.SSID.{i}.Enable")).map(|v| v == "1" || v.eq_ignore_ascii_case("true"));
            if en == Some(true) {
                if let Some(s) = rows.get(&format!("Device.WiFi.SSID.{i}.SSID")).filter(|s| !s.is_empty()) {
                    list.push(s.to_string());
                }
            }
        }
        return if list.is_empty() { None } else { Some((list.join(", "), "xsd:string".into(), 0)) };
    }
    if !any_igd {
        // TR-181 (e.g. MikroTik): first SSID / its client count
        let p = if mode == "wlanSsid" { "Device.WiFi.SSID.1.SSID" } else { "Device.WiFi.AccessPoint.1.AssociatedDeviceNumberOfEntries" };
        return rows.get(p).filter(|v| !v.is_empty()).map(|v| (v.to_string(), if mode == "wlanSsid" { "xsd:string" } else { "xsd:int" }.into(), 0));
    }
    let s1 = ssid(1);
    let slot = if s1.is_some() && enable(1) != Some(false) {
        1
    } else {
        let (mut best, mut best_assoc) = (0u32, -1f64);
        for i in 1..=8 {
            if ssid(i).is_none() || enable(i) == Some(false) {
                continue;
            }
            if assoc(i) > best_assoc {
                best_assoc = assoc(i);
                best = i;
            }
        }
        best
    };
    if mode == "wlanClients" {
        let n = if slot == 0 { assoc(1) } else { assoc(slot) };
        return Some((fmt_num(n), "xsd:int".into(), 0));
    }
    let name = if slot > 0 { ssid(slot) } else { None }.or(s1).or_else(|| (1..=8).find_map(ssid));
    name.map(|s| (s, "xsd:string".into(), 0))
}

/// Number printed like JavaScript does (shortest form, no trailing zeros).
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
            let n = lead_num(v)?;
            if n > 0.0 {
                // EPON/CMCC/CT-COM/ZTE report 0.1 uW: dBm = 30 + 10*log10(n * 1e-7), rounded up to 0.01
                Some(fmt_num(((30.0 + 10.0 * (n * 1e-7).log10()) * 100.0).ceil() / 100.0))
            } else if n < 0.0 {
                // already dBm: passed through as the device reports it ("-21.30"), unit text dropped
                Some(if v.trim().parse::<f64>().is_ok() { v.trim().to_string() } else { fmt_num((n * 100.0).round() / 100.0) })
            } else {
                None
            }
        }
        "temp" => {
            let n = lead_num(v)?;
            if n < 150.0 {
                return Some(v.trim().to_string());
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
            // GenieACS getSerialNumber: a hex serial (not 40ee15...) gets its first 4 bytes decoded as text
            let s = v.trim();
            if s.is_empty() || !s.chars().all(|c| c.is_ascii_hexdigit()) || s.contains("40ee15") {
                return Some(s.to_string());
            }
            let head = &s[..s.len().min(8)];
            let text: String = head
                .as_bytes()
                .chunks(2)
                .filter_map(|c| std::str::from_utf8(c).ok().and_then(|h| u8::from_str_radix(h, 16).ok()))
                .map(char::from)
                .collect();
            // a vendor id is 4 letters/digits ("HWTC", "ZTEG"); anything else would decode to garbage, keep it
            if text.chars().count() != 4 || !text.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()) {
                return Some(s.to_string());
            }
            Some(format!("{text}{}", &s[head.len()..]))
        }
        "urlhost" => {
            let s = v.trim();
            let lower = s.to_ascii_lowercase();
            if let Some(rest) = lower.strip_prefix("http://").or_else(|| lower.strip_prefix("https://")) {
                let start = s.len() - rest.len();
                let host: String = s[start..].chars().take_while(|c| *c != ':' && *c != '/').collect();
                return (!host.is_empty() && host != "0.0.0.0" && host != "127.0.0.1").then_some(host);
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
    let devs: Vec<DeviceRow> = match device {
        Some(d) => app.db.get_device(d).into_iter().collect(),
        None => app.db.list_devices(),
    };
    let mut out = HashMap::new();
    for dev in devs {
        for row in vp_rows_for(app, &defs, &dev) {
            out.insert((dev.id.clone(), row.path.clone()), row);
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
/// Every concrete pattern the definitions may look at: read paths, case paths, bridged siblings, the
/// WANAccessType a serial conversion checks. `None` when a pattern starts with a wildcard.
fn read_patterns(defs: &[(String, VDef)]) -> Option<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    for (_, d) in defs {
        let mut pats: Vec<&String> = d.read.iter().collect();
        for c in &d.cases {
            pats.extend(c.read.iter());
            pats.extend(c.when.keys());
        }
        for pat in pats {
            if pat.starts_with("DeviceID.") {
                continue;
            }
            if pat.is_empty() || pat.starts_with('*') {
                return None;
            }
            out.push(pat.clone());
            if d.skip_bridged {
                if let Some((parent, _)) = pat.rsplit_once('.') {
                    out.push(format!("{parent}.ConnectionType"));
                }
            }
        }
        if d.format == "serial" {
            out.push("InternetGatewayDevice.WANDevice.*.WANCommonInterfaceConfig.WANAccessType".into());
        }
    }
    out.sort();
    out.dedup();
    Some(out)
}

#[cfg(test)]
fn read_prefixes(defs: &[(String, VDef)]) -> Option<Vec<String>> {
    let mut pre: Vec<String> = read_patterns(defs)?.iter().map(|p| p.split('.').take_while(|s| *s != "*").collect::<Vec<_>>().join(".")).collect();
    pre.sort();
    pre.dedup();
    let mut out: Vec<String> = Vec::new();
    for p in pre {
        if !out.iter().any(|q| p == *q || p.starts_with(&format!("{q}."))) {
            out.push(p);
        }
    }
    Some(out)
}

/// `DeviceID.*` rows the definitions may read (GenieACS exposes them to scripts).
pub fn device_id_rows(dev: &DeviceRow) -> Vec<ParamRow> {
    [("SerialNumber", &dev.serial), ("OUI", &dev.oui), ("ProductClass", &dev.product_class), ("Manufacturer", &dev.manufacturer)]
        .into_iter()
        .map(|(k, v)| ParamRow { path: format!("DeviceID.{k}"), value: Some(v.clone()), typ: "xsd:string".into(), writable: Some(false), object: false, ts: 0 })
        .collect()
}

/// Virtual parameter rows of one device. Reads only the subtrees the definitions point at, through the
/// (device_id, path) primary key, and matches the patterns here instead of with SQL LIKE over every row.
pub fn vp_rows_for(app: &App, defs: &[(String, VDef)], dev: &DeviceRow) -> Vec<ParamRow> {
    if defs.is_empty() {
        return vec![];
    }
    let mut rows = match read_patterns(defs) {
        Some(p) => app.db.get_params_matching(&dev.id, &p),
        None => app.db.get_params(&dev.id),
    };
    rows.extend(device_id_rows(dev));
    let mut out = Vec::new();
    let idx = Rows::from_params(rows.iter());
    for (name, def) in defs {
        if let Some((v, t, _)) = vp_eval(def, &idx) {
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
pub fn device_vparams(app: &App, dev: &DeviceRow, params: &[ParamRow]) -> Vec<Value> {
    let ids = device_id_rows(dev);
    let idx = Rows::from_params(params.iter().chain(ids.iter()));
    vparams(app)
        .into_iter()
        .map(|(name, def)| {
            let v = vp_eval(&def, &idx);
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
    let value = if def.ignore.iter().any(|i| i == "blank") { value.trim() } else { value };
    if def.ignore.iter().any(|i| i == "blank") && (value.is_empty() || def.ignore.iter().any(|i| i == value)) {
        anyhow::bail!("nilai `{name}` kosong / tidak valid, tidak dikirim ke perangkat");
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
    let root = app.db.get_device(device_id).map(|d| d.root).filter(|r| !r.is_empty()).unwrap_or_else(|| "InternetGatewayDevice.".into());
    let mut out = Vec::new();
    for (name, def) in vparams(app) {
        if !names.is_empty() && !names.contains(&name) {
            continue;
        }
        let mut pats: Vec<&String> = def.read.iter().collect();
        for c in &def.cases {
            pats.extend(c.read.iter());
        }
        let pats: Vec<&String> = pats.into_iter().filter(|p| !p.starts_with("DeviceID.")).collect();
        let mut hit: Vec<String> = params.iter().filter(|p| !p.object && pats.iter().any(|r| pat_match(r, &p.path))).map(|p| p.path.clone()).collect();
        if hit.is_empty() {
            // nothing cached yet: only literal names of this device's data model (others would fault 9005)
            hit = pats.iter().filter(|r| !r.contains('*') && r.starts_with(root.as_str())).map(|r| r.to_string()).collect();
        }
        if def.skip_bridged {
            let sib: Vec<String> = hit.iter().filter_map(|p| p.rsplit_once('.').map(|(a, _)| format!("{a}.ConnectionType"))).filter(|s| params.iter().any(|p| &p.path == s)).collect();
            hit.extend(sib);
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

/// A preset value already sent is not sent again for an hour, even when the CPE reads it back differently
/// (masked passwords) or does not report it at all.
const PRESET_RESEND_MS: i64 = 3_600_000;
/// A preset value the CPE rejected (9003 / 9005 / 9007 ...) is retried after a day, like GenieACS `declare()`
/// with a daily timestamp, instead of faulting again at every inform.
const PRESET_REJECT_MS: i64 = 86_400_000;

/// The CPE rejected this single preset value: do not send it again for a day.
pub fn preset_rejected(app: &App, device_id: &str, path: &str, value: &str) {
    let until = crate::util::now_ms() + PRESET_REJECT_MS;
    app.preset_memo.lock().insert((device_id.to_string(), path.to_string()), (value.to_string(), until));
}

/// Steps contributed by matching presets for this inform.
pub fn preset_steps(app: &App, device_id: &str, events: &[String]) -> Vec<Step> {
    if events.iter().any(|e| e.starts_with("0 ") || e.starts_with("1 ")) {
        // (factory) reboot: the CPE may have lost what was set, send everything again
        app.preset_memo.lock().retain(|(d, _), _| d != device_id);
    }
    // only enabled presets for this inform's events: nothing is read from the database otherwise
    let list: Vec<(String, PDef)> = presets(app).into_iter().filter(|(_, p)| p.enabled && event_matches(&p.events, events)).collect();
    if list.is_empty() {
        return vec![];
    }
    let Some(dev) = app.db.get_device(device_id) else { return vec![] };
    let now = crate::util::now_ms();
    let params = app.db.get_params(device_id);
    let mut pmap: crate::query::ParamMap = params.iter().map(|p| ((device_id.to_string(), p.path.clone()), p.clone())).collect();
    if list.iter().any(|(_, p)| p.precondition.to_string().contains(VP_ROOT)) {
        pmap.extend(vp_rows(app, &[], Some(device_id)));
    }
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
                        // only parameters this CPE has: like GenieACS `declare()`, a name the device does not
                        // have is skipped instead of being sent (and rejected with 9003 / 9005 at every inform)
                        expand_set(app, device_id, vp, value, &typ).unwrap_or_default().into_iter().filter(|(p, _, _)| params.iter().any(|x| &x.path == p)).collect()
                    } else {
                        let t = params.iter().find(|x| &x.path == name).map(|x| x.typ.clone()).filter(|t| t.starts_with("xsd:")).unwrap_or(typ);
                        vec![(name.clone(), value.clone(), t)]
                    };
                    for (path, v, t) in targets {
                        let current = params.iter().find(|x| x.path == path).and_then(|x| x.value.clone());
                        let recent = app.preset_memo.lock().get(&(device_id.to_string(), path.clone())).is_some_and(|(sent, until)| sent == &v && *until > now);
                        if current.as_deref() != Some(v.as_str()) && !recent && !spv.iter().any(|x| x.0 == path) {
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
        let mut memo = app.preset_memo.lock();
        if memo.len() > 200_000 {
            memo.retain(|_, (_, until)| *until > now);
        }
        for (path, v, _) in &spv {
            memo.insert((device_id.to_string(), path.clone()), (v.clone(), now + PRESET_RESEND_MS));
        }
        drop(memo);
        steps.insert(0, Step::new(Rpc::Spv(spv), Purpose::Preset));
    }
    steps
}

// ------------------------------------------------------------------ defaults + import

fn vp(desc: &str, read: &[&str], write: &[&str], ignore: &[&str]) -> Value {
    json!({"description": desc, "read": read, "write": write, "ignore": ignore})
}

fn vx(desc: &str, read: &[&str], write: &[&str], extra: Value) -> Value {
    let mut v = json!({"description": desc, "read": read, "write": write, "ignore": []});
    if let (Some(o), Some(x)) = (v.as_object_mut(), extra.as_object()) {
        for (k, val) in x {
            o.insert(k.clone(), val.clone());
        }
    }
    v
}

/// Bump when `default_vparams` changes; existing installs pick the change up once (see `upgrade_defaults`).
const VP_DEFAULTS_REV: u32 = 4;

const IGD: &str = "InternetGatewayDevice.";
const WCD: &str = "InternetGatewayDevice.WANDevice.1.WANConnectionDevice.";
const WLAN: &str = "InternetGatewayDevice.LANDevice.1.WLANConfiguration.";

fn igd(p: &[&str]) -> Vec<String> {
    p.iter().map(|x| format!("{IGD}{x}")).collect()
}

fn refs(v: &[String]) -> Vec<&str> {
    v.iter().map(|s| s.as_str()).collect()
}

/// Virtual parameters of the BillingHub GenieACS install (db/virtualParameters/*.js + the export), same names,
/// same candidate order, same output. Comments name the script each one mirrors.
pub fn default_vparams() -> Vec<(&'static str, Value)> {
    let w = |slots: &[&str], leaf: &str| -> Vec<String> { slots.iter().map(|s| format!("{WCD}{s}.{leaf}")).collect() };
    let any_ppp = |leaf: &str| format!("InternetGatewayDevice.WANDevice.*.WANConnectionDevice.*.WANPPPConnection.*.{leaf}");
    // pppoeUsername.js / pppoePassword.js: WCD 3.1, 2.1, 4.1, 5.1, 1.1, then any; bridged slots skipped
    let user_keys: Vec<String> = w(&["3.WANPPPConnection.1", "2.WANPPPConnection.1", "4.WANPPPConnection.1", "5.WANPPPConnection.1", "1.WANPPPConnection.1"], "Username").into_iter().chain([any_ppp("Username"), "Device.PPP.Interface.*.Username".into()]).collect();
    let pass_keys: Vec<String> = w(&["3.WANPPPConnection.1", "2.WANPPPConnection.1", "4.WANPPPConnection.1", "5.WANPPPConnection.1", "1.WANPPPConnection.1"], "Password").into_iter().chain([any_ppp("Password"), "Device.PPP.Interface.*.Password".into()]).collect();
    // pppoeUsername2.js
    let mut user2: Vec<String> = w(&["1.WANPPPConnection.1"], "Username");
    user2.push("InternetGatewayDevice.WANDevice.*.WANConnectionDevice.1.WANPPPConnection.2.Username".into());
    user2.extend(w(&["2.WANPPPConnection.1", "2.WANPPPConnection.2", "3.WANPPPConnection.1", "3.WANPPPConnection.2", "4.WANPPPConnection.1", "4.WANPPPConnection.2", "5.WANPPPConnection.1"], "Username"));
    user2.push(any_ppp("Username"));
    user2.push("Device.PPP.Interface.*.Username".into());
    let user2_alt = user2.len();
    user2.extend(igd(&["X_CT-COM_UserInfo.UserName", "X_CU_UserInfo.UserName", "X_CMCC_UserInfo.ServiceName", "X_CMCC_UserInfo.UserName", "DeviceInfo.X_HW_ServiceInfo.UserName"]));
    user2.push("DeviceID.SerialNumber".into());
    // pppoeIP (export)
    let mut ppp_ip: Vec<String> = w(&["1.WANPPPConnection.1"], "ExternalIPAddress");
    ppp_ip.push("InternetGatewayDevice.WANDevice.*.WANConnectionDevice.1.WANPPPConnection.2.ExternalIPAddress".into());
    ppp_ip.extend(w(&["2.WANPPPConnection.1", "2.WANPPPConnection.2", "3.WANPPPConnection.1", "4.WANPPPConnection.1", "5.WANPPPConnection.1"], "ExternalIPAddress"));
    ppp_ip.push(any_ppp("ExternalIPAddress"));
    ppp_ip.push("Device.IP.Interface.1.IPv4Address.1.IPAddress".into());
    // IPTR069.js: host of ConnectionRequestURL, WAN IP connections, TR-181, then pppoeIP's list
    let mut tr069: Vec<String> = vec!["InternetGatewayDevice.ManagementServer.ConnectionRequestURL".into(), "Device.ManagementServer.ConnectionRequestURL".into(), "InternetGatewayDevice.WANDevice.*.WANConnectionDevice.*.WANIPConnection.*.ExternalIPAddress".into()];
    tr069.extend(w(&["1.WANIPConnection.1", "1.WANIPConnection.2", "2.WANIPConnection.1"], "ExternalIPAddress"));
    tr069.push("Device.IP.Interface.1.IPv4Address.1.IPAddress".into());
    tr069.extend(ppp_ip.iter().cloned());
    // pppoeMac.js / displayMac.js / MacAddress.js / PonMac
    // after the script's slots (unchanged order): the PPPoE WAN in any other slot, e.g. WCD 5 on HSAirPo XPW300
    let mut ppp_mac = w(&["3.WANPPPConnection.1", "2.WANPPPConnection.1", "4.WANPPPConnection.1", "1.WANPPPConnection.2", "1.WANPPPConnection.1"], "MACAddress");
    ppp_mac.push(any_ppp("MACAddress"));
    let mut disp_mac = w(&["3.WANPPPConnection.1", "2.WANPPPConnection.1", "4.WANPPPConnection.1", "1.WANPPPConnection.2"], "MACAddress");
    disp_mac.extend(igd(&["LANDevice.1.LANHostConfigManagement.MACAddress", "DeviceInfo.X_CU_SerialNumber"]));
    disp_mac.push(any_ppp("MACAddress"));
    let mut mac = igd(&["LANDevice.1.LANHostConfigManagement.MACAddress"]);
    mac.extend(w(&["1.WANPPPConnection.1", "1.WANPPPConnection.2"], "MACAddress"));
    mac.extend(igd(&["DeviceInfo.X_CU_SerialNumber"]));
    mac.extend(["Device.Ethernet.Interface.1.MACAddress".to_string(), "Device.DeviceInfo.SerialNumber".to_string()]);
    mac.push(any_ppp("MACAddress"));
    let pon_mac = igd(&["DeviceInfo.X_CU_SerialNumber", "LANDevice.1.LANHostConfigManagement.MACAddress"]);
    // WlanPassword.js: wildcard order, then per slot incl. CT-COM / ZTE fields
    let mut wpa: Vec<String> = vec![format!("{WLAN}*.PreSharedKey.1.KeyPassphrase"), format!("{WLAN}*.KeyPassphrase"), format!("{WLAN}*.PreSharedKey.1.PreSharedKey"), "Device.WiFi.AccessPoint.*.Security.KeyPassphrase".into(), "Device.WiFi.AccessPoint.*.Security.PreSharedKey".into()];
    wpa.extend([format!("{WLAN}*.X_CT-COM_WPSKeyWord"), format!("{WLAN}*.X_ZTE-COM_Password")]);
    let wpa_w: Vec<String> = vec![format!("{WLAN}*.PreSharedKey.1.KeyPassphrase"), format!("{WLAN}*.KeyPassphrase"), format!("{WLAN}*.PreSharedKey.1.PreSharedKey"), "Device.WiFi.AccessPoint.*.Security.KeyPassphrase".into(), "Device.WiFi.AccessPoint.*.Security.PreSharedKey".into()];
    let wlan_rows: Vec<String> = vec![format!("{WLAN}*.SSID"), format!("{WLAN}*.Enable"), format!("{WLAN}*.TotalAssociations"), "Device.WiFi.SSID.*.SSID".into(), "Device.WiFi.SSID.*.Enable".into(), "Device.WiFi.AccessPoint.*.AssociatedDeviceNumberOfEntries".into()];
    // RXPower (export): vendor order; raw 0.1 uW converted, dBm passed through; "N/A" when absent
    let rx = igd(&[
        "WANDevice.*.X_ZTE-COM_WANPONInterfaceConfig.RXPower",
        "WANDevice.*.X_CMCC_EponInterfaceConfig.RXPower",
        "WANDevice.*.X_CMCC_GponInterfaceConfig.RXPower",
        "WANDevice.*.X_CT-COM_EponInterfaceConfig.RXPower",
        "WANDevice.*.X_CT-COM_GponInterfaceConfig.RXPower",
        "WANDevice.*.X_CU_WANEPONInterfaceConfig.OpticalTransceiver.RXPower",
        "WANDevice.*.X_GponInterafceConfig.RXPower",
        "WANDevice.*.X_FH_GponInterfaceConfig.RXPower",
        "X_ALU_OntOpticalParam.RXPower",
        // not in the GenieACS script, seen on G300L / TR-181 units
        "WANDevice.*.X_CU_WANGPONInterfaceConfig.OpticalTransceiver.RXPower",
        "DeviceInfo.XponInterface.RXPower",
    ]);
    let rx: Vec<String> = rx.into_iter().chain(["Device.Optical.Interface.*.Stats.SignalRxPower".to_string()]).collect();
    // gettemp (export)
    let temp = igd(&[
        "WANDevice.1.X_CU_WANEPONInterfaceConfig.OpticalTransceiver.Temperature",
        "WANDevice.1.X_CU_WANGPONInterfaceConfig.OpticalTransceiver.Temperature",
        "WANDevice.1.X_ZTE-COM_WANPONInterfaceConfig.TransceiverTemperature",
        "WANDevice.1.X_CMCC_EponInterfaceConfig.TransceiverTemperature",
        "WANDevice.1.X_CMCC_GponInterfaceConfig.TransceiverTemperature",
        "WANDevice.1.X_GponInterafceConfig.TransceiverTemperature",
        "WANDevice.1.X_CT-COM_EponInterfaceConfig.TransceiverTemperature",
        "WANDevice.1.X_CT-COM_GponInterfaceConfig.TransceiverTemperature",
        "WANDevice.1.X_FH_GponInterfaceConfig.TransceiverTemperature",
    ]);
    // superAdmin.js / export superPassword, userAdmin, userPassword
    let sa_r = igd(&["X_CU_Function.Web.AdminName", "UserInterface.X_ZTE-COM_WebUserInfo.AdminName", "UserInterface.X_HW_WebUserInfo.2.UserName", "X_Authentication.WebAccount.UserName", "User.1.Username", "X_ZTE-COM_UserInterface.X_ZTE-COM_WebUserInfo.AdminName", "DeviceInfo.X_CMCC_TeleComAccount.Username", "DeviceInfo.X_CT-COM_TeleComAccount.Username"]);
    let mut sa_w = sa_r.clone();
    sa_w.extend(igd(&["X_CU_Function.ServiceMgt.LocalAdminName"]));
    let sp_r = igd(&["X_CU_Function.Web.AdminPassword", "X_Authentication.WebAccount.Password", "UserInterface.X_HW_WebUserInfo.2.Password", "DeviceInfo.X_CT-COM_TeleComAccount.Password", "DeviceInfo.X_CMCC_TeleComAccount.Password", "DeviceInfo.X_FH_Account.X_FH_WebUserInfo.WebSuperPassword", "User.1.Password", "UserInterface.X_ZTE-COM_WebUserInfo.AdminPassword", "X_ZTE-COM_UserInterface.X_ZTE-COM_WebUserInfo.AdminPassword"]);
    let ua_r = igd(&["X_CU_Function.Web.UserName", "UserInterface.X_ZTE-COM_WebUserInfo.UserName", "UserInterface.X_HW_WebUserInfo.1.UserName", "DeviceInfo.X_FH_Account.X_FH_WebUserInfo.WebUsername", "User.2.Username", "X_ZTE-COM_UserInterface.X_ZTE-COM_WebUserInfo.UserName"]);
    let up_r = igd(&["X_CU_Function.Web.UserPassword", "UserInterface.X_ZTE-COM_WebUserInfo.UserPassword", "UserInterface.X_HW_WebUserInfo.1.Password", "DeviceInfo.X_FH_Account.X_FH_WebUserInfo.WebPassword", "User.2.Password", "X_ZTE-COM_UserInterface.X_ZTE-COM_WebUserInfo.UserPassword"]);
    let ppp_up = vec![format!("{WCD}*.WANPPPConnection.*.Uptime")];
    let empty = json!({"default": ""});
    vec![
        ("pppoeUsername", vx("Username PPPoE (WCD 3,2,4,5,1 lalu semua slot)", &refs(&user_keys), &[&any_ppp("Username"), "Device.PPP.Interface.*.Username"], json!({"skipBridged": true, "default": ""}))),
        ("pppoePassword", vx("Password PPPoE", &refs(&pass_keys), &[&any_ppp("Password"), "Device.PPP.Interface.*.Password"], json!({"skipBridged": true, "default": ""}))),
        ("pppoeUsername2", vx("Username PPPoE, cadangan info layanan / serial", &refs(&user2), &[], json!({"skipBridged": true, "ignore": ["default", "admin", "root", "user"], "ignoreFrom": user2_alt, "default": ""}))),
        ("pppoeIP", vx("IP WAN PPPoE", &refs(&ppp_ip), &[], json!({"skipBridged": true, "ignore": ["0.0.0.0"], "default": ""}))),
        ("IPTR069", vx("IP manajemen TR-069 (host ConnectionRequestURL)", &refs(&tr069), &[], json!({"skipBridged": true, "ignore": ["0.0.0.0"], "format": "urlhost", "default": ""}))),
        ("pppoeMac", vx("MAC WAN PPPoE", &refs(&ppp_mac), &[], json!({"skipBridged": true, "ignore": ["00:00:00:00:00:00"], "default": ""}))),
        ("displayMac", vx("MAC untuk ditampilkan", &refs(&disp_mac), &[], json!({"skipBridged": true, "ignore": ["00:00:00:00:00:00", "0:0:0:0:0:0"], "default": ""}))),
        ("MacAddress", vx("MAC perangkat", &refs(&mac), &[], empty.clone())),
        ("PonMac", vx("MAC PON", &refs(&pon_mac), &[], json!({"default": "", "cases": [{"when": {"DeviceID.Manufacturer": "ZIONCOM"}, "read": [format!("{WCD}1.WANPPPConnection.1.MACAddress")]}]}))),
        ("getSSID", vx("SSID utama (slot 1, atau slot aktif dengan klien terbanyak)", &refs(&wlan_rows), &[&format!("{WLAN}1.SSID"), "Device.WiFi.SSID.1.SSID"], json!({"format": "wlanSsid", "default": ""}))),
        ("SSID", vx("Semua SSID aktif", &refs(&wlan_rows), &[], json!({"format": "wlanSsidList", "default": "Unknown"}))),
        ("activedevices", vx("Jumlah klien WiFi di SSID utama", &refs(&wlan_rows), &[], json!({"format": "wlanClients", "default": 0}))),
        ("WlanPassword", vx("Password WiFi", &refs(&wpa), &refs(&wpa_w), json!({"ignore": ["(write-only)", "(hidden)", "blank"], "minLen": 8, "default": ""}))),
        ("RXPower", vx("Redaman optik (dBm)", &refs(&rx), &[], json!({"format": "dbm", "default": "N/A"}))),
        ("gettemp", vx("Suhu modul optik (°C)", &refs(&temp), &[], json!({"format": "temp", "default": "N/A"}))),
        ("getponmode", vx("Mode PON (GPON / EPON / Ethernet)", &["InternetGatewayDevice.WANDevice.*.WANCommonInterfaceConfig.WANAccessType"], &[], json!({"format": "ponmode", "default": "Ethernet", "cases": [{"when": {"DeviceID.Manufacturer": "RAISECOM"}, "value": "GPON"}]}))),
        ("getdeviceuptime", vx("Uptime perangkat", &["InternetGatewayDevice.DeviceInfo.UpTime", "Device.DeviceInfo.UpTime"], &[], json!({"format": "duration", "default": ""}))),
        ("getpppuptime", vx("Uptime PPPoE", &refs(&ppp_up), &[], json!({"format": "duration", "default": ""}))),
        ("getSerialNumber", vx("Serial number (teks)", &["DeviceID.SerialNumber"], &[], json!({"format": "serial", "default": ""}))),
        ("superAdmin", vx("Username admin web ONT", &refs(&sa_r), &refs(&sa_w), empty.clone())),
        ("superPassword", vx("Password admin web ONT", &refs(&sp_r), &refs(&sp_r), empty.clone())),
        ("userAdmin", vx("Username user web ONT", &refs(&ua_r), &refs(&ua_r), empty.clone())),
        ("userPassword", vx("Password user web ONT", &refs(&up_r), &refs(&up_r), empty)),
    ]
}

/// Built-in virtual parameters shipped by v0.1.0/v0.1.1, to recognise ones nobody edited.
fn legacy_defaults_v1() -> Vec<(&'static str, Value)> {
    const W: &str = "InternetGatewayDevice.WANDevice.*.WANConnectionDevice.*.";
    const L: &str = "InternetGatewayDevice.LANDevice.1.WLANConfiguration.";
    vec![
        ("pppoeUsername", vp("Username PPPoE (semua slot WAN)", &[&format!("{W}WANPPPConnection.*.Username"), "Device.PPP.Interface.*.Username"], &[&format!("{W}WANPPPConnection.*.Username"), "Device.PPP.Interface.*.Username"], &[])),
        ("pppoePassword", vp("Password PPPoE", &[&format!("{W}WANPPPConnection.*.Password"), "Device.PPP.Interface.*.Password"], &[&format!("{W}WANPPPConnection.*.Password"), "Device.PPP.Interface.*.Password"], &[])),
        ("getSSID", vp("SSID utama", &[&format!("{L}1.SSID"), &format!("{L}*.SSID"), "Device.WiFi.SSID.1.SSID"], &[&format!("{L}1.SSID"), "Device.WiFi.SSID.1.SSID"], &[])),
        ("WlanPassword", vp("Password WiFi (semua SSID)", &[&format!("{L}*.KeyPassphrase"), &format!("{L}*.PreSharedKey.1.KeyPassphrase"), &format!("{L}*.PreSharedKey.1.PreSharedKey"), "Device.WiFi.AccessPoint.*.Security.KeyPassphrase"], &[&format!("{L}*.KeyPassphrase"), &format!("{L}*.PreSharedKey.1.KeyPassphrase"), "Device.WiFi.AccessPoint.*.Security.KeyPassphrase"], &["(write-only)", "(hidden)", "blank"])),
        ("activedevices", vp("Jumlah klien WiFi SSID 1", &[&format!("{L}1.TotalAssociations"), "Device.WiFi.AccessPoint.1.AssociatedDeviceNumberOfEntries"], &[], &[])),
        ("IPTR069", vp("IP WAN / TR-069", &[&format!("{W}WANPPPConnection.*.ExternalIPAddress"), &format!("{W}WANIPConnection.*.ExternalIPAddress"), "Device.IP.Interface.*.IPv4Address.*.IPAddress"], &[], &["0.0.0.0"])),
        ("pppoeMac", vp("MAC WAN PPPoE", &[&format!("{W}WANPPPConnection.*.MACAddress")], &[], &[])),
        ("MacAddress", vp("MAC perangkat", &[&format!("{W}WANPPPConnection.*.MACAddress"), &format!("{W}WANIPConnection.*.MACAddress"), "InternetGatewayDevice.LANDevice.1.LANEthernetInterfaceConfig.1.MACAddress", "Device.Ethernet.Interface.1.MACAddress"], &[], &[])),
        ("RXPower", vp("Redaman optik (dBm)", &["InternetGatewayDevice.WANDevice.*.X_GponInterafceConfig.RXPower", "InternetGatewayDevice.WANDevice.*.X_ZTE-COM_WANPONInterfaceConfig.RXPower", "InternetGatewayDevice.WANDevice.*.X_CT-COM_GponInterfaceConfig.RXPower", "InternetGatewayDevice.WANDevice.*.X_FH_GponInterfaceConfig.RXPower", "Device.Optical.Interface.*.Stats.SignalRxPower"], &[], &[])),
        ("superAdmin", vp("Username admin web ONT", &["InternetGatewayDevice.UserInterface.X_HW_WebUserInfo.2.UserName", "InternetGatewayDevice.X_ZTE-COM_UserInterface.X_ZTE-COM_WebUserInfo.AdminName", "InternetGatewayDevice.UserInterface.X_ZTE-COM_WebUserInfo.AdminName", "InternetGatewayDevice.X_CU_Function.Web.AdminName", "InternetGatewayDevice.User.1.Username"], &["InternetGatewayDevice.UserInterface.X_HW_WebUserInfo.2.UserName", "InternetGatewayDevice.X_ZTE-COM_UserInterface.X_ZTE-COM_WebUserInfo.AdminName", "InternetGatewayDevice.UserInterface.X_ZTE-COM_WebUserInfo.AdminName", "InternetGatewayDevice.X_CU_Function.Web.AdminName", "InternetGatewayDevice.User.1.Username"], &[])),
    ]
}

/// Remote web / SSH access from WAN as the GenieACS BillingHub `default` provision set it per vendor (Huawei
/// AclServices, ZTE IPV4ServiceControl, FiberHome ACL). Shipped DISABLED: it opens the ONT management to the
/// WAN side; enable it in the dashboard when the network needs it. Each applies only when the ONT has the
/// parameters (`$exists`), and only changed values are sent.
pub fn default_presets() -> Vec<(&'static str, Value)> {
    let ex = |paths: &[&str]| -> Value { json!({"$and": paths.iter().map(|p| json!({*p: {"$exists": true}})).collect::<Vec<_>>()}) };
    let val = |n: &str, v: &str, t: &str| json!({"type": "value", "name": n, "value": v, "valueType": t});
    const HW: &str = "InternetGatewayDevice.X_HW_Security.";
    const ZTE: &str = "InternetGatewayDevice.Firewall.X_ZTE-COM_ServiceControl.IPV4ServiceControl.1.";
    const FH: &str = "InternetGatewayDevice.";
    vec![
        (
            "vendor-huawei-remote",
            json!({"description": "Huawei: buka akses web/SSH/Telnet dari WAN (AclServices), firewall Custom, balas ping (provision default GenieACS)", "enabled": false, "weight": 10,
                "precondition": ex(&[&format!("{HW}AclServices.HTTPWanEnable"), &format!("{HW}AclServices.SSHWanEnable"), &format!("{HW}AclServices.TELNETWanEnable")]),
                "events": [], "actions": [
                    val(&format!("{HW}AclServices.SSHWanEnable"), "true", "xsd:boolean"),
                    val(&format!("{HW}AclServices.HTTPWanEnable"), "true", "xsd:boolean"),
                    val(&format!("{HW}AclServices.TELNETWanEnable"), "true", "xsd:boolean"),
                ]}),
        ),
        (
            "vendor-huawei-firewall",
            json!({"description": "Huawei: level firewall Custom dan ICMP echo reply (provision default GenieACS)", "enabled": false, "weight": 11,
                "precondition": ex(&[&format!("{HW}X_HW_FirewallLevel"), &format!("{HW}Dosfilter.IcmpEchoReplyEn")]),
                "events": [], "actions": [
                    val(&format!("{HW}X_HW_FirewallLevel"), "Custom", "xsd:string"),
                    val(&format!("{HW}Dosfilter.IcmpEchoReplyEn"), "0", "xsd:string"),
                ]}),
        ),
        (
            "vendor-zte-remote",
            json!({"description": "ZTE: akses web dari WAN (IPV4ServiceControl.1 HTTP, WAN_ALL) (provision default GenieACS)", "enabled": false, "weight": 10,
                "precondition": ex(&[&format!("{ZTE}ServiceType"), &format!("{ZTE}Ingress"), &format!("{ZTE}Enable")]),
                "events": [], "actions": [
                    val(&format!("{ZTE}ServiceType"), "HTTP", "xsd:string"),
                    val(&format!("{ZTE}Ingress"), "WAN_ALL", "xsd:string"),
                    val(&format!("{ZTE}Enable"), "true", "xsd:boolean"),
                ]}),
        ),
        (
            "vendor-fiberhome-remote",
            json!({"description": "FiberHome: ACL + remote web login dari WAN (provision default GenieACS)", "enabled": false, "weight": 10,
                "precondition": ex(&[&format!("{FH}X_FH_ACL.Enable"), &format!("{FH}X_FH_FireWall.REMOTEACCEnable"), &format!("{FH}X_FH_Remoteweblogin.webloginenable")]),
                "events": [], "actions": [
                    val(&format!("{FH}X_FH_ACL.Enable"), "1", "xsd:unsignedInt"),
                    val(&format!("{FH}X_FH_FireWall.REMOTEACCEnable"), "true", "xsd:boolean"),
                    val(&format!("{FH}X_FH_Remoteweblogin.webloginenable"), "1", "xsd:string"),
                ]}),
        ),
    ]
}

/// Add the built-in presets that are missing, once per revision (an admin's deletion sticks).
fn seed_presets(app: &App) {
    const REV: u32 = 1;
    let rev: u32 = app.db.get_settings().get("presetDefaultsRev").and_then(|v| v.parse().ok()).unwrap_or(0);
    if rev >= REV {
        return;
    }
    let have: std::collections::HashSet<String> = app.db.list_rules("preset").into_iter().map(|(n, _)| n).collect();
    for (n, p) in default_presets() {
        if !have.contains(n) {
            app.db.put_rule("preset", n, &p);
        }
    }
    app.db.set_setting("presetDefaultsRev", &REV.to_string());
}

pub fn seed_defaults(app: &App) {
    seed_presets(app);
    if app.db.count_rules("vparam") == 0 {
        for (n, d) in default_vparams() {
            app.db.put_rule("vparam", n, &d);
        }
        app.db.set_setting("vparamDefaultsRev", &VP_DEFAULTS_REV.to_string());
        return;
    }
    upgrade_defaults(app);
}

/// Once per `VP_DEFAULTS_REV`: add built-in virtual parameters that are missing, and replace a built-in one
/// that nobody edited (identical to what an older version shipped, or only reading paths the new one reads).
/// Virtual parameters an admin wrote or changed are left alone.
pub fn upgrade_defaults(app: &App) {
    let rev: u32 = app.db.get_settings().get("vparamDefaultsRev").and_then(|v| v.parse().ok()).unwrap_or(1);
    if rev >= VP_DEFAULTS_REV {
        return;
    }
    let have: HashMap<String, Value> = app.db.list_rules("vparam").into_iter().collect();
    let legacy: HashMap<&str, VDef> = legacy_defaults_v1().into_iter().filter_map(|(n, v)| serde_json::from_value(v).ok().map(|d| (n, d))).collect();
    for (name, def) in default_vparams() {
        let new: VDef = serde_json::from_value(def.clone()).expect("default vparam");
        let replace = match have.get(name).and_then(|v| serde_json::from_value::<VDef>(v.clone()).ok()) {
            None => !have.contains_key(name),
            Some(old) => {
                let shipped = legacy.get(name).map(|l| *l == old).unwrap_or(false);
                let narrower = old.format.is_empty() && old.cases.is_empty() && old.read.iter().all(|p| new.read.contains(p)) && old.write.iter().all(|p| new.write.contains(p));
                old != new && (shipped || narrower)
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
        assert_eq!(convert("dbm", "-20.5").as_deref(), Some("-20.5"), "dBm passed through as reported");
        assert_eq!(convert("urlhost", "http://10.3.64.7:7547/tr069").as_deref(), Some("10.3.64.7"));
        assert_eq!(convert("urlhost", "http://0.0.0.0:7547/"), None);
        assert_eq!(convert("urlhost", "10.1.1.1").as_deref(), Some("10.1.1.1"));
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
        let legacy: HashMap<&str, Value> = legacy_defaults_v1().into_iter().collect();
        app.db.put_rule("vparam", "RXPower", &legacy["RXPower"]);
        app.db.put_rule("vparam", "pppoeUsername", &legacy["pppoeUsername"]);
        let mut edited = legacy["superAdmin"].clone();
        edited["read"] = json!(["X.Custom.Admin"]);
        app.db.put_rule("vparam", "superAdmin", &edited);
        app.db.delete_rule("vparam", "superPassword");
        app.db.put_rule("vparam", "getSSID", &vp("custom", &["X.Custom.SSID"], &[], &[]));
        app.db.delete_rule("vparam", "gettemp");
        app.db.set_setting("vparamDefaultsRev", "1");
        upgrade_defaults(&app);
        let all: HashMap<String, Value> = app.db.list_rules("vparam").into_iter().collect();
        assert_eq!(all["RXPower"]["format"], json!("dbm"), "untouched built-in upgraded");
        assert_eq!(all["getSSID"]["read"], json!(["X.Custom.SSID"]), "admin change kept");
        assert!(all.contains_key("gettemp"), "missing built-in added");
        assert_eq!(all["pppoeUsername"]["skipBridged"], json!(true), "v0.1.0 built-in upgraded");
        assert_eq!(all["superAdmin"]["read"], json!(["X.Custom.Admin"]), "edited built-in kept");
        assert!(all.contains_key("superPassword"));
        // every v0.1.0 built-in, also with the extra paths added on a live server (RXPower on Dion's ACS), is
        // covered by the new definition, so it gets upgraded
        let new: HashMap<&str, VDef> = default_vparams().into_iter().map(|(n, v)| (n, serde_json::from_value(v).unwrap())).collect();
        for (n, v) in legacy_defaults_v1() {
            let old: VDef = serde_json::from_value(v).unwrap();
            let missing: Vec<&String> = old.read.iter().filter(|p| !new[n].read.contains(p)).collect();
            let wmissing: Vec<&String> = old.write.iter().filter(|p| !new[n].write.contains(p)).collect();
            println!("{n}: read not in new {missing:?}, write not in new {wmissing:?}");
        }
        let mut dion: VDef = serde_json::from_value(legacy["RXPower"].clone()).unwrap();
        dion.read.push("InternetGatewayDevice.WANDevice.*.X_CT-COM_EponInterfaceConfig.RXPower".into());
        dion.read.push("InternetGatewayDevice.DeviceInfo.XponInterface.RXPower".into());
        assert!(dion.read.iter().all(|p| new["RXPower"].read.contains(p)), "Dion's edited RXPower upgradable");
        // runs once per revision
        app.db.delete_rule("vparam", "gettemp");
        upgrade_defaults(&app);
        assert!(!app.db.list_rules("vparam").iter().any(|(n, _)| n == "gettemp"), "not re-added on every start");
        // rev 3 -> 4: the rev-3 MAC / WiFi password definitions (no WCD-5 fallback, no minLen) get upgraded
        let cur: HashMap<&str, Value> = default_vparams().into_iter().collect();
        for n in ["pppoeMac", "displayMac", "MacAddress", "WlanPassword"] {
            let mut old = cur[n].clone();
            if n == "WlanPassword" {
                old.as_object_mut().unwrap().remove("minLen");
            } else {
                old["read"].as_array_mut().unwrap().pop();
            }
            app.db.put_rule("vparam", n, &old);
        }
        app.db.set_setting("vparamDefaultsRev", "3");
        upgrade_defaults(&app);
        let all: HashMap<String, Value> = app.db.list_rules("vparam").into_iter().collect();
        for n in ["pppoeMac", "displayMac", "MacAddress", "WlanPassword"] {
            assert_eq!(all[n], cur[n], "{n} upgraded from rev 3");
        }
    }

    /// Each built-in virtual parameter against the GenieACS script it replaces (db/virtualParameters/*.js).
    #[test]
    fn builtin_vparams_follow_genieacs_scripts() {
        let defs: HashMap<&str, VDef> = default_vparams().into_iter().map(|(n, v)| (n, serde_json::from_value(v).unwrap())).collect();
        let val = |name: &str, rows: &[(&str, &str)]| -> String {
            let r: Vec<(&str, Option<&str>, &str, i64)> = rows.iter().map(|(p, v)| (*p, Some(*v), "xsd:string", 0)).collect();
            vp_value(&defs[name], r.iter().copied()).map(|x| x.0).unwrap_or_else(|| "<none>".into())
        };
        const W: &str = "InternetGatewayDevice.WANDevice.1.WANConnectionDevice.";
        let k = |s: &str| format!("{W}{s}");
        // pppoeUsername: WCD 3,2,4,5 before 1; a bridged slot is skipped
        let (u1, u2, ct2, u3) = (k("1.WANPPPConnection.1.Username"), k("2.WANPPPConnection.1.Username"), k("2.WANPPPConnection.1.ConnectionType"), k("3.WANPPPConnection.1.Username"));
        assert_eq!(val("pppoeUsername", &[(&u1, "one"), (&u2, "two")]), "two");
        assert_eq!(val("pppoeUsername", &[(&u1, "one"), (&u2, "two"), (&ct2, "PPPoE_Bridged")]), "one");
        assert_eq!(val("pppoeUsername", &[(&u1, "one"), (&u3, "three")]), "three");
        assert_eq!(val("pppoeUsername", &[]), "", "GenieACS returns an empty string");
        // pppoeUsername2: WCD 1 first, generic service names skipped, serial last
        let info = "InternetGatewayDevice.X_CT-COM_UserInfo.UserName";
        assert_eq!(val("pppoeUsername2", &[(&u1, "one"), (&u2, "two")]), "one");
        assert_eq!(val("pppoeUsername2", &[(info, "admin"), ("DeviceID.SerialNumber", "ZTEG1")]), "ZTEG1");
        assert_eq!(val("pppoeUsername2", &[(info, "budi"), ("DeviceID.SerialNumber", "ZTEG1")]), "budi");
        // pppoeIP skips 0.0.0.0
        let ip1 = k("1.WANPPPConnection.1.ExternalIPAddress");
        let ip3 = k("3.WANPPPConnection.1.ExternalIPAddress");
        assert_eq!(val("pppoeIP", &[(&ip1, "0.0.0.0"), (&ip3, "10.9.9.9")]), "10.9.9.9");
        // IPTR069: ConnectionRequestURL host, else WAN IP, else the PPPoE IP
        let cr = "InternetGatewayDevice.ManagementServer.ConnectionRequestURL";
        let mg = k("2.WANIPConnection.1.ExternalIPAddress");
        assert_eq!(val("IPTR069", &[(cr, "http://10.50.1.2:7547/abc"), (&mg, "172.16.0.9")]), "10.50.1.2");
        assert_eq!(val("IPTR069", &[(cr, "http://0.0.0.0:7547/"), (&mg, "172.16.0.9")]), "172.16.0.9");
        assert_eq!(val("IPTR069", &[(cr, "http://127.0.0.1:7547/"), (&ip1, "10.1.1.1")]), "10.1.1.1");
        // pppoeMac / displayMac: zero MAC ignored, LAN MAC as display fallback
        let m1 = k("1.WANPPPConnection.1.MACAddress");
        let m2 = k("2.WANPPPConnection.1.MACAddress");
        let lan = "InternetGatewayDevice.LANDevice.1.LANHostConfigManagement.MACAddress";
        assert_eq!(val("pppoeMac", &[(&m2, "00:00:00:00:00:00"), (&m1, "aa:bb")]), "aa:bb");
        assert_eq!(val("displayMac", &[(&m1, "aa:bb"), (lan, "cc:dd")]), "cc:dd", "displayMac never reads WCD 1.1");
        assert_eq!(val("MacAddress", &[(&m1, "aa:bb"), (lan, "cc:dd")]), "cc:dd", "LAN MAC first");
        // PonMac: ZIONCOM reads the WAN MAC
        let cu = "InternetGatewayDevice.DeviceInfo.X_CU_SerialNumber";
        assert_eq!(val("PonMac", &[(cu, "11:22"), (&m1, "aa:bb")]), "11:22");
        assert_eq!(val("PonMac", &[(cu, "11:22"), (&m1, "aa:bb"), ("DeviceID.Manufacturer", "ZIONCOM")]), "aa:bb");
        // getSSID / activedevices: SSID 1 if set and enabled, else the enabled SSID with most clients
        let l = |s: &str| format!("InternetGatewayDevice.LANDevice.1.WLANConfiguration.{s}");
        let (s1, e1, a1, s2, a2, s5, a5) = (l("1.SSID"), l("1.Enable"), l("1.TotalAssociations"), l("2.SSID"), l("2.TotalAssociations"), l("5.SSID"), l("5.TotalAssociations"));
        let on = [(s1.as_str(), "A"), (e1.as_str(), "1"), (a1.as_str(), "2"), (s5.as_str(), "E"), (a5.as_str(), "7")];
        assert_eq!(val("getSSID", &on), "A");
        assert_eq!(val("activedevices", &on), "2");
        let off = [(s1.as_str(), "A"), (e1.as_str(), "false"), (a1.as_str(), "2"), (s2.as_str(), "B"), (a2.as_str(), "3"), (s5.as_str(), "E"), (a5.as_str(), "7")];
        assert_eq!(val("getSSID", &off), "E");
        assert_eq!(val("activedevices", &off), "7");
        assert_eq!(val("activedevices", &[]), "0");
        assert_eq!(val("SSID", &[]), "Unknown");
        // WlanPassword: placeholders are not passwords; CT-COM field as last resort
        let kp = l("1.KeyPassphrase");
        let ct = l("1.X_CT-COM_WPSKeyWord");
        assert_eq!(val("WlanPassword", &[(&kp, "(write-only)"), (&ct, "rahasia1")]), "rahasia1");
        // HSAirPo XPW300: passphrase hidden (empty), WPS keyword "128" is not a WPA password (8..63 chars)
        assert_eq!(val("WlanPassword", &[(&kp, ""), (&ct, "128")]), "");
        // ... and its PPPoE WAN sits in WCD 5: MACs still found after the script's slots
        let m5 = "InternetGatewayDevice.WANDevice.1.WANConnectionDevice.5.WANPPPConnection.1.MACAddress";
        let ip2 = "InternetGatewayDevice.WANDevice.1.WANConnectionDevice.2.WANIPConnection.1.MACAddress";
        for n in ["pppoeMac", "displayMac", "MacAddress"] {
            assert_eq!(val(n, &[(m5, "64:E0:AB:88:15:D7"), (ip2, "64:E0:AB:88:15:D6")]), "64:E0:AB:88:15:D7", "{n}");
        }
        // RXPower / gettemp / getponmode defaults and special cases
        assert_eq!(val("RXPower", &[]), "N/A");
        assert_eq!(val("gettemp", &[]), "N/A");
        assert_eq!(val("getponmode", &[]), "Ethernet");
        let at = "InternetGatewayDevice.WANDevice.1.WANCommonInterfaceConfig.WANAccessType";
        assert_eq!(val("getponmode", &[(at, "Ethernet"), ("DeviceID.Manufacturer", "Raisecom")]), "GPON");
        // getSerialNumber: hex vendor id decoded, kept as is on EPON
        assert_eq!(val("getSerialNumber", &[("DeviceID.SerialNumber", "48575443DF6A2308")]), "HWTCDF6A2308");
        assert_eq!(val("getSerialNumber", &[("DeviceID.SerialNumber", "48575443DF6A2308"), (at, "EPON")]), "48575443DF6A2308");
        // web accounts
        assert_eq!(val("superAdmin", &[("InternetGatewayDevice.User.1.Username", "telecomadmin")]), "telecomadmin");
        assert_eq!(val("superPassword", &[("InternetGatewayDevice.DeviceInfo.X_FH_Account.X_FH_WebUserInfo.WebSuperPassword", "fh")]), "fh");
        assert_eq!(val("userAdmin", &[("InternetGatewayDevice.UserInterface.X_HW_WebUserInfo.1.UserName", "root")]), "root");
        assert!(defs["superAdmin"].write.iter().any(|w| w.ends_with("X_CU_Function.ServiceMgt.LocalAdminName")));
        assert!(defs["WlanPassword"].write.iter().any(|w| w.ends_with("PreSharedKey.1.PreSharedKey")));
        assert!(defs["getpppuptime"].read.iter().all(|r| r.starts_with(WCD)));
    }


    /// cargo test --release --lib -- --ignored --nocapture bench_nbi_vparams
    #[test]
    #[ignore]
    fn bench_nbi_vparams() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = crate::Config::default();
        cfg.db_path = dir.path().join("t.db").display().to_string();
        let app = crate::app::App::new(cfg).unwrap();
        let n: usize = std::env::var("BENCH_DEVICES").ok().and_then(|v| v.parse().ok()).unwrap_or(1000);
        for i in 0..n {
            let sim = crate::sim::SimCpe::new(i, "BENCH", "http://127.0.0.1:1/cr", "http://127.0.0.1:1/");
            let id = format!("00259E-EG8145V5-BENCH{i:06}");
            app.db
                .inform_device(&crate::db::InformInfo { id: &id, oui: "00259E", product_class: "EG8145V5", serial: &format!("BENCH{i:06}"), manufacturer: "Huawei", ip: "", root: "InternetGatewayDevice.", boot: false, bootstrap: false, now: 1 })
                .unwrap();
            let mut vals: Vec<(String, String, String)> = sim.params.iter().map(|(k, v)| (k.clone(), v.0.clone(), v.1.clone())).collect();
            // a real ONT: ~800 parameters (hosts, WiFi slots, WAN slots, vendor objects)
            for h in 1..=30 {
                for f in ["HostName", "IPAddress", "MACAddress", "Active", "InterfaceType", "AddressSource", "LeaseTimeRemaining", "Layer2Interface"] {
                    vals.push((format!("InternetGatewayDevice.LANDevice.1.Hosts.Host.{h}.{f}"), "x".into(), "xsd:string".into()));
                }
            }
            for s in 1..=8 {
                for f in 0..40 {
                    vals.push((format!("InternetGatewayDevice.LANDevice.1.WLANConfiguration.{s}.X_Field{f}"), "x".into(), "xsd:string".into()));
                }
            }
            for c in 1..=4 {
                for f in 0..40 {
                    vals.push((format!("InternetGatewayDevice.WANDevice.1.WANConnectionDevice.{c}.WANIPConnection.1.X_Field{f}"), "x".into(), "xsd:string".into()));
                }
            }
            for f in 0..60 {
                vals.push((format!("InternetGatewayDevice.X_HW_Security.X_Field{f}"), "x".into(), "xsd:string".into()));
                vals.push((format!("InternetGatewayDevice.DeviceInfo.X_Field{f}"), "x".into(), "xsd:string".into()));
            }
            app.db.upsert_values(&id, &vals, 1);
        }
        let rows = app.db.get_params("00259E-EG8145V5-BENCH000000").len();
        let t = std::time::Instant::now();
        let (total, docs) = crate::nbi::search_devices(&app, &json!({}), Some(&["_id".to_string(), "VirtualParameters".to_string()]), None, 0, None);
        let all_ms = t.elapsed().as_millis();
        assert_eq!(total, n);
        assert!(docs[0]["VirtualParameters"]["pppoeUsername"]["_value"].is_string());
        let t = std::time::Instant::now();
        let (hit, _) = crate::nbi::search_devices(&app, &json!({"VirtualParameters.pppoeUsername": "pel0500@isp"}), Some(&["_id".to_string(), "VirtualParameters.RXPower".to_string()]), None, 0, None);
        let search_ms = t.elapsed().as_millis();
        assert_eq!(hit, 1);
        let t = std::time::Instant::now();
        let id = "00259E-EG8145V5-BENCH000500";
        let (one, _) = crate::nbi::search_devices(&app, &json!({"_id": id}), Some(&["_id".to_string(), "VirtualParameters".to_string()]), None, 0, None);
        let one_ms = t.elapsed().as_micros();
        let defs = vparams(&app);
        let devs = app.db.list_devices();
        let t = std::time::Instant::now();
        let pats = read_patterns(&defs).unwrap();
        let mut nrows = 0;
        for d in &devs {
            nrows += app.db.get_params_matching(&d.id, &pats).len();
        }
        let load_ms = t.elapsed().as_millis();
        let t = std::time::Instant::now();
        for d in &devs {
            vp_rows_for(&app, &defs, d);
        }
        println!("baca baris VP {load_ms} ms ({nrows} baris), baca+hitung {} ms, {} pola", t.elapsed().as_millis(), pats.len());
        assert_eq!(one, 1);
        println!("{n} perangkat ({rows} param/perangkat): semua VP {all_ms} ms, cari pppoeUsername {search_ms} ms, satu perangkat {one_ms} us");
    }


    #[test]
    fn vendor_presets_ship_disabled_and_send_only_changes() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = crate::Config::default();
        cfg.db_path = dir.path().join("t.db").display().to_string();
        let app = crate::app::App::new(cfg).unwrap();
        let id = "00259E-EG8145V5-X1";
        app.db
            .inform_device(&crate::db::InformInfo { id, oui: "00259E", product_class: "EG8145V5", serial: "X1", manufacturer: "Huawei", ip: "", root: "InternetGatewayDevice.", boot: false, bootstrap: false, now: 1 })
            .unwrap();
        let hw = "InternetGatewayDevice.X_HW_Security.AclServices.";
        let rows: Vec<(String, String, String)> = [("HTTPWanEnable", "false"), ("SSHWanEnable", "true"), ("TELNETWanEnable", "false")].iter().map(|(k, v)| (format!("{hw}{k}"), v.to_string(), "xsd:boolean".into())).collect();
        app.db.upsert_values(id, &rows, 1);
        let ev = ["2 PERIODIC".to_string()];
        assert!(presets(&app).iter().any(|(n, p)| n == "vendor-huawei-remote" && !p.enabled), "seeded, disabled");
        assert!(preset_steps(&app, id, &ev).is_empty(), "disabled presets do nothing");
        let mut p = app.db.list_rules("preset").into_iter().find(|(n, _)| n == "vendor-huawei-remote").unwrap().1;
        p["enabled"] = json!(true);
        app.db.put_rule("preset", "vendor-huawei-remote", &p);
        let steps = preset_steps(&app, id, &ev);
        match &steps[0].rpc {
            Rpc::Spv(v) => assert_eq!(v.iter().map(|x| x.0.rsplit('.').next().unwrap()).collect::<Vec<_>>(), vec!["HTTPWanEnable", "TELNETWanEnable"]),
            r => panic!("{r:?}"),
        }
        // a ZTE without the Huawei parameters: nothing
        let z = "D0608C-F670L-Z1";
        app.db
            .inform_device(&crate::db::InformInfo { id: z, oui: "D0608C", product_class: "F670L", serial: "Z1", manufacturer: "ZTE", ip: "", root: "InternetGatewayDevice.", boot: false, bootstrap: false, now: 1 })
            .unwrap();
        assert!(preset_steps(&app, z, &ev).is_empty());
        // deleting a built-in preset sticks across restarts
        app.db.delete_rule("preset", "vendor-zte-remote");
        seed_presets(&app);
        assert!(!presets(&app).iter().any(|(n, _)| n == "vendor-zte-remote"));
    }

    #[test]
    fn preset_values_are_not_resent_or_retried_every_inform() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = crate::Config::default();
        cfg.db_path = dir.path().join("t.db").display().to_string();
        let app = crate::app::App::new(cfg).unwrap();
        let id = "1C25E1-MQ220-CIOT1";
        app.db
            .inform_device(&crate::db::InformInfo { id, oui: "1C25E1", product_class: "MQ220", serial: "CIOT1", manufacturer: "CIOT", ip: "", root: "InternetGatewayDevice.", boot: false, bootstrap: false, now: 1 })
            .unwrap();
        let a = "InternetGatewayDevice.X_Test.A";
        let b = "InternetGatewayDevice.X_Test.B";
        app.db.upsert_values(id, &[(a.into(), "old".into(), "xsd:string".into()), (b.into(), "".into(), "xsd:string".into())], 1);
        let preset = |va: &str| json!({"description": "t", "enabled": true, "weight": 0, "precondition": {}, "events": [], "actions": [
            {"type": "value", "name": a, "value": va, "valueType": "xsd:string"},
            {"type": "value", "name": b, "value": "secret", "valueType": "xsd:string"}]});
        app.db.put_rule("preset", "t", &preset("new"));
        let names = |steps: &[Step]| -> Vec<String> {
            steps.iter().flat_map(|s| match &s.rpc { Rpc::Spv(v) => v.iter().map(|x| x.0.clone()).collect(), _ => vec![] }).collect()
        };
        let per = ["2 PERIODIC".to_string()];
        let vc = ["4 VALUE CHANGE".to_string()];
        assert_eq!(names(&preset_steps(&app, id, &per)), vec![a.to_string(), b.to_string()], "first inform sends both");
        // B reads back masked (empty) and A was rejected by the CPE: neither is sent again at the next informs
        preset_rejected(&app, id, a, "new");
        assert!(preset_steps(&app, id, &vc).is_empty(), "no resend / retry storm");
        assert!(preset_steps(&app, id, &per).is_empty());
        // a new value from the admin goes out at once
        app.db.put_rule("preset", "t", &preset("newer"));
        assert_eq!(names(&preset_steps(&app, id, &per)), vec![a.to_string()]);
        // a reboot clears the memory: everything that still differs is sent again
        assert_eq!(names(&preset_steps(&app, id, &["1 BOOT".to_string()])), vec![a.to_string(), b.to_string()]);
        // a virtual parameter is only written to the names this CPE has
        let sp = "InternetGatewayDevice.DeviceInfo.X_CT-COM_TeleComAccount.Password";
        app.db.upsert_values(id, &[(sp.into(), "".into(), "xsd:string".into())], 1);
        app.db.put_rule("preset", "t", &json!({"description": "t", "enabled": true, "weight": 0, "precondition": {}, "events": [], "actions": [
            {"type": "value", "name": "VirtualParameters.superPassword", "value": "S3cret", "valueType": "xsd:string"},
            {"type": "value", "name": "VirtualParameters.userAdmin", "value": "user", "valueType": "xsd:string"}]}));
        assert_eq!(names(&preset_steps(&app, id, &["1 BOOT".to_string()])), vec![sp.to_string()], "no userAdmin names on this CPE: nothing sent for it");
    }

}

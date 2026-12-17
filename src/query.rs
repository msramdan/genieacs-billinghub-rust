//! MongoDB-style query evaluation and GenieACS-shaped device documents for the NBI.

use crate::db::{DeviceRow, ParamRow};
use crate::util::{iso, parse_iso};
use serde_json::{json, Map, Value};
use std::cmp::Ordering;
use std::collections::HashMap;

pub type ParamMap = HashMap<(String, String), ParamRow>;

/// Parameter paths referenced by a query (meta keys starting with `_` excluded).
pub fn referenced_paths(q: &Value, out: &mut Vec<String>) {
    if let Value::Object(m) = q {
        for (k, v) in m {
            match k.as_str() {
                "$and" | "$or" | "$nor" => {
                    if let Value::Array(a) = v {
                        for x in a {
                            referenced_paths(x, out);
                        }
                    }
                }
                k if k.starts_with('_') || k.starts_with('$') => {}
                k => out.push(k.strip_suffix("._value").unwrap_or(k).to_string()),
            }
        }
    }
}

#[derive(Debug)]
enum Field {
    Str(String),
    Num(f64),
    Date(i64),
    Tags(Vec<String>),
    Missing,
}

fn meta_date(ms: i64) -> Field {
    if ms > 0 {
        Field::Date(ms)
    } else {
        Field::Missing
    }
}

fn field(dev: &DeviceRow, params: &ParamMap, key: &str) -> Field {
    match key {
        "_id" => Field::Str(dev.id.clone()),
        "_lastInform" => meta_date(dev.last_inform),
        "_registered" => meta_date(dev.registered),
        "_lastBoot" => meta_date(dev.last_boot),
        "_lastBootstrap" => meta_date(dev.last_bootstrap),
        "_tags" => Field::Tags(dev.tags.clone()),
        "_ip" => if dev.ip.is_empty() { Field::Missing } else { Field::Str(dev.ip.clone()) },
        "_deviceId._SerialNumber" => Field::Str(dev.serial.clone()),
        "_deviceId._OUI" => Field::Str(dev.oui.clone()),
        "_deviceId._ProductClass" => Field::Str(dev.product_class.clone()),
        "_deviceId._Manufacturer" => Field::Str(dev.manufacturer.clone()),
        k => {
            let path = k.strip_suffix("._value").unwrap_or(k);
            match params.get(&(dev.id.clone(), path.to_string())) {
                Some(p) => match &p.value {
                    None => Field::Missing,
                    Some(v) => {
                        let t = p.typ.as_str();
                        if t.ends_with("int") || t.ends_with("Int") || t.ends_with("long") || t.ends_with("Long") {
                            v.parse::<f64>().map(Field::Num).unwrap_or_else(|_| Field::Str(v.clone()))
                        } else if t.ends_with("dateTime") {
                            parse_iso(v).map(Field::Date).unwrap_or_else(|| Field::Str(v.clone()))
                        } else {
                            Field::Str(v.clone())
                        }
                    }
                },
                None => Field::Missing,
            }
        }
    }
}

fn qdate(v: &Value) -> Option<i64> {
    match v {
        Value::String(s) => parse_iso(s).or_else(|| s.parse::<i64>().ok()),
        Value::Number(n) => n.as_i64(),
        Value::Object(m) => m.get("$date").and_then(qdate),
        _ => None,
    }
}

fn truthy(s: &str) -> Option<bool> {
    match s.to_ascii_lowercase().as_str() {
        "true" | "1" => Some(true),
        "false" | "0" => Some(false),
        _ => None,
    }
}

fn cmp(f: &Field, q: &Value) -> Option<Ordering> {
    match f {
        Field::Missing | Field::Tags(_) => None,
        Field::Date(ms) => qdate(q).map(|d| ms.cmp(&d)),
        Field::Num(n) => match q {
            Value::Number(x) => n.partial_cmp(&x.as_f64()?),
            Value::String(s) => n.partial_cmp(&s.parse::<f64>().ok()?),
            _ => None,
        },
        Field::Str(s) => match q {
            Value::String(x) => Some(s.as_str().cmp(x.as_str())),
            Value::Number(x) => s.parse::<f64>().ok()?.partial_cmp(&x.as_f64()?),
            Value::Bool(b) => truthy(s).map(|v| v.cmp(b)),
            _ => None,
        },
    }
}

fn eq(f: &Field, q: &Value) -> bool {
    match (f, q) {
        (Field::Missing, Value::Null) => true,
        (Field::Tags(t), Value::String(s)) => t.iter().any(|x| x == s),
        _ => cmp(f, q) == Some(Ordering::Equal),
    }
}

fn regex_match(f: &Field, pattern: &str, opts: &str) -> bool {
    let pat = if opts.contains('i') { format!("(?i){pattern}") } else { pattern.to_string() };
    let Ok(re) = regex::Regex::new(&pat) else { return false };
    match f {
        Field::Str(s) => re.is_match(s),
        Field::Num(n) => re.is_match(&n.to_string()),
        // MongoDB matches an array when any element matches
        Field::Tags(t) => t.iter().any(|x| re.is_match(x)),
        _ => false,
    }
}

/// Order of two devices for a NBI `sort` ({"_lastInform": -1, "_id": 1}, ...): keys in order, missing first.
pub fn sort_cmp(sort: &[(String, Value)], a: &DeviceRow, b: &DeviceRow, params: &ParamMap) -> Ordering {
    for (k, dir) in sort {
        let (fa, fb) = (field(a, params, k), field(b, params, k));
        let o = match (&fa, &fb) {
            (Field::Missing, Field::Missing) => Ordering::Equal,
            (Field::Missing, _) => Ordering::Less,
            (_, Field::Missing) => Ordering::Greater,
            (Field::Num(x), Field::Num(y)) => x.partial_cmp(y).unwrap_or(Ordering::Equal),
            (Field::Date(x), Field::Date(y)) => x.cmp(y),
            (Field::Str(x), Field::Str(y)) => x.cmp(y),
            (Field::Tags(x), Field::Tags(y)) => x.cmp(y),
            _ => Ordering::Equal,
        };
        let o = if dir.as_i64().unwrap_or(1) < 0 { o.reverse() } else { o };
        if o != Ordering::Equal {
            return o;
        }
    }
    Ordering::Equal
}

fn eval_ops(f: &Field, ops: &Map<String, Value>) -> bool {
    let opts = ops.get("$options").and_then(|v| v.as_str()).unwrap_or("");
    ops.iter().all(|(op, v)| match op.as_str() {
        "$eq" => eq(f, v),
        "$ne" => !eq(f, v),
        "$gt" => cmp(f, v) == Some(Ordering::Greater),
        "$gte" => matches!(cmp(f, v), Some(Ordering::Greater | Ordering::Equal)),
        "$lt" => cmp(f, v) == Some(Ordering::Less),
        "$lte" => matches!(cmp(f, v), Some(Ordering::Less | Ordering::Equal)),
        "$in" => v.as_array().map(|a| a.iter().any(|x| eq(f, x))).unwrap_or(false),
        "$nin" => v.as_array().map(|a| !a.iter().any(|x| eq(f, x))).unwrap_or(true),
        "$exists" => v.as_bool().unwrap_or(true) != matches!(f, Field::Missing),
        "$regex" => v.as_str().map(|p| regex_match(f, p, opts)).unwrap_or(false),
        "$options" => true,
        "$not" => match v {
            Value::Object(m) => !eval_ops(f, m),
            _ => true,
        },
        _ => false,
    })
}

pub fn eval(q: &Value, dev: &DeviceRow, params: &ParamMap) -> bool {
    let Value::Object(m) = q else { return true };
    m.iter().all(|(k, v)| match k.as_str() {
        "$and" => v.as_array().map(|a| a.iter().all(|x| eval(x, dev, params))).unwrap_or(true),
        "$or" => v.as_array().map(|a| a.iter().any(|x| eval(x, dev, params))).unwrap_or(true),
        "$nor" => v.as_array().map(|a| !a.iter().any(|x| eval(x, dev, params))).unwrap_or(true),
        key => {
            let f = field(dev, params, key);
            match v {
                Value::Object(ops) if ops.keys().any(|k| k.starts_with('$')) => eval_ops(&f, ops),
                other => eq(&f, other),
            }
        }
    })
}

/// Typed JSON value for a stored parameter (GenieACS returns booleans and numbers typed).
fn typed(p: &ParamRow) -> Value {
    let Some(v) = &p.value else { return Value::Null };
    let t = p.typ.as_str();
    if t.ends_with("boolean") {
        return truthy(v).map(Value::Bool).unwrap_or_else(|| json!(v));
    }
    if t.ends_with("int") || t.ends_with("Int") || t.ends_with("long") || t.ends_with("Long") {
        if let Ok(n) = v.parse::<i64>() {
            return json!(n);
        }
    }
    json!(v)
}

fn wanted(path: &str, proj: &[String]) -> bool {
    proj.iter().any(|p| {
        let p = p.strip_suffix("._value").unwrap_or(p);
        path == p
            || path.trim_end_matches('.') == p.trim_end_matches('.')
            || path.starts_with(&format!("{}.", p.trim_end_matches('.')))
    })
}

/// Build a GenieACS-style device document.
pub fn device_doc(dev: &DeviceRow, params: &[ParamRow], projection: Option<&[String]>) -> Value {
    let mut doc = Map::new();
    doc.insert("_id".into(), json!(dev.id));
    let want_meta = |k: &str| projection.map(|p| p.iter().any(|x| x == k || x.starts_with(&format!("{k}.")))).unwrap_or(true);
    if want_meta("_deviceId") {
        doc.insert(
            "_deviceId".into(),
            json!({"_Manufacturer": dev.manufacturer, "_OUI": dev.oui, "_ProductClass": dev.product_class, "_SerialNumber": dev.serial}),
        );
    }
    for (k, ms) in [
        ("_lastInform", dev.last_inform),
        ("_registered", dev.registered),
        ("_lastBoot", dev.last_boot),
        ("_lastBootstrap", dev.last_bootstrap),
    ] {
        if ms > 0 && want_meta(k) {
            doc.insert(k.into(), json!(iso(ms)));
        }
    }
    if !dev.tags.is_empty() && want_meta("_tags") {
        doc.insert("_tags".into(), json!(dev.tags));
    }
    if !dev.ip.is_empty() && want_meta("_ip") {
        doc.insert("_ip".into(), json!(dev.ip));
    }
    for p in params {
        if let Some(proj) = projection {
            if !wanted(&p.path, proj) {
                continue;
            }
        }
        let segs: Vec<&str> = p.path.split('.').filter(|s| !s.is_empty()).collect();
        if segs.is_empty() {
            continue;
        }
        let mut node = &mut doc;
        for s in &segs {
            let entry = node.entry(s.to_string()).or_insert_with(|| Value::Object(Map::new()));
            if !entry.is_object() {
                *entry = Value::Object(Map::new());
            }
            node = entry.as_object_mut().unwrap();
        }
        if p.object {
            node.insert("_object".into(), json!(true));
        } else {
            node.insert("_object".into(), json!(false));
            node.insert("_value".into(), typed(p));
            node.insert("_type".into(), json!(p.typ));
            if p.ts > 0 {
                node.insert("_timestamp".into(), json!(iso(p.ts)));
            }
        }
        if let Some(w) = p.writable {
            node.insert("_writable".into(), json!(w));
        }
    }
    Value::Object(doc)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dev() -> DeviceRow {
        DeviceRow {
            id: "00259E-EG8145V5-ABC".into(),
            serial: "ABC".into(),
            oui: "00259E".into(),
            product_class: "EG8145V5".into(),
            last_inform: 1_000_000,
            tags: vec!["olt1".into()],
            ..Default::default()
        }
    }

    fn params() -> ParamMap {
        let mut m = HashMap::new();
        let mk = |p: &str, v: &str, t: &str| ParamRow {
            path: p.into(),
            value: Some(v.into()),
            typ: t.into(),
            writable: Some(true),
            object: false,
            ts: 1,
        };
        for p in [
            mk("IGD.WAN.Username", "budi@isp", "xsd:string"),
            mk("IGD.DeviceInfo.UpTime", "3600", "xsd:unsignedInt"),
        ] {
            m.insert(("00259E-EG8145V5-ABC".into(), p.path.clone()), p);
        }
        m
    }

    #[test]
    fn query_operators() {
        let (d, p) = (dev(), params());
        assert!(eval(&json!({"_deviceId._SerialNumber": "ABC"}), &d, &p));
        assert!(eval(&json!({"IGD.WAN.Username": "budi@isp"}), &d, &p));
        assert!(eval(&json!({"IGD.WAN.Username._value": {"$regex": "^BUDI", "$options": "i"}}), &d, &p));
        assert!(eval(&json!({"IGD.DeviceInfo.UpTime": {"$gt": 100}}), &d, &p));
        assert!(!eval(&json!({"IGD.DeviceInfo.UpTime": {"$lt": 100}}), &d, &p));
        assert!(eval(&json!({"_tags": "olt1"}), &d, &p));
        assert!(eval(&json!({"_lastInform": {"$lt": "2030-01-01T00:00:00Z"}}), &d, &p));
        assert!(eval(&json!({"$or": [{"_id": "x"}, {"_id": "00259E-EG8145V5-ABC"}]}), &d, &p));
        assert!(eval(&json!({"Missing.Param": {"$exists": false}}), &d, &p));
    }

    #[test]
    fn doc_shape() {
        let d = dev();
        let ps: Vec<ParamRow> = params().into_values().collect();
        let doc = device_doc(&d, &ps, Some(&["IGD.DeviceInfo".to_string()]));
        assert_eq!(doc["IGD"]["DeviceInfo"]["UpTime"]["_value"], json!(3600));
        assert!(doc["IGD"].get("WAN").is_none());
        assert_eq!(doc["_id"], json!("00259E-EG8145V5-ABC"));
    }
}

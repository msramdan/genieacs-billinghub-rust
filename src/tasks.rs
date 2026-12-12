//! Task model (GenieACS NBI compatible) -> CWMP steps, and task creation with connection request.

use crate::app::App;
use crate::cr;
use crate::cwmp::{Purpose, Rpc, Step};
use crate::db::{DeviceRow, TaskRow};
use anyhow::{anyhow, bail};
use axum::http::StatusCode;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const TASK_NAMES: &[&str] = &[
    "getParameterValues",
    "setParameterValues",
    "refreshObject",
    "addObject",
    "deleteObject",
    "reboot",
    "factoryReset",
    "download",
];

fn json_to_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn infer_type(v: &Value) -> &'static str {
    match v {
        Value::Bool(_) => "xsd:boolean",
        Value::Number(n) if n.is_u64() => "xsd:unsignedInt",
        Value::Number(n) if n.is_i64() => "xsd:int",
        _ => "xsd:string",
    }
}

/// [[name, value, type?], ...] -> (name, value, type). Unknown types fall back to the stored
/// parameter type, then to a type inferred from the JSON value.
fn parse_values(app: &App, device_id: &str, v: Option<&Value>, prefix: &str) -> anyhow::Result<Vec<(String, String, String)>> {
    let arr = v.and_then(|v| v.as_array()).ok_or_else(|| anyhow!("parameterValues must be an array"))?;
    let mut out = Vec::new();
    for item in arr {
        let a = item.as_array().ok_or_else(|| anyhow!("each parameterValues item must be [name, value, type?]"))?;
        let name = a.first().and_then(|x| x.as_str()).ok_or_else(|| anyhow!("parameter name missing"))?;
        let value = a.get(1).cloned().unwrap_or(Value::Null);
        let full = format!("{prefix}{name}");
        let typ = match a.get(2).and_then(|x| x.as_str()) {
            Some(t) if t.contains(':') => t.to_string(),
            Some(t) if !t.is_empty() => format!("xsd:{t}"),
            _ => app
                .db
                .get_param(device_id, &full)
                .map(|p| p.typ)
                .filter(|t| t.starts_with("xsd:"))
                .unwrap_or_else(|| infer_type(&value).to_string()),
        };
        out.push((name.to_string(), json_to_string(&value), typ));
    }
    if out.is_empty() {
        bail!("parameterValues is empty");
    }
    Ok(out)
}

fn obj_path(p: &Value) -> anyhow::Result<String> {
    let mut o = p
        .get("objectName")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("objectName required"))?
        .to_string();
    if !o.ends_with('.') {
        o.push('.');
    }
    Ok(o)
}

/// Replace VirtualParameters.x names by the concrete parameters behind them.
fn expand_virtual(app: &App, device_id: &str, names: Vec<String>) -> Vec<String> {
    let (vp, mut real): (Vec<String>, Vec<String>) = names.into_iter().partition(|n| n.starts_with("VirtualParameters"));
    if !vp.is_empty() {
        let wanted: Vec<String> = vp
            .iter()
            .map(|n| n.trim_start_matches("VirtualParameters").trim_matches('.').to_string())
            .filter(|n| !n.is_empty())
            .collect();
        real.extend(crate::rules::expand_get(app, device_id, &wanted));
    }
    real.sort();
    real.dedup();
    real
}

pub fn to_steps(app: &App, root: &str, t: &TaskRow) -> anyhow::Result<Vec<Step>> {
    let p = &t.payload;
    let mk = |rpc: Rpc| Step { rpc, task_id: Some(t.id), last: false, purpose: Purpose::Task, follow: None, nested: None };
    let mut steps: Vec<Step> = match t.name.as_str() {
        "getParameterValues" => {
            let names: Vec<String> = p
                .get("parameterNames")
                .and_then(|v| v.as_array())
                .ok_or_else(|| anyhow!("parameterNames must be an array"))?
                .iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect();
            if names.is_empty() {
                bail!("parameterNames is empty");
            }
            let names = expand_virtual(app, &t.device_id, names);
            if names.is_empty() {
                bail!("no concrete parameters for the requested virtual parameters (refresh the device first)");
            }
            names.chunks(app.cfg.gpv_chunk.max(1)).map(|c| mk(Rpc::Gpv(c.to_vec()))).collect()
        }
        "refreshObject" => {
            let o = p.get("objectName").and_then(|v| v.as_str()).unwrap_or("");
            if o.is_empty() {
                vec![mk(Rpc::Gpn { path: root.to_string(), next_level: false })]
            } else if o.starts_with("VirtualParameters") {
                let vp = o.trim_start_matches("VirtualParameters").trim_matches('.');
                let names = crate::rules::expand_get(app, &t.device_id, &if vp.is_empty() { vec![] } else { vec![vp.to_string()] });
                if names.is_empty() {
                    bail!("no concrete parameters behind {o}");
                }
                names.chunks(app.cfg.gpv_chunk.max(1)).map(|c| mk(Rpc::Gpv(c.to_vec()))).collect()
            } else if app.db.get_param(&t.device_id, o).map(|x| !x.object).unwrap_or(false) {
                vec![mk(Rpc::Gpv(vec![o.to_string()]))]
            } else {
                let mut path = o.to_string();
                if !path.ends_with('.') {
                    path.push('.');
                }
                vec![mk(Rpc::Gpn { path, next_level: false })]
            }
        }
        "setParameterValues" => {
            let mut vals = Vec::new();
            for (n, v, ty) in parse_values(app, &t.device_id, p.get("parameterValues"), "")? {
                match n.strip_prefix(crate::rules::VP_ROOT) {
                    Some(vp) => vals.extend(crate::rules::expand_set(app, &t.device_id, vp, &v, &ty)?),
                    None => vals.push((n, v, ty)),
                }
            }
            vec![mk(Rpc::Spv(vals))]
        }
        "addObject" => {
            let o = obj_path(p)?;
            let follow = match p.get("parameterValues") {
                Some(v) if v.as_array().map(|a| !a.is_empty()).unwrap_or(false) => {
                    Some(parse_values(app, &t.device_id, Some(v), &o)?)
                }
                _ => None,
            };
            let mut s = mk(Rpc::Add(o));
            s.follow = follow;
            // {"then": {"objectName": "WANPPPConnection", "parameterValues": [...]}} adds a child
            // object inside the new instance (e.g. a complete new WAN in one task)
            if let Some(then) = p.get("then") {
                let child = then.get("objectName").and_then(|v| v.as_str()).filter(|c| !c.is_empty()).ok_or_else(|| anyhow!("then.objectName required"))?;
                let vals = match then.get("parameterValues") {
                    Some(v) if v.as_array().map(|a| !a.is_empty()).unwrap_or(false) => {
                        // prefix that matches no stored path: types come from the explicit type or the JSON value
                        Some(parse_values(app, &t.device_id, Some(v), "\u{0}")?)
                    }
                    _ => None,
                };
                s.nested = Some((child.to_string(), vals));
            }
            vec![s]
        }
        "deleteObject" => vec![mk(Rpc::Del(obj_path(p)?))],
        "reboot" => vec![mk(Rpc::Reboot)],
        "factoryReset" => vec![mk(Rpc::FactoryReset)],
        "download" => {
            let file = p
                .get("file")
                .or_else(|| p.get("fileName"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let url = match p.get("url").and_then(|v| v.as_str()) {
                Some(u) => u.to_string(),
                None if !file.is_empty() && !app.cfg.fs_url.is_empty() => {
                    format!("{}/{}", app.cfg.fs_url.trim_end_matches('/'), crate::util::encode_component(file))
                }
                None => bail!("download needs `url`, or `file` plus fs_url in config"),
            };
            let size = if file.is_empty() {
                0
            } else {
                std::fs::metadata(std::path::Path::new(&app.cfg.files_dir).join(file)).map(|m| m.len()).unwrap_or(0)
            };
            vec![mk(Rpc::Download {
                file_type: p
                    .get("fileType")
                    .and_then(|v| v.as_str())
                    .map(String::from)
                    .or_else(|| {
                        app.db.list_files().into_iter().find(|f| f.0 == file).map(|f| f.2).filter(|t| !t.is_empty())
                    })
                    .unwrap_or_else(|| "1 Firmware Upgrade Image".into()),
                url,
                size,
                target: p.get("targetFileName").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            })]
        }
        other => bail!("unsupported task name `{other}`"),
    };
    if let Some(l) = steps.last_mut() {
        l.last = true;
    }
    Ok(steps)
}

/// Credentials used to summon a device: the provisioned ones from config, else whatever the
/// CPE reported for ConnectionRequestUsername/Password.
pub fn cr_credentials(app: &App, dev: &DeviceRow) -> (String, String) {
    let st = app.settings();
    if !st.cr_username.is_empty() {
        return (st.cr_username, st.cr_password);
    }
    let ms = format!("{}ManagementServer.", dev.root);
    let g = |k: &str| app.db.get_param(&dev.id, &format!("{ms}{k}")).and_then(|p| p.value).unwrap_or_default();
    (g("ConnectionRequestUsername"), g("ConnectionRequestPassword"))
}

/// Send a connection request to a device. Ok(()) when the CPE accepted it.
pub async fn summon(app: &Arc<App>, dev: &DeviceRow) -> Result<(), String> {
    let url = app
        .db
        .get_param(&dev.id, &format!("{}ManagementServer.ConnectionRequestURL", dev.root))
        .and_then(|p| p.value)
        .unwrap_or_default();
    let (u, p) = cr_credentials(app, dev);
    cr::connection_request(&app.http, &url, &u, &p, app.cfg.cr_timeout_ms)
        .await
        .map(|_| ())
        .map_err(|e| e.to_string())
}

pub fn task_json(t: &TaskRow) -> Value {
    json!({
        "_id": t.id.to_string(),
        "device": t.device_id,
        "name": t.name,
        "status": t.status,
        "timestamp": crate::util::iso(t.created),
        "updated": crate::util::iso(t.updated),
        "fault": t.fault,
        "payload": t.payload,
    })
}

/// Queue a task; optionally summon the CPE and wait for completion.
/// Returns 200 when the task finished, 202 when it is still queued (GenieACS semantics).
pub async fn create_task(
    app: &Arc<App>,
    device_id: &str,
    payload: Value,
    connection_request: bool,
    timeout_ms: Option<u64>,
) -> (StatusCode, Value) {
    let Some(dev) = app.db.get_device(device_id) else {
        return (StatusCode::NOT_FOUND, json!({"error": "device not found"}));
    };
    let Some(name) = payload.get("name").and_then(|v| v.as_str()).map(String::from) else {
        return (StatusCode::BAD_REQUEST, json!({"error": "task `name` is required"}));
    };
    let probe = TaskRow {
        id: 0,
        device_id: device_id.to_string(),
        name: name.clone(),
        payload: payload.clone(),
        status: String::new(),
        created: 0,
        updated: 0,
        fault: None,
    };
    if let Err(e) = to_steps(app, &dev.root, &probe) {
        return (StatusCode::BAD_REQUEST, json!({"error": e.to_string()}));
    }
    let id = app.db.insert_task(device_id, &name, &payload);
    let mut cr_error = None;
    if connection_request {
        match summon(app, &dev).await {
            Ok(()) => {
                let wait = Duration::from_millis(timeout_ms.unwrap_or(app.cfg.task_wait_ms));
                let deadline = Instant::now() + wait;
                loop {
                    let notified = app.task_notify.notified();
                    if let Some(t) = app.db.get_task(id) {
                        if t.status == "done" || t.status == "fault" {
                            break;
                        }
                    }
                    let now = Instant::now();
                    if now >= deadline {
                        break;
                    }
                    let slice = (deadline - now).min(Duration::from_millis(250));
                    tokio::select! {
                        _ = notified => {}
                        _ = tokio::time::sleep(slice) => {}
                    }
                }
            }
            Err(e) => cr_error = Some(e),
        }
    }
    let t = app.db.get_task(id).expect("task just inserted");
    let mut body = task_json(&t);
    if let Some(e) = &cr_error {
        body["connectionRequestError"] = json!(e);
    }
    let code = if t.status == "done" { StatusCode::OK } else { StatusCode::ACCEPTED };
    (code, body)
}

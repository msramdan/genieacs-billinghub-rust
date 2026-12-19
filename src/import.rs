//! Migration from GenieACS: imports the NDJSON written by `deploy/genieacs-export.js` (devices with their
//! parameters and tags, and UI users with their GenieACS password hashes).
//!
//! One JSON object per line:
//! * `{"t":"dev","id":..,"oui":..,"pc":..,"sn":..,"mf":..,"reg":ms,"inf":ms,"boot":ms,"bs":ms,"root":"InternetGatewayDevice.",
//!   "tags":[..],"p":[[path, value|null, type, writable|null, object(bool), ts], ..]}`
//! * `{"t":"user","u":..,"pw":<hex pbkdf2>,"salt":..,"roles":"admin"}`
//!
//! Other record kinds are ignored, so the export can carry extra information for the migration script.
//! Devices already present keep their data (only tags are merged); imported users keep their old password.

use crate::db::{Db, DeviceRow, ParamRow};
use serde::Deserialize;
use serde_json::Value;
use std::io::BufRead;

#[derive(Deserialize)]
#[serde(tag = "t")]
enum Rec {
    #[serde(rename = "dev")]
    Dev(DevRec),
    #[serde(rename = "user")]
    User {
        u: String,
        pw: String,
        salt: String,
        #[serde(default)]
        roles: Value,
    },
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
struct DevRec {
    id: String,
    #[serde(default)]
    oui: String,
    #[serde(default)]
    pc: String,
    #[serde(default)]
    sn: String,
    #[serde(default)]
    mf: String,
    #[serde(default)]
    reg: i64,
    #[serde(default)]
    inf: i64,
    #[serde(default)]
    boot: i64,
    #[serde(default)]
    bs: i64,
    #[serde(default)]
    root: String,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    p: Vec<(String, Value, String, Option<bool>, bool, i64)>,
}

#[derive(Debug, Default, PartialEq)]
pub struct ImportStats {
    pub devices_created: usize,
    pub devices_existing: usize,
    pub params: usize,
    pub tagged: usize,
    pub users_created: usize,
    pub users_updated: usize,
    pub bad_lines: usize,
}

fn value_text(v: &Value) -> Option<String> {
    match v {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        Value::Bool(b) => Some(b.to_string()),
        other => Some(other.to_string()),
    }
}

/// GenieACS roles ("admin", or a comma list / array) -> BillingHub role.
fn map_role(roles: &Value) -> &'static str {
    let text = match roles {
        Value::Array(a) => a.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join(","),
        Value::String(s) => s.clone(),
        _ => String::new(),
    };
    if text.split(',').any(|r| r.trim().eq_ignore_ascii_case("admin")) {
        "admin"
    } else {
        "operator"
    }
}

pub fn import_genieacs(db: &Db, input: impl BufRead) -> anyhow::Result<ImportStats> {
    let mut st = ImportStats::default();
    for line in input.lines() {
        let line = line?;
        let line = line.trim();
        if line.is_empty() || !line.starts_with('{') {
            continue;
        }
        let rec: Rec = match serde_json::from_str(line) {
            Ok(r) => r,
            Err(_) => {
                st.bad_lines += 1;
                continue;
            }
        };
        match rec {
            Rec::Dev(d) => {
                if d.id.is_empty() {
                    st.bad_lines += 1;
                    continue;
                }
                let root = if d.root == "Device." { "Device." } else { "InternetGatewayDevice." };
                let row = DeviceRow {
                    id: d.id,
                    oui: d.oui,
                    product_class: d.pc,
                    serial: d.sn,
                    manufacturer: d.mf,
                    registered: if d.reg > 0 { d.reg } else { d.inf },
                    last_inform: d.inf,
                    last_boot: d.boot,
                    last_bootstrap: d.bs,
                    last_summary: 0,
                    ip: String::new(),
                    root: root.to_string(),
                    tags: d.tags,
                    provisioned: String::new(),
                };
                let params: Vec<ParamRow> = d
                    .p
                    .into_iter()
                    .filter(|(path, ..)| !path.is_empty() && !path.starts_with(crate::rules::VP_ROOT))
                    .map(|(path, v, typ, writable, object, ts)| ParamRow {
                        value: if object { None } else { value_text(&v) },
                        typ: if object { "object".into() } else if typ.is_empty() { "xsd:string".into() } else { typ },
                        path,
                        writable,
                        object,
                        ts,
                    })
                    .collect();
                if !row.tags.is_empty() {
                    st.tagged += 1;
                }
                if db.import_device(&row, &params)? {
                    st.devices_created += 1;
                    st.params += params.len();
                } else {
                    st.devices_existing += 1;
                }
            }
            Rec::User { u, pw, salt, roles } => {
                if u.is_empty() || pw.is_empty() || salt.is_empty() {
                    st.bad_lines += 1;
                    continue;
                }
                let hash = crate::auth::genieacs_hash(&salt, &pw);
                let role = map_role(&roles);
                match db.get_user_by_name(&u) {
                    Some(x) => {
                        db.update_user(x.id, Some(role), Some(&hash), Some(false));
                        st.users_updated += 1;
                    }
                    None => {
                        db.insert_user(&u, &hash, role)?;
                        st.users_created += 1;
                    }
                }
            }
            Rec::Other => {}
        }
    }
    db.audit("cli", "import.genieacs", "", &format!("{st:?}"));
    Ok(st)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn imports_devices_tags_params_and_users() {
        let db = Db::open(":memory:").unwrap();
        let salt = "a1b2c3".repeat(10);
        let pw = "44e1cd2c2d1b3b6a11bb5227382b4a4127bb874acfeb901ec0c500e86e98ce59805275f90d1d5db04084258f10a8617d9c6b7ce99fc976e657789df34d9f6bf87c327a9f8c79e265bf1634f62f9ec438d1088ef367e8b3b4ff51aec391ed5d1859f390d7d0c8341c35359a5faf08aee2be35959940de4922621ad10cc649660e";
        let data = format!(
            "{}\n{}\n{}\n{}\nmongosh warning\n{{broken\n{{\"t\":\"cfg\",\"x\":1}}\n{}\n",
            r#"{"t":"dev","id":"AABBCC-F670L-ZTE1","oui":"AABBCC","pc":"F670L","sn":"ZTE1","mf":"ZTE","reg":1000,"inf":2000,"boot":1500,"bs":1000,"root":"InternetGatewayDevice.","tags":["ODP-3","VIP"],"p":[["InternetGatewayDevice.",null,"",false,true,1900],["InternetGatewayDevice.DeviceInfo.UpTime",158017,"xsd:unsignedInt",false,false,1900],["InternetGatewayDevice.LANDevice.1.WLANConfiguration.1.SSID","Rumah","xsd:string",true,false,1900],["InternetGatewayDevice.ManagementServer.PeriodicInformEnable",true,"xsd:boolean",true,false,1900],["InternetGatewayDevice.DeviceInfo.Description",null,"",false,false,0],["VirtualParameters.RXPower","-20","xsd:string",false,false,1900]]}"#,
            r#"{"t":"dev","id":"DDEEFF-HG8245-HW1","root":"Device.","p":[["Device.DeviceInfo.SerialNumber","HW1","xsd:string",false,false,5]]}"#,
            format!(r#"{{"t":"user","u":"admin","pw":"{pw}","salt":"{salt}","roles":"admin"}}"#),
            format!(r#"{{"t":"user","u":"noc","pw":"{pw}","salt":"{salt}","roles":["readonly"]}}"#),
            r#"{"t":"dev","id":"AABBCC-F670L-ZTE1","tags":["Baru"],"p":[["InternetGatewayDevice.DeviceInfo.UpTime","1","xsd:unsignedInt",false,false,9]]}"#,
        );
        let st = import_genieacs(&db, data.as_bytes()).unwrap();
        assert_eq!(st.devices_created, 2);
        assert_eq!(st.devices_existing, 1);
        assert_eq!(st.params, 6); // VirtualParameters.* is computed by the ACS, not imported
        assert_eq!((st.users_created, st.users_updated, st.bad_lines), (2, 0, 1));

        let d = db.get_device("AABBCC-F670L-ZTE1").unwrap();
        assert_eq!(d.tags, vec!["ODP-3", "VIP", "Baru"]);
        assert_eq!((d.last_inform, d.last_summary, d.provisioned.as_str()), (2000, 0, ""));
        let up = db.get_param("AABBCC-F670L-ZTE1", "InternetGatewayDevice.DeviceInfo.UpTime").unwrap();
        assert_eq!(up.value.as_deref(), Some("158017")); // existing device kept its value
        let en = db.get_param("AABBCC-F670L-ZTE1", "InternetGatewayDevice.ManagementServer.PeriodicInformEnable").unwrap();
        assert_eq!((en.value.as_deref(), en.writable), (Some("true"), Some(true)));
        let root = db.get_param("AABBCC-F670L-ZTE1", "InternetGatewayDevice.").unwrap();
        assert!(root.object && root.value.is_none());
        assert!(db.get_param("AABBCC-F670L-ZTE1", "VirtualParameters.RXPower").is_none());
        let d2 = db.get_device("DDEEFF-HG8245-HW1").unwrap();
        assert_eq!((d2.root.as_str(), d2.registered), ("Device.", 0));

        let admin = db.get_user_by_name("admin").unwrap();
        assert_eq!(admin.role, "admin");
        assert!(crate::auth::verify_password("rahasia-123", &admin.password_hash));
        assert_eq!(db.get_user_by_name("noc").unwrap().role, "operator");

        // a second run (e.g. after a failed cut-over) changes nothing but tags/passwords
        let again = import_genieacs(&db, data.as_bytes()).unwrap();
        assert_eq!((again.devices_created, again.devices_existing, again.users_updated), (0, 3, 2));
    }
}

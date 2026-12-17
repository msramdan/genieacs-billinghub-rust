//! End-to-end: real ACS listeners + simulated CPEs speaking CWMP over HTTP.

use billinghub_acs::sim::{run_device, SimCpe, SimStats};
use billinghub_acs::{start, Config, Servers};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::net::TcpListener;
use tokio::sync::Mutex;

const SSID: &str = "InternetGatewayDevice.LANDevice.1.WLANConfiguration.1.SSID";

fn cfg(dir: &tempfile::TempDir) -> Config {
    Config {
        db_path: dir.path().join("acs.db").to_string_lossy().into(),
        files_dir: dir.path().join("files").to_string_lossy().into(),
        cwmp_listen: "127.0.0.1:0".into(),
        nbi_listen: "127.0.0.1:0".into(),
        ui_listen: "127.0.0.1:0".into(),
        fs_listen: "127.0.0.1:0".into(),
        admin_password: "rahasia-uji".into(),
        cr_username: "acs-cr".into(),
        cr_password: "cr-secret-123".into(),
        periodic_inform_interval: 300,
        ..Config::default()
    }
}

async fn spawn_cpe(s: &Servers, idx: usize) -> Arc<Mutex<SimCpe>> {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let cr = format!("http://{}/cr", l.local_addr().unwrap());
    let acs = format!("http://{}/", s.cwmp);
    let cpe = Arc::new(Mutex::new(SimCpe::new(idx, "SIM", &cr, &acs)));
    let client = reqwest::Client::new();
    tokio::spawn(run_device(cpe.clone(), l, client, acs, Duration::from_secs(3600), Arc::new(SimStats::default())));
    cpe
}

async fn nbi_get(s: &Servers, path: &str) -> Value {
    reqwest::get(format!("http://{}{}", s.nbi, path)).await.unwrap().json().await.unwrap()
}

async fn wait_for<F, Fut>(what: &str, secs: u64, mut f: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(secs) {
        if f().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("timed out waiting for {what}");
}

fn enc(q: &Value) -> String {
    billinghub_acs::util::encode_component(&q.to_string())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn full_lifecycle() {
    let dir = tempfile::tempdir().unwrap();
    let s = start(cfg(&dir)).await.unwrap();
    let cpe = spawn_cpe(&s, 0).await;
    let id = "00259E-EG8145V5-SIM000000";

    // 1. bootstrap: device registered, full discovery stored, provisioning pushed
    let q = enc(&json!({"_deviceId._SerialNumber": "SIM000000"}));
    wait_for("discovery", 10, || async {
        let v = nbi_get(&s, &format!("/devices/?query={q}")).await;
        v[0]["InternetGatewayDevice"]["LANDevice"]["1"]["WLANConfiguration"]["1"]["SSID"]["_value"] == json!("WIFI-SIM000000-2.4G")
    })
    .await;
    {
        let c = cpe.lock().await;
        assert_eq!(c.cr_user, "acs-cr", "connection request username provisioned");
        assert_eq!(c.cr_pass, "cr-secret-123");
        assert_eq!(c.value("InternetGatewayDevice.ManagementServer.PeriodicInformInterval").unwrap(), "300");
    }
    let dev = &nbi_get(&s, &format!("/devices/?query={q}&projection=_id,_lastInform,InternetGatewayDevice.DeviceInfo")).await[0];
    assert_eq!(dev["_id"], json!(id));
    assert!(dev["_lastInform"].is_string());
    assert!(dev["InternetGatewayDevice"].get("LANDevice").is_none(), "projection respected");
    assert_eq!(dev["InternetGatewayDevice"]["DeviceInfo"]["UpTime"]["_value"], json!(3600), "typed numbers");

    let client = reqwest::Client::new();
    let task_url = format!("http://{}/devices/{id}/tasks?connection_request&timeout=5000", s.nbi);

    // 2. setParameterValues via NBI with Digest connection request -> 200 + applied on CPE
    let r = client
        .post(&task_url)
        .body(json!({"name": "setParameterValues", "parameterValues": [[SSID, "PELANGGAN-07", "xsd:string"]]}).to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200, "{}", r.text().await.unwrap());
    assert_eq!(cpe.lock().await.value(SSID).unwrap(), "PELANGGAN-07");
    let q2 = enc(&json!({SSID: "PELANGGAN-07"}));
    assert_eq!(nbi_get(&s, &format!("/devices/?query={q2}&projection=_id")).await.as_array().unwrap().len(), 1);

    // 3. CPE fault (read-only parameter) -> task fault + fault record
    let r = client
        .post(&task_url)
        .body(json!({"name": "setParameterValues", "parameterValues": [["InternetGatewayDevice.DeviceInfo.SerialNumber", "X"]]}).to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 202);
    let body: Value = r.json().await.unwrap();
    assert_eq!(body["status"], json!("fault"));
    assert_eq!(body["fault"]["code"], json!("9008"));
    let faults = nbi_get(&s, "/faults").await;
    assert!(faults.as_array().unwrap().iter().any(|f| f["code"] == json!("9008")));
    // GenieACS clients often use the trailing-slash collection URLs
    assert_eq!(nbi_get(&s, "/faults/").await, faults);
    let open = nbi_get(&s, "/tasks/").await;
    assert!(open.as_array().unwrap().iter().all(|t| t["status"] == json!("pending") || t["status"] == json!("running")));

    // 4. getParameterValues + addObject (with values) + deleteObject
    let r = client
        .post(&task_url)
        .body(json!({"name": "getParameterValues", "parameterNames": ["InternetGatewayDevice.DeviceInfo.SoftwareVersion"]}).to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let r = client
        .post(&task_url)
        .body(json!({"name": "addObject", "objectName": "InternetGatewayDevice.WANDevice.1.WANConnectionDevice.1.WANPPPConnection",
                      "parameterValues": [["Username", "vlan200@isp"]]}).to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200, "{}", r.text().await.unwrap());
    assert_eq!(cpe.lock().await.value("InternetGatewayDevice.WANDevice.1.WANConnectionDevice.1.WANPPPConnection.2.Username").unwrap(), "vlan200@isp");
    let v = nbi_get(&s, &format!("/devices/?query={q}&projection=InternetGatewayDevice.WANDevice")).await;
    assert_eq!(v[0]["InternetGatewayDevice"]["WANDevice"]["1"]["WANConnectionDevice"]["1"]["WANPPPConnection"]["2"]["Username"]["_value"], json!("vlan200@isp"));
    let r = client
        .post(&task_url)
        .body(json!({"name": "deleteObject", "objectName": "InternetGatewayDevice.WANDevice.1.WANConnectionDevice.1.WANPPPConnection.2."}).to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let v = nbi_get(&s, &format!("/devices/?query={q}&projection=InternetGatewayDevice.WANDevice")).await;
    assert!(v[0]["InternetGatewayDevice"]["WANDevice"]["1"]["WANConnectionDevice"]["1"]["WANPPPConnection"].get("2").is_none());
    assert!(cpe.lock().await.value("InternetGatewayDevice.WANDevice.1.WANConnectionDevice.1.WANPPPConnection.2.Username").is_none());

    // 5. reboot -> CPE comes back with "1 BOOT" -> _lastBoot moves forward
    let before = s.app.db.get_device(id).unwrap().last_boot;
    let r = client.post(&task_url).body(r#"{"name":"reboot"}"#).send().await.unwrap();
    assert_eq!(r.status(), 200);
    wait_for("boot inform", 5, || async { s.app.db.get_device(id).unwrap().last_boot > before }).await;

    // 6. queued task without connection request -> 202 pending, then executed on next session
    let r = client
        .post(format!("http://{}/devices/{id}/tasks", s.nbi))
        .body(json!({"name": "setParameterValues", "parameterValues": [[SSID, "ANTRIAN"]]}).to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 202);
    let t: Value = r.json().await.unwrap();
    assert_eq!(t["status"], json!("pending"));
    let r = client
        .post(&task_url)
        .body(json!({"name": "getParameterValues", "parameterNames": [SSID]}).to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(cpe.lock().await.value(SSID).unwrap(), "ANTRIAN", "queued task ran first");

    // 7. validation errors
    let r = client.post(&task_url).body(r#"{"name":"bogus"}"#).send().await.unwrap();
    assert_eq!(r.status(), 400);
    let r = client
        .post(format!("http://{}/devices/nope/tasks", s.nbi))
        .body(r#"{"name":"reboot"}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 404);

    // 8. tags
    client.post(format!("http://{}/devices/{id}/tags/olt-1", s.nbi)).send().await.unwrap();
    let qt = enc(&json!({"_tags": "olt-1"}));
    assert_eq!(nbi_get(&s, &format!("/devices/?query={qt}&projection=_id")).await.as_array().unwrap().len(), 1);

    // 9. UI: login required, wrong password rejected, summary columns populated
    let ui = format!("http://{}", s.ui);
    assert_eq!(reqwest::get(format!("{ui}/api/devices")).await.unwrap().status(), 401);
    assert!(reqwest::get(&ui).await.unwrap().text().await.unwrap().contains("BillingHub ACS"));
    let bad = client.post(format!("{ui}/api/login")).body(r#"{"username":"admin","password":"x"}"#).send().await.unwrap();
    assert_eq!(bad.status(), 401);
    let ok = client
        .post(format!("{ui}/api/login"))
        .body(r#"{"username":"admin","password":"rahasia-uji"}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(ok.status(), 200);
    let cookie = ok.headers()["set-cookie"].to_str().unwrap().split(';').next().unwrap().to_string();
    let list: Value = client
        .get(format!("{ui}/api/devices?q=pel0000"))
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(list["total"], json!(1), "search by PPPoE username");
    let item = &list["items"][0];
    assert_eq!(item["pppoe"], json!("pel0000@isp"));
    assert_eq!(item["state"], json!("online"));
    assert_eq!(item["ssid"][0], json!("ANTRIAN"));
    let st: Value = client.get(format!("{ui}/api/stats")).header("cookie", &cookie).send().await.unwrap().json().await.unwrap();
    assert_eq!(st["total"], json!(1));
    assert_eq!(st["heartbeat"].as_array().unwrap().len(), 48);

    // 10. delete
    let r = client.delete(format!("http://{}/devices/{id}", s.nbi)).send().await.unwrap();
    assert_eq!(r.status(), 200);
    assert!(s.app.db.get_device(id).is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nbi_basic_auth_and_many_devices() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = cfg(&dir);
    c.nbi_username = "billing".into();
    c.nbi_password = "nbi-pass".into();
    let s = start(c).await.unwrap();
    let r = reqwest::get(format!("http://{}/devices", s.nbi)).await.unwrap();
    assert_eq!(r.status(), 401);

    for i in 0..25 {
        spawn_cpe(&s, i).await;
    }
    let client = reqwest::Client::new();
    wait_for("25 devices discovered", 20, || async {
        let r = client
            .get(format!("http://{}/devices?projection=_id", s.nbi))
            .basic_auth("billing", Some("nbi-pass"))
            .send()
            .await
            .unwrap();
        r.headers().get("total").map(|v| v == "25").unwrap_or(false)
    })
    .await;
    let q = enc(&json!({"_deviceId._SerialNumber": {"$regex": "^SIM00001"}}));
    let v: Value = client
        .get(format!("http://{}/devices?query={q}&projection=_id&sort={}", s.nbi, enc(&json!({"_deviceId._SerialNumber": -1}))))
        .basic_auth("billing", Some("nbi-pass"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let ids: Vec<&str> = v.as_array().unwrap().iter().map(|d| d["_id"].as_str().unwrap()).collect();
    assert_eq!(ids.len(), 10);
    assert_eq!(ids[0], "FC2F6B-F663NV3a-SIM000019");

    // gzip on request only; same JSON after decompressing
    let url = format!("http://{}/devices?projection=_id,InternetGatewayDevice.DeviceInfo", s.nbi);
    let plain = client.get(&url).basic_auth("billing", Some("nbi-pass")).send().await.unwrap();
    assert!(plain.headers().get("content-encoding").is_none());
    let plain: Value = plain.json().await.unwrap();
    let gz = client.get(&url).basic_auth("billing", Some("nbi-pass")).header("accept-encoding", "gzip").send().await.unwrap();
    assert_eq!(gz.headers().get("content-encoding").unwrap(), "gzip");
    assert_eq!(gz.headers().get("total").unwrap(), "25", "headers kept");
    let raw = gz.bytes().await.unwrap();
    let mut txt = String::new();
    std::io::Read::read_to_string(&mut flate2::read::GzDecoder::new(&raw[..]), &mut txt).unwrap();
    assert_eq!(serde_json::from_str::<Value>(&txt).unwrap(), plain);
    assert!(raw.len() * 3 < txt.len(), "compressed {} vs {}", raw.len(), txt.len());
}

async fn login(client: &reqwest::Client, ui: &str, user: &str, pass: &str) -> String {
    let r = client
        .post(format!("{ui}/api/login"))
        .body(json!({"username": user, "password": pass}).to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200, "login {user}");
    r.headers()["set-cookie"].to_str().unwrap().split(';').next().unwrap().to_string()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn users_settings_virtual_params_presets() {
    let dir = tempfile::tempdir().unwrap();
    let s = start(cfg(&dir)).await.unwrap();
    let cpe = spawn_cpe(&s, 0).await;
    let id = "00259E-EG8145V5-SIM000000";
    let nbi = format!("http://{}", s.nbi);
    let ui = format!("http://{}", s.ui);
    let client = reqwest::Client::new();
    wait_for("discovery", 10, || async { s.app.db.get_params(id).len() > 20 }).await;

    // --- virtual parameters (BillingHub names) via NBI query + projection
    let q = enc(&json!({"VirtualParameters.pppoeUsername": "pel0000@isp"}));
    let v = nbi_get(&s, &format!("/devices/?query={q}&projection=_id,VirtualParameters")).await;
    assert_eq!(v.as_array().unwrap().len(), 1, "query by virtual parameter");
    assert_eq!(v[0]["VirtualParameters"]["pppoeUsername"]["_value"], json!("pel0000@isp"));
    assert_eq!(v[0]["VirtualParameters"]["getSSID"]["_value"], json!("WIFI-SIM000000-2.4G"));
    let vps = nbi_get(&s, "/virtual_parameters").await;
    assert!(vps.as_array().unwrap().iter().any(|x| x["_id"] == "WlanPassword"));

    // set through a virtual parameter -> concrete WANPPPConnection username
    let r = client
        .post(format!("{nbi}/devices/{id}/tasks?connection_request&timeout=5000"))
        .body(json!({"name": "setParameterValues", "parameterValues": [["VirtualParameters.pppoeUsername", "baru@isp"]]}).to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(
        cpe.lock().await.value("InternetGatewayDevice.WANDevice.1.WANConnectionDevice.1.WANPPPConnection.1.Username").unwrap(),
        "baru@isp"
    );
    // add a complete new WAN in one task: WANConnectionDevice -> WANPPPConnection -> values
    let r = client
        .post(format!("{nbi}/devices/{id}/tasks?connection_request&timeout=5000"))
        .body(
            json!({"name": "addObject", "objectName": "InternetGatewayDevice.WANDevice.1.WANConnectionDevice",
                "then": {"objectName": "WANPPPConnection", "parameterValues": [
                    ["Enable", true], ["Username", "wan3@isp"], ["Password", "rahasia"], ["X_HW_VLAN", 300, "xsd:unsignedInt"],
                    ["ConnectionType", "IP_Routed"], ["NATEnabled", true]]}})
            .to_string(),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200, "{:?}", r.text().await);
    let wan3 = "InternetGatewayDevice.WANDevice.1.WANConnectionDevice.3.WANPPPConnection.1.";
    {
        let c = cpe.lock().await;
        assert_eq!(c.value(&format!("{wan3}Username")).unwrap(), "wan3@isp");
        assert_eq!(c.value(&format!("{wan3}X_HW_VLAN")).unwrap(), "300");
    }
    assert_eq!(s.app.db.get_param(id, &format!("{wan3}Username")).unwrap().value.unwrap(), "wan3@isp", "ACS discovered the new WAN");
    assert!(s.app.db.get_param(id, &format!("{wan3}ConnectionStatus")).is_some(), "full new subtree discovered");
    // delete it again
    let r = client
        .post(format!("{nbi}/devices/{id}/tasks?connection_request&timeout=5000"))
        .body(json!({"name": "deleteObject", "objectName": "InternetGatewayDevice.WANDevice.1.WANConnectionDevice.3."}).to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    assert!(s.app.db.get_param(id, &format!("{wan3}Username")).is_none());

    // custom declarative VP
    let r = client
        .put(format!("{nbi}/virtual_parameters/uptimeVP"))
        .body(json!({"read": ["InternetGatewayDevice.DeviceInfo.UpTime"]}).to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let v = nbi_get(&s, &format!("/devices/?query={}&projection=VirtualParameters.uptimeVP", enc(&json!({"_id": id})))).await;
    assert!(v[0]["VirtualParameters"]["uptimeVP"]["_value"].is_number());

    // --- GenieACS-format preset: tagged devices get inform interval 600 on connection request
    let preset = json!({"weight": 0, "precondition": "{\"_tags\":\"preset-uji\"}", "events": {"6 CONNECTION REQUEST": true},
        "configurations": [{"type": "value", "name": "InternetGatewayDevice.ManagementServer.PeriodicInformInterval", "value": "600"}]});
    let r = client.put(format!("{nbi}/presets/interval-uji")).body(preset.to_string()).send().await.unwrap();
    assert_eq!(r.status(), 200);
    let r = client.put(format!("{nbi}/presets/salah")).body(r#"{"configurations":[{"type":"provision","name":"x"}]}"#).send().await.unwrap();
    assert_eq!(r.status(), 400, "JS provisions are rejected clearly");
    client.post(format!("{nbi}/devices/{id}/tags/preset-uji")).send().await.unwrap();

    // --- users + roles
    let admin = login(&client, &ui, "admin", "rahasia-uji").await;
    let mk = |u: &str, role: &str| json!({"username": u, "password": "password-uji-1", "role": role}).to_string();
    for (u, role) in [("opr1", "operator"), ("lihat1", "viewer")] {
        let r = client.post(format!("{ui}/api/users")).header("cookie", &admin).body(mk(u, role)).send().await.unwrap();
        assert_eq!(r.status(), 201, "create {u}");
    }
    let r = client.post(format!("{ui}/api/users")).header("cookie", &admin).body(mk("opr1", "viewer")).send().await.unwrap();
    assert_eq!(r.status(), 409, "duplicate username");
    let r = client.post(format!("{ui}/api/users")).header("cookie", &admin).body(json!({"username": "x1", "password": "pendek", "role": "viewer"}).to_string()).send().await.unwrap();
    assert_eq!(r.status(), 400, "short password");

    let viewer = login(&client, &ui, "lihat1", "password-uji-1").await;
    let opr = login(&client, &ui, "opr1", "password-uji-1").await;
    let r = client.get(format!("{ui}/api/devices")).header("cookie", &viewer).send().await.unwrap();
    assert_eq!(r.status(), 200, "viewer can read");
    let r = client.post(format!("{ui}/api/devices/{id}/summon")).header("cookie", &viewer).send().await.unwrap();
    assert_eq!(r.status(), 403, "viewer cannot summon");
    let r = client.get(format!("{ui}/api/users")).header("cookie", &opr).send().await.unwrap();
    assert_eq!(r.status(), 403, "operator cannot manage users");
    let r = client.post(format!("{ui}/api/devices/{id}/tasks")).header("cookie", &opr).body(r#"{"name":"factoryReset"}"#).send().await.unwrap();
    assert_eq!(r.status(), 403, "factory reset is admin-only");

    // operator summons -> "6 CONNECTION REQUEST" session -> preset applied
    let r: Value = client.post(format!("{ui}/api/devices/{id}/summon")).header("cookie", &opr).send().await.unwrap().json().await.unwrap();
    assert_eq!(r["ok"], json!(true));
    wait_for("preset applied", 10, || async {
        cpe.lock().await.value("InternetGatewayDevice.ManagementServer.PeriodicInformInterval").as_deref() == Some("600")
    })
    .await;

    // bulk tag + refresh
    let r: Value = client
        .post(format!("{ui}/api/bulk"))
        .header("cookie", &opr)
        .body(json!({"ids": [id, "nope"], "action": "tag", "tag": "massal"}).to_string())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(r["ok"], json!(1));
    assert_eq!(r["failed"].as_array().unwrap().len(), 1);
    let r: Value = client
        .post(format!("{ui}/api/bulk"))
        .header("cookie", &opr)
        .body(json!({"ids": [id], "action": "refresh"}).to_string())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(r["ok"], json!(1), "bulk refresh: {r}");
    let tags: Value = client.get(format!("{ui}/api/tags")).header("cookie", &opr).send().await.unwrap().json().await.unwrap();
    assert!(tags.as_array().unwrap().iter().any(|t| t["tag"] == "massal" && t["count"] == 1));

    // last admin protection
    let users: Value = client.get(format!("{ui}/api/users")).header("cookie", &admin).send().await.unwrap().json().await.unwrap();
    let admin_id = users.as_array().unwrap().iter().find(|u| u["username"] == "admin").unwrap()["id"].as_i64().unwrap();
    let opr_id = users.as_array().unwrap().iter().find(|u| u["username"] == "opr1").unwrap()["id"].as_i64().unwrap();
    let r = client.patch(format!("{ui}/api/users/{admin_id}")).header("cookie", &admin).body(r#"{"role":"viewer"}"#).send().await.unwrap();
    assert_eq!(r.status(), 400, "cannot demote last admin");
    // disabling a user ends their session
    let r = client.patch(format!("{ui}/api/users/{opr_id}")).header("cookie", &admin).body(r#"{"disabled":true}"#).send().await.unwrap();
    assert_eq!(r.status(), 200);
    let r = client.get(format!("{ui}/api/devices")).header("cookie", &opr).send().await.unwrap();
    assert_eq!(r.status(), 401, "disabled user logged out");
    let r = client.post(format!("{ui}/api/login")).body(r#"{"username":"opr1","password":"password-uji-1"}"#).send().await.unwrap();
    assert_eq!(r.status(), 401, "disabled user cannot log in");

    // --- settings: live change of NBI auth + option 43
    let r = client
        .put(format!("{ui}/api/settings"))
        .header("cookie", &admin)
        .body(json!({"acsUrl": "http://acs.contoh.id:7547", "nbiUsername": "billing", "nbiPassword": "nbi-pass-1"}).to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let st: Value = r.json().await.unwrap();
    assert!(st["option43"].as_str().unwrap().starts_with("0x01"));
    assert_eq!(reqwest::get(format!("{nbi}/devices")).await.unwrap().status(), 401, "NBI auth applied live");
    let r = client.get(format!("{nbi}/devices")).basic_auth("billing", Some("nbi-pass-1")).send().await.unwrap();
    assert_eq!(r.status(), 200);
    let r = client.put(format!("{ui}/api/settings")).header("cookie", &viewer).body("{}").send().await.unwrap();
    assert_eq!(r.status(), 403);

    // --- files with metadata
    let r = client
        .put(format!("{nbi}/files/fw-uji.bin"))
        .basic_auth("billing", Some("nbi-pass-1"))
        .header("fileType", "1 Firmware Upgrade Image")
        .header("oui", "00259E")
        .header("version", "V5R021")
        .body(vec![7u8; 4096])
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let files: Value = client.get(format!("{nbi}/files")).basic_auth("billing", Some("nbi-pass-1")).send().await.unwrap().json().await.unwrap();
    assert_eq!(files[0]["_id"], json!("fw-uji.bin"));
    assert_eq!(files[0]["length"], json!(4096));
    assert_eq!(files[0]["metadata"]["version"], json!("V5R021"));

    // --- audit trail recorded the actions
    let audit: Value = client.get(format!("{ui}/api/audit")).header("cookie", &admin).send().await.unwrap().json().await.unwrap();
    let acts: Vec<&str> = audit.as_array().unwrap().iter().filter_map(|a| a["action"].as_str()).collect();
    for want in ["user.tambah", "summon", "massal.tag", "pengaturan.ubah", "user.ubah", "login.gagal"] {
        assert!(acts.contains(&want), "audit has {want}: {acts:?}");
    }
    let ss: Value = client.get(format!("{ui}/api/settings")).header("cookie", &admin).send().await.unwrap().json().await.unwrap();
    assert_eq!(ss["acsUrl"], json!("http://acs.contoh.id:7547"));
}

/// Hourly summary refresh when the CPE no longer has some cached instances (a host left the LAN): the rejected
/// GetParameterValues is split, the vanished names are dropped, the rest is refreshed, and no fault is recorded.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn summary_refresh_drops_vanished_params() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = cfg(&dir);
    c.summary_refresh_secs = 1;
    let s = start(c).await.unwrap();
    let cpe = spawn_cpe(&s, 2).await; // 3 LAN hosts
    let id = "D0608C-F670L-SIM000002";
    let host = "InternetGatewayDevice.LANDevice.1.Hosts.Host.";
    let q = enc(&json!({"_id": id}));
    wait_for("discovery", 10, || async {
        let v = nbi_get(&s, &format!("/devices/?query={q}&projection=InternetGatewayDevice.LANDevice.1.Hosts")).await;
        v[0]["InternetGatewayDevice"]["LANDevice"]["1"]["Hosts"]["Host"]["3"]["HostName"]["_value"] == json!("iPhone")
    })
    .await;

    {
        let mut c = cpe.lock().await;
        c.params.retain(|k, _| !k.starts_with(&format!("{host}2.")) && !k.starts_with(&format!("{host}3.")));
        c.params.get_mut("InternetGatewayDevice.DeviceInfo.UpTime").unwrap().0 = "7777".into();
    }
    tokio::time::sleep(Duration::from_millis(1200)).await;
    let acs = format!("http://{}/", s.cwmp);
    billinghub_acs::sim::run_session(&cpe, &billinghub_acs::sim::device_client(), &acs, &["6 CONNECTION REQUEST".to_string()])
        .await
        .unwrap();

    let v = &nbi_get(&s, &format!("/devices/?query={q}&projection=InternetGatewayDevice.LANDevice.1.Hosts,InternetGatewayDevice.DeviceInfo.UpTime")).await[0];
    assert_eq!(v["InternetGatewayDevice"]["DeviceInfo"]["UpTime"]["_value"], json!(7777), "rest of the summary refreshed");
    let hosts = &v["InternetGatewayDevice"]["LANDevice"]["1"]["Hosts"]["Host"];
    assert_eq!(hosts["1"]["HostName"]["_value"], json!("android-phone"));
    assert!(hosts["2"].get("HostName").is_none() && hosts["3"].get("HostName").is_none(), "vanished hosts dropped: {hosts}");
    let faults = nbi_get(&s, "/faults").await;
    assert!(faults.as_array().unwrap().is_empty(), "no fault recorded: {faults}");

    // a second refresh asks only for names that still exist
    tokio::time::sleep(Duration::from_millis(1200)).await;
    billinghub_acs::sim::run_session(&cpe, &billinghub_acs::sim::device_client(), &acs, &["2 PERIODIC".to_string()])
        .await
        .unwrap();
    assert!(nbi_get(&s, "/faults").await.as_array().unwrap().is_empty());

    // projection of one virtual parameter returns just that one
    let vp = &nbi_get(&s, &format!("/devices/?query={q}&projection=_id,VirtualParameters.RXPower")).await[0];
    let keys: Vec<&String> = vp["VirtualParameters"].as_object().expect("virtual parameters").keys().collect();
    assert_eq!(keys, vec!["RXPower"], "only the projected virtual parameter: {vp}");
}

#[tokio::test]
async fn discovery_skips_names_the_cpe_cannot_read() {
    let dir = tempfile::tempdir().unwrap();
    let s = start(cfg(&dir)).await.unwrap();
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let cr = format!("http://{}/cr", l.local_addr().unwrap());
    let acs = format!("http://{}/", s.cwmp);
    let mut sim = SimCpe::new(2, "SIM", &cr, &acs);
    let bad = "InternetGatewayDevice.DeviceInfo.HardwareVersion";
    sim.unreadable.insert(bad.to_string());
    let cpe = Arc::new(Mutex::new(sim));
    tokio::spawn(run_device(cpe.clone(), l, reqwest::Client::new(), acs, Duration::from_secs(3600), Arc::new(SimStats::default())));

    let id = "D0608C-F670L-SIM000002";
    let q = enc(&json!({"_id": id}));
    wait_for("discovery", 10, || async {
        let v = nbi_get(&s, &format!("/devices/?query={q}&projection=InternetGatewayDevice.LANDevice.1.Hosts")).await;
        v[0]["InternetGatewayDevice"]["LANDevice"]["1"]["Hosts"]["Host"]["3"]["HostName"]["_value"] == json!("iPhone")
    })
    .await;
    let v = &nbi_get(&s, &format!("/devices/?query={q}&projection=InternetGatewayDevice.DeviceInfo")).await[0];
    let di = &v["InternetGatewayDevice"]["DeviceInfo"];
    assert_eq!(di["SoftwareVersion"]["_value"], json!("V9.0.10P1N12"), "rest of the rejected chunk read: {di}");
    assert!(di.get("HardwareVersion").is_none(), "unreadable name dropped: {di}");
    let faults = nbi_get(&s, "/faults").await;
    assert!(faults.as_array().unwrap().is_empty(), "no fault recorded: {faults}");
}

/// Real ONT families seen in the field, one simulated CPE each: what billing reads through the NBI
/// (VirtualParameters) must match what the GenieACS scripts returned, and optical readings must refresh.
#[tokio::test]
async fn ont_families_virtual_parameters_like_genieacs() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = cfg(&dir);
    c.summary_refresh_secs = 1;
    let s = start(c).await.unwrap();
    const IGD: &str = "InternetGatewayDevice.";
    let set = |sim: &mut SimCpe, p: &str, v: &str, t: &str| {
        sim.params.insert(format!("{IGD}{p}"), (v.to_string(), format!("xsd:{t}"), false));
    };
    // (serial prefix, idx, how the family reports PON readings)
    let mut cpes = Vec::new();
    let mut wifi_clients = std::collections::HashMap::new();
    for (prefix, idx) in [("EPON", 0usize), ("GTHREE", 1), ("GMTWO", 2), ("HWGPON", 3)] {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let cr = format!("http://{}/cr", l.local_addr().unwrap());
        let acs = format!("http://{}/", s.cwmp);
        let mut sim = SimCpe::new(idx, prefix, &cr, &acs);
        sim.params.retain(|k, _| !k.contains("X_GponInterafceConfig"));
        match prefix {
            // ZL-2113X / GS3101-XPON: CT-COM EPON object, raw 0.1 uW and raw temperature
            "EPON" => {
                set(&mut sim, "WANDevice.1.X_CT-COM_EponInterfaceConfig.RXPower", "40", "unsignedInt");
                set(&mut sim, "WANDevice.1.X_CT-COM_EponInterfaceConfig.TransceiverTemperature", "10957", "unsignedInt");
                set(&mut sim, "WANDevice.1.WANCommonInterfaceConfig.WANAccessType", "EPON", "string");
            }
            // G300L: dBm string under DeviceInfo, the GPON object exists but is empty
            "GTHREE" => {
                set(&mut sim, "DeviceInfo.XponInterface.RXPower", "-14.012095 dBm", "string");
                set(&mut sim, "WANDevice.1.X_GponInterafceConfig.RXPower", "", "string");
            }
            // GM220-S: lists a name it then refuses to read
            "GMTWO" => {
                set(&mut sim, "WANDevice.1.X_CT-COM_GponInterfaceConfig.RXPower", "116", "unsignedInt");
                set(&mut sim, "DeviceInfo.X_Broken", "x", "string");
                sim.unreadable.insert(format!("{IGD}DeviceInfo.X_Broken"));
            }
            // Huawei-style GPON object already in dBm
            _ => set(&mut sim, "WANDevice.1.X_GponInterafceConfig.RXPower", "-21.3", "string"),
        }
        set(&mut sim, "LANDevice.1.WLANConfiguration.2.TotalAssociations", "2", "unsignedInt");
        let clients: i64 = sim.params.iter().filter(|(k, _)| k.ends_with(".TotalAssociations")).map(|(_, v)| v.0.parse::<i64>().unwrap()).sum();
        wifi_clients.insert(prefix, clients);
        let cpe = Arc::new(Mutex::new(sim));
        tokio::spawn(run_device(cpe.clone(), l, reqwest::Client::new(), acs, Duration::from_secs(3600), Arc::new(SimStats::default())));
        cpes.push((prefix, cpe));
    }
    wait_for("all four discovered", 15, || async {
        let v = nbi_get(&s, "/devices/?projection=_id,VirtualParameters.getdeviceuptime").await;
        v.as_array().map(|a| a.len() == 4 && a.iter().all(|d| d["VirtualParameters"]["getdeviceuptime"]["_value"].is_string())).unwrap_or(false)
    })
    .await;

    let vp = |v: &Value, n: &str| v["VirtualParameters"][n]["_value"].clone();
    let docs = nbi_get(&s, "/devices/?projection=_id,VirtualParameters").await;
    let by = |p: &str| docs.as_array().unwrap().iter().find(|d| d["_id"].as_str().unwrap().contains(p)).unwrap().clone();
    let (epon, g3, gm, hw) = (by("EPON"), by("GTHREE"), by("GMTWO"), by("HWGPON"));
    assert_eq!(vp(&epon, "RXPower"), json!("-23.97"), "EPON raw converted: {epon}");
    assert_eq!(vp(&g3, "RXPower"), json!("-14.01"), "G300L unit stripped: {g3}");
    assert_eq!(vp(&gm, "RXPower"), json!("-19.35"), "GM220 raw converted (GenieACS ceil to 0.01): {gm}");
    assert_eq!(vp(&hw, "RXPower"), json!("-21.30"), "dBm kept: {hw}");
    assert_eq!(vp(&epon, "getponmode"), json!("EPON"));
    let t: i64 = vp(&epon, "gettemp").as_str().unwrap().parse().unwrap();
    assert!((38..=44).contains(&t), "temperature converted: {epon}");
    assert!(vp(&epon, "getdeviceuptime").as_str().unwrap().contains("d "), "uptime formatted: {epon}");
    assert_eq!(vp(&epon, "activedevices"), json!(wifi_clients["EPON"]), "WiFi clients summed over all SSIDs: {epon}");
    assert!(wifi_clients["EPON"] > 2, "SSID 1 and SSID 2 both counted");
    for n in ["pppoeUsername", "pppoeIP", "getSerialNumber", "displayMac", "pppoeUsername2"] {
        assert!(vp(&epon, n).is_string(), "{n} present: {epon}");
    }
    let faults = nbi_get(&s, "/faults").await;
    assert!(faults.as_array().unwrap().is_empty(), "GM220 unreadable name gives no fault: {faults}");

    // hourly refresh picks up a new optical reading
    let (_, epon_cpe) = cpes.iter().find(|(p, _)| *p == "EPON").unwrap();
    epon_cpe.lock().await.params.get_mut(&format!("{IGD}WANDevice.1.X_CT-COM_EponInterfaceConfig.RXPower")).unwrap().0 = "157".into();
    tokio::time::sleep(Duration::from_millis(1200)).await;
    let acs = format!("http://{}/", s.cwmp);
    billinghub_acs::sim::run_session(epon_cpe, &billinghub_acs::sim::device_client(), &acs, &["2 PERIODIC".to_string()]).await.unwrap();
    let id = epon["_id"].as_str().unwrap();
    let q = enc(&json!({"_id": id}));
    let v = &nbi_get(&s, &format!("/devices/?query={q}&projection=VirtualParameters.RXPower")).await[0];
    assert_eq!(vp(v, "RXPower"), json!("-18.04"), "RX power refreshed: {v}");
}

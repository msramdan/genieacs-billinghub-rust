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
    // devices keep informing in the background: retry until two reads see the same data
    let mut same = false;
    for _ in 0..5 {
        let plain = client.get(&url).basic_auth("billing", Some("nbi-pass")).send().await.unwrap();
        assert!(plain.headers().get("content-encoding").is_none());
        let plain: Value = plain.json().await.unwrap();
        let gz = client.get(&url).basic_auth("billing", Some("nbi-pass")).header("accept-encoding", "gzip").send().await.unwrap();
        assert_eq!(gz.headers().get("content-encoding").unwrap(), "gzip");
        assert_eq!(gz.headers().get("total").unwrap(), "25", "headers kept");
        let raw = gz.bytes().await.unwrap();
        let mut txt = String::new();
        std::io::Read::read_to_string(&mut flate2::read::GzDecoder::new(&raw[..]), &mut txt).unwrap();
        assert!(raw.len() * 3 < txt.len(), "compressed {} vs {}", raw.len(), txt.len());
        if serde_json::from_str::<Value>(&txt).unwrap() == plain {
            same = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    assert!(same, "gzip body equals the plain one");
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
        let v = nbi_get(&s, "/devices/?projection=_id,VirtualParameters.getdeviceuptime,VirtualParameters.RXPower,VirtualParameters.activedevices").await;
        v.as_array()
            .map(|a| {
                a.len() == 4
                    && a.iter().all(|d| {
                        let vp = &d["VirtualParameters"];
                        vp["getdeviceuptime"]["_value"].as_str().map(|u| u.contains("d ")).unwrap_or(false) && vp["RXPower"]["_value"] != json!("N/A") && vp["activedevices"]["_value"] != json!(0)
                    })
            })
            .unwrap_or(false)
    })
    .await;

    let vp = |v: &Value, n: &str| v["VirtualParameters"][n]["_value"].clone();
    let docs = nbi_get(&s, "/devices/?projection=_id,VirtualParameters").await;
    let by = |p: &str| docs.as_array().unwrap().iter().find(|d| d["_id"].as_str().unwrap().contains(p)).unwrap().clone();
    let (epon, g3, gm, hw) = (by("EPON"), by("GTHREE"), by("GMTWO"), by("HWGPON"));
    assert_eq!(vp(&epon, "RXPower"), json!("-23.97"), "EPON raw converted: {epon}");
    assert_eq!(vp(&g3, "RXPower"), json!("-14.01"), "G300L unit stripped: {g3}");
    assert_eq!(vp(&gm, "RXPower"), json!("-19.35"), "GM220 raw converted (GenieACS ceil to 0.01): {gm}");
    assert_eq!(vp(&hw, "RXPower"), json!("-21.3"), "dBm passed through as the CPE reports it: {hw}");
    assert_eq!(vp(&epon, "getponmode"), json!("EPON"));
    let t: i64 = vp(&epon, "gettemp").as_str().unwrap().parse().unwrap();
    assert!((38..=44).contains(&t), "temperature converted: {epon}");
    assert!(vp(&epon, "getdeviceuptime").as_str().unwrap().contains("d "), "uptime formatted: {epon}");
    // GenieACS activedevices/getSSID: SSID 1 when it is set and enabled
    let _ = &wifi_clients;
    assert_eq!(vp(&epon, "activedevices"), json!(1), "clients of the primary SSID: {epon}");
    assert_eq!(vp(&epon, "getSSID"), json!("WIFI-EPON000000-2.4G"), "{epon}");
    assert_eq!(vp(&epon, "SSID"), json!("WIFI-EPON000000-2.4G, WIFI-EPON000000-5G"), "{epon}");
    assert_eq!(vp(&epon, "pppoeUsername"), json!("pel0000@isp"), "{epon}");
    assert_eq!(vp(&epon, "pppoeIP"), json!("10.200.0.2"), "{epon}");
    // ConnectionRequestURL host is 127.0.0.1 (dropped like GenieACS) -> the TR-069 WAN IP
    assert_eq!(vp(&epon, "IPTR069"), json!("172.16.0.2"), "{epon}");
    assert_eq!(vp(&epon, "getpppuptime"), json!(""), "{epon}");
    assert_eq!(vp(&g3, "getponmode"), json!("Ethernet"), "no WANAccessType -> Ethernet like GenieACS: {g3}");
    assert_eq!(vp(&g3, "gettemp"), json!("N/A"), "{g3}");
    for n in ["pppoeUsername", "pppoeIP", "getSerialNumber", "displayMac", "pppoeUsername2"] {
        assert!(vp(&epon, n).is_string(), "{n} present: {epon}");
    }
    let faults = nbi_get(&s, "/faults").await;
    assert!(faults.as_array().unwrap().is_empty(), "GM220 unreadable name gives no fault: {faults}");

    // billing's `genieacs:setup-search` pushes JavaScript: accepted, built-in definition kept
    let r = reqwest::Client::new()
        .put(format!("http://{}/virtual_parameters/pppoeUsername", s.nbi))
        .body("let ppp = declare(\"InternetGatewayDevice.WANDevice.1.WANConnectionDevice.1.WANPPPConnection.1.Username\", {value: 1});\nreturn \"-\";")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let q = enc(&json!({"VirtualParameters.pppoeUsername": "pel0000@isp"}));
    let v = nbi_get(&s, &format!("/devices/?query={q}&projection=_id")).await;
    assert_eq!(v.as_array().unwrap().len(), 1, "search by VP still works after the script push: {v}");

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

/// GenieACS `inform` provision parity: ACS credentials, connection-request credentials and periodic inform
/// pushed on first contact (one rejected value does not block the others), not again the same day; live values
/// and LAN hosts (new / gone) refreshed without a reboot.
#[tokio::test]
async fn provisioning_and_live_refresh_like_genieacs() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = cfg(&dir);
    c.cwmp_username = "acs-ont".into();
    c.cwmp_password = "ont-pass-1".into();
    c.live_refresh_secs = 1;
    c.hosts_refresh_secs = 1;
    let s = start(c).await.unwrap();
    let acs = format!("http://{}/", s.cwmp);
    const IGD: &str = "InternetGatewayDevice.";
    let mut sim = SimCpe::new(0, "PRV", "http://127.0.0.1:1/cr", &acs);
    sim.params.insert(format!("{IGD}ManagementServer.Username"), ("acs-ont".into(), "xsd:string".into(), true));
    sim.params.insert(format!("{IGD}ManagementServer.Password"), ("ont-pass-1".into(), "xsd:string".into(), true));
    // this ONT refuses to change its inform interval (9008): the rest must still be applied
    sim.params.get_mut(&format!("{IGD}ManagementServer.PeriodicInformInterval")).unwrap().2 = false;
    let cpe = Arc::new(Mutex::new(sim));
    let client = billinghub_acs::sim::device_client();
    let run = |ev: &'static str| {
        let (cpe, client, acs) = (cpe.clone(), client.clone(), acs.clone());
        async move { billinghub_acs::sim::run_session(&cpe, &client, &acs, &[ev.to_string()]).await }
    };

    // wrong ACS password: rejected
    {
        let mut bad = SimCpe::new(1, "PRV", "http://127.0.0.1:1/cr", &acs);
        bad.params.insert(format!("{IGD}ManagementServer.Password"), ("salah".into(), "xsd:string".into(), true));
        let bad = Arc::new(Mutex::new(bad));
        assert!(billinghub_acs::sim::run_session(&bad, &client, &acs, &["0 BOOTSTRAP".to_string()]).await.is_err());
    }

    run("0 BOOTSTRAP").await.unwrap();
    {
        let c = cpe.lock().await;
        for n in ["ManagementServer.Username", "ManagementServer.Password", "ManagementServer.ConnectionRequestUsername", "ManagementServer.ConnectionRequestPassword", "ManagementServer.PeriodicInformEnable"] {
            assert!(c.spv_log.iter().any(|x| x.ends_with(n)), "{n} provisioned: {:?}", c.spv_log);
        }
        assert!(!c.spv_log.iter().any(|x| x.ends_with("PeriodicInformInterval")));
        assert_eq!(c.cr_user, "acs-cr");
    }
    let faults = nbi_get(&s, "/faults").await;
    assert!(faults.as_array().unwrap().is_empty(), "a refused provisioning value is not a fault: {faults}");

    // same day: not provisioned again
    let n = cpe.lock().await.spv_log.len();
    run("2 PERIODIC").await.unwrap();
    assert_eq!(cpe.lock().await.spv_log.len(), n, "provisioning runs once a day, not every inform");

    // a phone joins, a laptop leaves, uptime moves on
    {
        let mut c = cpe.lock().await;
        let h = format!("{IGD}LANDevice.1.Hosts.Host.");
        c.params.retain(|k, _| !k.starts_with(&format!("{h}1.")));
        for (f, v) in [("HostName", "tablet-baru"), ("IPAddress", "192.168.1.44"), ("MACAddress", "aa:bb:cc:00:00:44"), ("InterfaceType", "802.11"), ("Active", "1")] {
            c.params.insert(format!("{h}9.{f}"), (v.into(), "xsd:string".into(), false));
        }
        c.params.get_mut(&format!("{IGD}DeviceInfo.UpTime")).unwrap().0 = "777777".into();
    }
    tokio::time::sleep(Duration::from_millis(1100)).await;
    run("2 PERIODIC").await.unwrap();
    let id = "00259E-EG8145V5-PRV000000";
    let q = enc(&json!({"_id": id}));
    let v = &nbi_get(&s, &format!("/devices/?query={q}&projection=InternetGatewayDevice.LANDevice.1.Hosts,InternetGatewayDevice.DeviceInfo.UpTime")).await[0];
    let hosts = &v["InternetGatewayDevice"]["LANDevice"]["1"]["Hosts"]["Host"];
    assert_eq!(hosts["9"]["HostName"]["_value"], json!("tablet-baru"), "new host found: {hosts}");
    assert!(hosts.get("1").is_none(), "gone host removed: {hosts}");
    assert_eq!(v["InternetGatewayDevice"]["DeviceInfo"]["UpTime"]["_value"], json!(777777), "{v}");
    let faults = nbi_get(&s, "/faults").await;
    assert!(faults.as_array().unwrap().is_empty(), "{faults}");
}

/// The exact NBI calls the billing app makes (GenieacsService.php): keyword search over ids, tags, virtual
/// and raw parameters, online filter, two-key sort with paging, fault listing / deleting by "<device>:task_<id>".
#[tokio::test]
async fn billing_app_queries_like_genieacs() {
    let dir = tempfile::tempdir().unwrap();
    let s = start(cfg(&dir)).await.unwrap();
    let acs = format!("http://{}/", s.cwmp);
    let client = billinghub_acs::sim::device_client();
    let mut ids = Vec::new();
    for i in 0..4usize {
        let sim = Arc::new(Mutex::new(SimCpe::new(i, "BIL", "http://127.0.0.1:1/cr", &acs)));
        billinghub_acs::sim::run_session(&sim, &client, &acs, &["0 BOOTSTRAP".to_string()]).await.unwrap();
        let c = sim.lock().await;
        ids.push(format!("{}-{}-{}", c.oui, c.product_class, c.serial));
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let nbi = format!("http://{}", s.nbi);
    let http = reqwest::Client::new();
    http.post(format!("{nbi}/devices/{}/tags/Pelanggan-VIP", ids[2])).send().await.unwrap();

    let search = |kw: &str| {
        let safe = regex::escape(kw);
        let re = json!({"$regex": safe, "$options": "i"});
        let mut or = vec![json!({"_id": re}), json!({"_tags": re}), json!({"VirtualParameters.pppoeUsername": re}), json!({"VirtualParameters.SSID": re}), json!({"VirtualParameters.pppoeIP": re}), json!({"_ip": re}), json!({"VirtualParameters.getSerialNumber": re})];
        for p in ["InternetGatewayDevice.WANDevice.1.WANConnectionDevice.1.WANPPPConnection.1.Username", "InternetGatewayDevice.DeviceInfo.SerialNumber"] {
            or.push(json!({p: re}));
        }
        json!({"$or": or})
    };
    // as PHP json_encode sends it: key order kept (json! would sort the keys)
    let sort_raw = r#"{"_lastInform":-1,"_id":1}"#;
    let get = |q: Value, extra: &str| {
        let url = format!("/devices/?query={}&projection=_id,_tags,_ip,VirtualParameters&sort={}{extra}", enc(&q), urlencoding_path(sort_raw));
        let s = &s;
        async move { nbi_get(s, &url).await }
    };
    let ids_of = |v: &Value| v.as_array().unwrap().iter().map(|d| d["_id"].as_str().unwrap().to_string()).collect::<Vec<_>>();

    assert_eq!(ids_of(&get(search("pel0001@"), "").await), vec![ids[1].clone()], "PPPoE username");
    assert_eq!(ids_of(&get(search("vip"), "").await), vec![ids[2].clone()], "tag, any element, case-insensitive");
    assert_eq!(ids_of(&get(search("BIL000003"), "").await), vec![ids[3].clone()], "serial");
    assert_eq!(get(search("127.0.0.1"), "").await.as_array().unwrap().len(), 4, "_ip");
    assert_eq!(ids_of(&get(search("WIFI-BIL000000"), "").await), vec![ids[0].clone()], "SSID virtual parameter");
    // newest inform first, paged
    let all = ids_of(&get(json!({}), "").await);
    assert_eq!(all, ids.iter().rev().cloned().collect::<Vec<_>>(), "sorted by _lastInform desc");
    assert_eq!(ids_of(&get(json!({}), "&limit=2&skip=1").await), all[1..3].to_vec());
    // online filter (ISO date) and $in
    let since = billinghub_acs::util::iso(billinghub_acs::util::now_ms() - 5 * 60_000);
    assert_eq!(get(json!({"_lastInform": {"$gt": since}}), "").await.as_array().unwrap().len(), 4);
    assert_eq!(get(json!({"_lastInform": {"$lt": since}}), "").await.as_array().unwrap().len(), 0);
    assert_eq!(get(json!({"_id": {"$in": [ids[0], ids[3]]}}), "").await.as_array().unwrap().len(), 2);

    // a task the CPE rejects: fault "<device>:task_<id>", deleted the way billing does
    let r = http
        .post(format!("{nbi}/devices/{}/tasks", ids[0]))
        .body(json!({"name": "setParameterValues", "parameterValues": [["InternetGatewayDevice.DeviceInfo.SerialNumber", "x", "xsd:string"]]}).to_string())
        .send()
        .await
        .unwrap();
    let tid = r.json::<Value>().await.unwrap()["_id"].as_str().unwrap().to_string();
    let sim = Arc::new(Mutex::new(SimCpe::new(0, "BIL", "http://127.0.0.1:1/cr", &acs)));
    billinghub_acs::sim::run_session(&sim, &client, &acs, &["2 PERIODIC".to_string()]).await.unwrap();
    let f = nbi_get(&s, &format!("/faults/?query={}", enc(&json!({"device": ids[0]})))).await;
    let fid = format!("{}:task_{tid}", ids[0]);
    assert_eq!(f[0]["_id"], json!(fid), "{f}");
    assert_eq!(f[0]["channel"], json!(format!("task_{tid}")));
    let r = http.delete(format!("{nbi}/faults/{}", urlencoding_path(&fid))).send().await.unwrap();
    assert_eq!(r.status(), 200);
    assert!(nbi_get(&s, "/faults").await.as_array().unwrap().is_empty());
}

fn urlencoding_path(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

/// After a migration from GenieACS: the billing server's IP reaches the NBI without credentials, everyone else
/// needs them; CPEs without the ACS credentials are still served (GenieACS had no `cwmp.auth`) and get them pushed;
/// imported devices keep their tags and UI users log in with their GenieACS password.
#[tokio::test]
async fn migrated_from_genieacs() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = cfg(&dir);
    c.nbi_username = "admin".into();
    c.nbi_password = "nbi-pass".into();
    c.cwmp_username = "admin".into();
    c.cwmp_password = "acs-pass-1".into();
    c.cwmp_auth_optional = true;
    {
        // GenieACS export: one tagged device, one user (password "rahasia-123")
        let db = billinghub_acs::db::Db::open(&c.db_path).unwrap();
        let salt = "a1b2c3".repeat(10);
        let pw = "44e1cd2c2d1b3b6a11bb5227382b4a4127bb874acfeb901ec0c500e86e98ce59805275f90d1d5db04084258f10a8617d9c6b7ce99fc976e657789df34d9f6bf87c327a9f8c79e265bf1634f62f9ec438d1088ef367e8b3b4ff51aec391ed5d1859f390d7d0c8341c35359a5faf08aee2be35959940de4922621ad10cc649660e";
        let data = format!(
            "{}\n{}\n",
            r#"{"t":"dev","id":"AABBCC-F670L-OLD1","oui":"AABBCC","pc":"F670L","sn":"OLD1","mf":"ZTE","inf":1000,"tags":["ODP-7"],"p":[["InternetGatewayDevice.WANDevice.1.WANConnectionDevice.1.WANPPPConnection.1.Username","pel-0701","xsd:string",true,false,900]]}"#,
            format!(r#"{{"t":"user","u":"noc","pw":"{pw}","salt":"{salt}","roles":"admin"}}"#)
        );
        let st = billinghub_acs::import::import_genieacs(&db, data.as_bytes()).unwrap();
        assert_eq!((st.devices_created, st.users_created), (1, 1));
    }
    // allowlisted (127.0.0.1 is where the test talks from)
    let mut allowed = c.clone();
    allowed.nbi_allow_ips = vec!["127.0.0.1".into()];
    let s = start(allowed).await.unwrap();
    let r = reqwest::get(format!("http://{}/devices/?projection=_id,_tags,VirtualParameters.pppoeUsername", s.nbi)).await.unwrap();
    assert_eq!(r.status(), 200, "allowlisted IP needs no NBI auth");
    let v: Value = r.json().await.unwrap();
    let d = v.as_array().unwrap().iter().find(|d| d["_id"] == "AABBCC-F670L-OLD1").expect("imported device");
    assert_eq!(d["_tags"], json!(["ODP-7"]));
    assert_eq!(d["VirtualParameters"]["pppoeUsername"]["_value"], json!("pel-0701"));

    // a CPE that does not know the ACS credentials yet is served and gets them
    let acs = format!("http://{}/", s.cwmp);
    let sim = SimCpe::new(3, "MIG", "http://127.0.0.1:1/cr", &acs);
    let cpe = Arc::new(Mutex::new(sim));
    billinghub_acs::sim::run_session(&cpe, &billinghub_acs::sim::device_client(), &acs, &["0 BOOTSTRAP".to_string()]).await.unwrap();
    {
        let c = cpe.lock().await;
        assert!(c.spv_log.iter().any(|x| x.ends_with("ManagementServer.Username")), "{:?}", c.spv_log);
        assert!(c.spv_log.iter().any(|x| x.ends_with("ManagementServer.Password")));
    }

    let client = reqwest::Client::new();
    let ui = format!("http://{}", s.ui);
    login(&client, &ui, "noc", "rahasia-123").await;
    login(&client, &ui, "noc", "rahasia-123").await; // second time with the argon2 hash
    drop(s);

    // without the allowlist the NBI needs credentials
    let dir2 = tempfile::tempdir().unwrap();
    let mut c2 = cfg(&dir2);
    c2.nbi_username = "admin".into();
    c2.nbi_password = "nbi-pass".into();
    c2.nbi_allow_ips = vec!["10.9.9.9".into()];
    let s2 = start(c2).await.unwrap();
    assert_eq!(reqwest::get(format!("http://{}/devices/", s2.nbi)).await.unwrap().status(), 401);
    let r = client.get(format!("http://{}/devices/", s2.nbi)).basic_auth("admin", Some("nbi-pass")).send().await.unwrap();
    assert_eq!(r.status(), 200);
}

/// CPEs that only answer HTTP Digest (GenieACS challenges with Digest over plain HTTP, e.g. CMDC H1s-3) can log in:
/// the 401 offers Digest and Basic, a Digest Inform starts the session, the rest of that session needs no
/// credentials again, and nothing outside a session gets in without them.
#[tokio::test]
async fn cwmp_digest_auth() {
    let dir = tempfile::tempdir().unwrap();
    let mut c = cfg(&dir);
    c.cwmp_username = "acs".into();
    c.cwmp_password = "rahasia-dg".into();
    c.cwmp_auth_digest = true;
    let s = start(c).await.unwrap();
    let acs = format!("http://{}/", s.cwmp);
    let mut sim = SimCpe::new(0, "DGS", "http://127.0.0.1:1/cr", &acs);
    let inform = sim.inform_xml(&["2 PERIODIC".to_string()]);
    let client = billinghub_acs::sim::device_client();
    let post = |body: String| client.post(&acs).header("Content-Type", "text/xml").body(body);

    let r = post(inform.clone()).send().await.unwrap();
    assert_eq!(r.status(), 401);
    let ch: Vec<String> = r.headers().get_all("www-authenticate").iter().map(|v| v.to_str().unwrap().to_string()).collect();
    assert_eq!(ch.len(), 2, "{ch:?}");
    assert!(ch[0].starts_with("Digest ") && ch[0].contains("qop=\"auth,auth-int\""), "{ch:?}");
    assert!(ch[1].starts_with("Basic "), "{ch:?}");
    let _ = r.text().await;
    let (_, m) = billinghub_acs::cr::parse_challenge(&ch[0]);

    let wrong = billinghub_acs::cr::digest_header("acs", "salah", "POST", "/", &m);
    let r = post(inform.clone()).header("Authorization", wrong).send().await.unwrap();
    assert_eq!(r.status(), 401, "wrong Digest password");
    let _ = r.text().await;

    let good = billinghub_acs::cr::digest_header("acs", "rahasia-dg", "POST", "/", &m);
    let r = post(inform.clone()).header("Authorization", good).send().await.unwrap();
    assert_eq!(r.status(), 200, "Digest Inform accepted");
    let cookie = r.headers().get("set-cookie").and_then(|v| v.to_str().ok()).map(|v| v.split(';').next().unwrap().to_string());
    let _ = r.text().await;
    // rest of the session without Authorization: served, never 401
    let mut req = post(String::new());
    if let Some(ck) = &cookie {
        req = req.header("Cookie", ck);
    }
    let r = req.send().await.unwrap();
    assert!(r.status() == 200 || r.status() == 204, "in-session request: HTTP {}", r.status());
    let _ = r.text().await;

    // outside any session, no credentials: refused (fresh connection, no cookie)
    let r = reqwest::Client::new().post(&acs).body(String::new()).send().await.unwrap();
    assert_eq!(r.status(), 401);
    let r = reqwest::Client::new().post(&acs).header("Cookie", "bhacs=tebakan123").body(inform).send().await.unwrap();
    assert_eq!(r.status(), 401, "a made-up session cookie is not a login");

    // Basic CPEs keep working exactly as before
    let r = reqwest::Client::new().post(&acs).basic_auth("acs", Some("rahasia-dg")).body(sim.inform_xml(&["2 PERIODIC".to_string()])).send().await.unwrap();
    assert_eq!(r.status(), 200);
}

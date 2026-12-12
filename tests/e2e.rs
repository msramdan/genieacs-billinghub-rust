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
}

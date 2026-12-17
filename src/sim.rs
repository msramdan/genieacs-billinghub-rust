//! Simulated CPE (ONT) used by the integration tests and the `cpe-sim` load-test binary.
//! It speaks real CWMP over HTTP and runs a Digest-protected connection-request endpoint.

use crate::cr::parse_challenge;
use crate::soap::envelope;
use crate::util::{md5_hex, rand_hex, xml_escape};
use axum::extract::State;
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Router;
use roxmltree::{Document, Node};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, Mutex};

const NS: &str = "urn:dslforum-org:cwmp-1-0";
const ROOT: &str = "InternetGatewayDevice.";

pub struct SimCpe {
    pub oui: String,
    pub product_class: String,
    pub serial: String,
    pub manufacturer: String,
    /// path -> (value, xsd type, writable)
    pub params: BTreeMap<String, (String, String, bool)>,
    pub cr_user: String,
    pub cr_pass: String,
    pub pending_boot: bool,
    pub msg: u64,
    /// Names listed by GetParameterNames but refused by GetParameterValues (9005), like some GM220-S ONTs.
    pub unreadable: std::collections::BTreeSet<String>,
    /// Names set by SetParameterValues, in order (for tests).
    pub spv_log: Vec<String>,
}

impl SimCpe {
    pub fn new(idx: usize, serial_prefix: &str, cr_url: &str, acs_url: &str) -> Self {
        let serial = format!("{serial_prefix}{idx:06}");
        const MODELS: [(&str, &str, &str, &str); 4] = [
            ("00259E", "EG8145V5", "Huawei Technologies Co., Ltd", "V5R020C10S115"),
            ("00259E", "HG8245H5", "Huawei Technologies Co., Ltd", "V3R017C10S206"),
            ("D0608C", "F670L", "ZTE", "V9.0.10P1N12"),
            ("FC2F6B", "F663NV3a", "ZTE", "V6.0.10P6N11"),
        ];
        let (oui, pc, mf, fw) = MODELS[idx % MODELS.len()];
        let mut c = SimCpe {
            oui: oui.into(),
            product_class: pc.into(),
            serial: serial.clone(),
            manufacturer: mf.into(),
            params: BTreeMap::new(),
            cr_user: "factory".into(),
            cr_pass: "factory-secret".into(),
            pending_boot: false,
            msg: 0,
            unreadable: Default::default(),
            spv_log: Vec::new(),
        };
        let s = |c: &mut SimCpe, p: &str, v: &str, t: &str, w: bool| {
            c.params.insert(format!("{ROOT}{p}"), (v.to_string(), format!("xsd:{t}"), w));
        };
        s(&mut c, "DeviceInfo.Manufacturer", mf, "string", false);
        s(&mut c, "DeviceInfo.ManufacturerOUI", oui, "string", false);
        s(&mut c, "DeviceInfo.ProductClass", pc, "string", false);
        s(&mut c, "DeviceInfo.SerialNumber", &serial, "string", false);
        s(&mut c, "DeviceInfo.HardwareVersion", "15AD.A", "string", false);
        s(&mut c, "DeviceInfo.SoftwareVersion", fw, "string", false);
        s(&mut c, "DeviceInfo.UpTime", &(3600 + (idx as u64 * 7919) % 1_900_000).to_string(), "unsignedInt", false);
        let rx = -17.0 - ((idx * 37) % 120) as f64 / 10.0;
        s(&mut c, "WANDevice.1.X_GponInterafceConfig.RXPower", &format!("{rx:.2}"), "string", false);
        s(&mut c, "ManagementServer.URL", acs_url, "string", true);
        s(&mut c, "ManagementServer.Username", "acs", "string", true);
        s(&mut c, "ManagementServer.Password", "", "string", true);
        s(&mut c, "ManagementServer.PeriodicInformEnable", "true", "boolean", true);
        s(&mut c, "ManagementServer.PeriodicInformInterval", "86400", "unsignedInt", true);
        s(&mut c, "ManagementServer.ConnectionRequestURL", cr_url, "string", false);
        s(&mut c, "ManagementServer.ConnectionRequestUsername", "factory", "string", true);
        s(&mut c, "ManagementServer.ConnectionRequestPassword", "", "string", true);
        s(&mut c, "ManagementServer.ParameterKey", "", "string", false);
        let wan = "WANDevice.1.WANConnectionDevice.1.WANPPPConnection.1.";
        s(&mut c, &format!("{wan}Enable"), "true", "boolean", true);
        s(&mut c, &format!("{wan}Username"), &format!("pel{idx:04}@isp"), "string", true);
        s(&mut c, &format!("{wan}Password"), "", "string", true);
        s(&mut c, &format!("{wan}ConnectionStatus"), "Connected", "string", false);
        s(&mut c, &format!("{wan}ExternalIPAddress"), &format!("10.200.{}.{}", idx / 250, idx % 250 + 2), "string", false);
        s(&mut c, &format!("{wan}X_HW_VLAN"), "100", "unsignedInt", true);
        s(&mut c, &format!("{wan}Name"), "2_INTERNET_R_VID_100", "string", true);
        s(&mut c, &format!("{wan}ConnectionType"), "IP_Routed", "string", true);
        s(&mut c, &format!("{wan}NATEnabled"), "true", "boolean", true);
        s(&mut c, &format!("{wan}MACAddress"), &format!("e0:24:{:02x}:{:02x}:00:01", idx / 256 % 256, idx % 256), "string", false);
        let mgmt = "WANDevice.1.WANConnectionDevice.2.WANIPConnection.1.";
        s(&mut c, &format!("{mgmt}Enable"), "true", "boolean", true);
        s(&mut c, &format!("{mgmt}Name"), "1_TR069_R_VID_200", "string", true);
        s(&mut c, &format!("{mgmt}ConnectionType"), "IP_Routed", "string", true);
        s(&mut c, &format!("{mgmt}AddressingType"), "DHCP", "string", true);
        s(&mut c, &format!("{mgmt}ConnectionStatus"), "Connected", "string", false);
        s(&mut c, &format!("{mgmt}ExternalIPAddress"), &format!("172.16.{}.{}", idx / 250, idx % 250 + 2), "string", false);
        s(&mut c, &format!("{mgmt}NATEnabled"), "false", "boolean", true);
        s(&mut c, &format!("{mgmt}X_HW_VLAN"), "200", "unsignedInt", true);
        for (i, band) in [(1, "2.4G"), (5, "5G")] {
            let w = format!("LANDevice.1.WLANConfiguration.{i}.");
            s(&mut c, &format!("{w}Enable"), "true", "boolean", true);
            s(&mut c, &format!("{w}SSID"), &format!("WIFI-{serial}-{band}"), "string", true);
            s(&mut c, &format!("{w}KeyPassphrase"), "", "string", true);
            s(&mut c, &format!("{w}Channel"), if i == 1 { "6" } else { "36" }, "unsignedInt", true);
            s(&mut c, &format!("{w}TotalAssociations"), &((idx * 7 + i) % 9).to_string(), "unsignedInt", false);
        }
        let hosts = [("android-phone", "WiFi"), ("LAPTOP-KASIR", "Ethernet"), ("iPhone", "WiFi")];
        let nh = 1 + idx % 3;
        s(&mut c, "LANDevice.1.Hosts.HostNumberOfEntries", &nh.to_string(), "unsignedInt", false);
        for (h, (name, iface)) in hosts.iter().enumerate().take(nh) {
            let p = format!("LANDevice.1.Hosts.Host.{}.", h + 1);
            s(&mut c, &format!("{p}HostName"), name, "string", false);
            s(&mut c, &format!("{p}IPAddress"), &format!("192.168.100.{}", 10 + h), "string", false);
            s(&mut c, &format!("{p}MACAddress"), &format!("aa:bb:cc:{:02x}:00:{:02x}", idx % 256, h + 1), "string", false);
            s(&mut c, &format!("{p}InterfaceType"), iface, "string", false);
            s(&mut c, &format!("{p}Active"), "true", "boolean", false);
        }
        c
    }

    pub fn value(&self, path: &str) -> Option<String> {
        self.params.get(path).map(|v| v.0.clone())
    }

    fn objects(&self) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        for p in self.params.keys() {
            let mut idx = 0;
            while let Some(pos) = p[idx..].find('.') {
                idx += pos + 1;
                if idx < p.len() {
                    out.insert(p[..idx].to_string());
                }
            }
        }
        out
    }

    pub fn inform_xml(&mut self, events: &[String]) -> String {
        self.msg += 1;
        let ev: String = events
            .iter()
            .map(|e| format!("<EventStruct><EventCode>{}</EventCode><CommandKey></CommandKey></EventStruct>", xml_escape(e)))
            .collect();
        let keys = [
            "DeviceInfo.HardwareVersion",
            "DeviceInfo.SoftwareVersion",
            "ManagementServer.ConnectionRequestURL",
            "ManagementServer.ParameterKey",
            "WANDevice.1.WANConnectionDevice.1.WANPPPConnection.1.ExternalIPAddress",
        ];
        let pl: String = keys
            .iter()
            .filter_map(|k| {
                let p = format!("{ROOT}{k}");
                self.params.get(&p).map(|(v, t, _)| {
                    format!(
                        r#"<ParameterValueStruct><Name>{p}</Name><Value xsi:type="{t}">{}</Value></ParameterValueStruct>"#,
                        xml_escape(v)
                    )
                })
            })
            .collect();
        let body = format!(
            concat!(
                "<cwmp:Inform><DeviceId><Manufacturer>{}</Manufacturer><OUI>{}</OUI><ProductClass>{}</ProductClass>",
                "<SerialNumber>{}</SerialNumber></DeviceId><Event soap-enc:arrayType=\"cwmp:EventStruct[{}]\">{}</Event>",
                "<MaxEnvelopes>1</MaxEnvelopes><CurrentTime>{}</CurrentTime><RetryCount>0</RetryCount>",
                "<ParameterList soap-enc:arrayType=\"cwmp:ParameterValueStruct[{}]\">{}</ParameterList></cwmp:Inform>"
            ),
            xml_escape(&self.manufacturer),
            self.oui,
            self.product_class,
            self.serial,
            events.len(),
            ev,
            chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S"),
            keys.len(),
            pl
        );
        envelope(NS, &self.msg.to_string(), &body)
    }

    fn fault(id: &str, code: u32, msg: &str) -> String {
        envelope(
            NS,
            id,
            &format!(
                "<soap-env:Fault><faultcode>Client</faultcode><faultstring>CWMP fault</faultstring><detail><cwmp:Fault><FaultCode>{code}</FaultCode><FaultString>{msg}</FaultString></cwmp:Fault></detail></soap-env:Fault>"
            ),
        )
    }

    fn pv_list(&self, names: &[String]) -> String {
        let items: String = names
            .iter()
            .map(|n| {
                let (v, t, _) = &self.params[n];
                format!(r#"<ParameterValueStruct><Name>{n}</Name><Value xsi:type="{t}">{}</Value></ParameterValueStruct>"#, xml_escape(v))
            })
            .collect();
        format!(r#"<ParameterList soap-enc:arrayType="cwmp:ParameterValueStruct[{}]">{items}</ParameterList>"#, names.len())
    }

    /// Handle an ACS request. Returns the response envelope.
    pub fn handle(&mut self, xml: &str) -> String {
        let doc = match Document::parse(xml) {
            Ok(d) => d,
            Err(_) => return Self::fault("0", 9000, "Malformed"),
        };
        let txt = |n: Node| n.text().unwrap_or("").trim().to_string();
        let id = doc
            .descendants()
            .find(|n| n.is_element() && n.tag_name().name() == "ID")
            .map(txt)
            .unwrap_or_else(|| "0".into());
        let Some(body) = doc.descendants().find(|n| n.is_element() && n.tag_name().name() == "Body") else {
            return Self::fault(&id, 9000, "No body");
        };
        let Some(m) = body.children().find(|n| n.is_element()) else { return Self::fault(&id, 9000, "Empty") };
        let find = |n: Node, name: &str| n.descendants().find(|c| c.is_element() && c.tag_name().name() == name).map(txt).unwrap_or_default();
        match m.tag_name().name() {
            "GetParameterValues" => {
                let mut names = Vec::new();
                for s in m.descendants().filter(|c| c.is_element() && c.tag_name().name() == "string") {
                    let n = txt(s);
                    if n.ends_with('.') || n.is_empty() {
                        let pre = if n.is_empty() { ROOT.to_string() } else { n.clone() };
                        let found: Vec<String> = self.params.keys().filter(|k| k.starts_with(&pre)).cloned().collect();
                        if found.is_empty() {
                            return Self::fault(&id, 9005, "Invalid parameter name");
                        }
                        names.extend(found);
                    } else if self.params.contains_key(&n) && !self.unreadable.contains(&n) {
                        names.push(n);
                    } else {
                        return Self::fault(&id, 9005, "Invalid parameter name");
                    }
                }
                envelope(NS, &id, &format!("<cwmp:GetParameterValuesResponse>{}</cwmp:GetParameterValuesResponse>", self.pv_list(&names)))
            }
            "GetParameterNames" => {
                let mut path = find(m, "ParameterPath");
                if path.is_empty() {
                    path = ROOT.into();
                }
                let next = matches!(find(m, "NextLevel").as_str(), "true" | "1");
                let mut out: Vec<(String, bool)> = Vec::new();
                if !path.ends_with('.') {
                    match self.params.get(&path) {
                        Some((_, _, w)) => out.push((path.clone(), *w)),
                        None => return Self::fault(&id, 9005, "Invalid parameter name"),
                    }
                } else {
                    let objs = self.objects();
                    if !objs.contains(&path) {
                        return Self::fault(&id, 9005, "Invalid parameter name");
                    }
                    let depth = path.matches('.').count();
                    for o in objs.iter().filter(|o| o.starts_with(&path) && *o != &path) {
                        if !next || o.matches('.').count() == depth + 1 {
                            out.push((o.clone(), false));
                        }
                    }
                    for (k, (_, _, w)) in self.params.iter().filter(|(k, _)| k.starts_with(&path)) {
                        if !next || k.matches('.').count() == depth {
                            out.push((k.clone(), *w));
                        }
                    }
                }
                let items: String = out
                    .iter()
                    .map(|(n, w)| format!("<ParameterInfoStruct><Name>{n}</Name><Writable>{}</Writable></ParameterInfoStruct>", *w as u8))
                    .collect();
                envelope(
                    NS,
                    &id,
                    &format!(r#"<cwmp:GetParameterNamesResponse><ParameterList soap-enc:arrayType="cwmp:ParameterInfoStruct[{}]">{items}</ParameterList></cwmp:GetParameterNamesResponse>"#, out.len()),
                )
            }
            "SetParameterValues" => {
                let mut sets = Vec::new();
                for pv in m.descendants().filter(|c| c.is_element() && c.tag_name().name() == "ParameterValueStruct") {
                    let n = find(pv, "Name");
                    let v = find(pv, "Value");
                    match self.params.get(&n) {
                        None => return Self::fault(&id, 9005, "Invalid parameter name"),
                        Some((_, _, false)) => return Self::fault(&id, 9008, "Attempt to set a non-writable parameter"),
                        Some(_) => sets.push((n, v)),
                    }
                }
                for (n, v) in sets {
                    self.spv_log.push(n.clone());
                    if n.ends_with("ManagementServer.ConnectionRequestUsername") {
                        self.cr_user = v.clone();
                    }
                    if n.ends_with("ManagementServer.ConnectionRequestPassword") {
                        self.cr_pass = v.clone();
                    }
                    if let Some(e) = self.params.get_mut(&n) {
                        e.0 = v;
                    }
                }
                envelope(NS, &id, "<cwmp:SetParameterValuesResponse><Status>0</Status></cwmp:SetParameterValuesResponse>")
            }
            "AddObject" => {
                let obj = find(m, "ObjectName");
                let og: Vec<&str> = obj.trim_end_matches('.').split('.').collect();
                // direct leaves of any existing instance of the same object type (numbers act as wildcards)
                let matches = |k: &str| -> Option<(bool, u32, String)> {
                    let ks: Vec<&str> = k.split('.').collect();
                    if ks.len() != og.len() + 2 {
                        return None;
                    }
                    let mut same_parent = true;
                    for (a, b) in og.iter().zip(&ks) {
                        if a != b {
                            if a.parse::<u32>().is_ok() && b.parse::<u32>().is_ok() {
                                same_parent = false;
                            } else {
                                return None;
                            }
                        }
                    }
                    let inst = ks[og.len()].parse().ok()?;
                    Some((same_parent, inst, ks[og.len() + 1].to_string()))
                };
                let mut max = 0u32;
                let mut template: std::collections::BTreeMap<String, (String, bool)> = Default::default();
                for (k, v) in &self.params {
                    if let Some((same, inst, leaf)) = matches(k) {
                        if same {
                            max = max.max(inst);
                        }
                        template.entry(leaf).or_insert((v.1.clone(), v.2));
                    }
                }
                if template.is_empty() && !self.objects().contains(&obj) {
                    return Self::fault(&id, 9005, "Invalid parameter name");
                }
                let n = max.max(self.params.keys().filter_map(|k| k.strip_prefix(&obj)?.split('.').next()?.parse::<u32>().ok()).max().unwrap_or(0)) + 1;
                if template.is_empty() {
                    template.insert("Enable".into(), ("xsd:boolean".into(), true));
                }
                for (leaf, (t, w)) in template {
                    let v = match t.as_str() {
                        "xsd:boolean" => "false",
                        "xsd:unsignedInt" | "xsd:int" => "0",
                        _ => "",
                    };
                    self.params.insert(format!("{obj}{n}.{leaf}"), (v.to_string(), t, w));
                }
                envelope(NS, &id, &format!("<cwmp:AddObjectResponse><InstanceNumber>{n}</InstanceNumber><Status>0</Status></cwmp:AddObjectResponse>"))
            }
            "DeleteObject" => {
                let obj = find(m, "ObjectName");
                let before = self.params.len();
                self.params.retain(|k, _| !k.starts_with(&obj));
                if before == self.params.len() {
                    return Self::fault(&id, 9005, "Invalid parameter name");
                }
                envelope(NS, &id, "<cwmp:DeleteObjectResponse><Status>0</Status></cwmp:DeleteObjectResponse>")
            }
            "Reboot" => {
                self.pending_boot = true;
                envelope(NS, &id, "<cwmp:RebootResponse></cwmp:RebootResponse>")
            }
            "FactoryReset" => envelope(NS, &id, "<cwmp:FactoryResetResponse></cwmp:FactoryResetResponse>"),
            "Download" => envelope(
                NS,
                &id,
                "<cwmp:DownloadResponse><Status>1</Status><StartTime>0001-01-01T00:00:00Z</StartTime><CompleteTime>0001-01-01T00:00:00Z</CompleteTime></cwmp:DownloadResponse>",
            ),
            _ => Self::fault(&id, 9000, "Method not supported"),
        }
    }
}

#[derive(Default)]
pub struct SimStats {
    pub sessions: AtomicU64,
    pub errors: AtomicU64,
    pub rpcs: AtomicU64,
    pub total_ms: AtomicU64,
    pub max_ms: AtomicU64,
    pub crs: AtomicU64,
}

/// HTTP client for one simulated device: a single pooled connection, closed shortly after the session ends.
pub fn device_client() -> reqwest::Client {
    reqwest::Client::builder()
        .pool_max_idle_per_host(1)
        .pool_idle_timeout(Duration::from_millis(1500))
        .build()
        .expect("http client")
}

/// One full CWMP session (Inform .. 204). Returns the number of RPCs handled.
/// `client` should be the device's own client (see `device_client`): like a real CPE the whole session then runs
/// over one keep-alive TCP connection, which ACSs that bind a session to the socket (GenieACS) rely on.
pub async fn run_session(cpe: &Arc<Mutex<SimCpe>>, client: &reqwest::Client, acs: &str, events: &[String]) -> anyhow::Result<u32> {
    let (inform, auth) = {
        let mut c = cpe.lock().await;
        let get = |k: &str| c.params.iter().find(|(p, _)| p.ends_with(k)).map(|(_, v)| v.0.clone()).unwrap_or_default();
        // like a real CPE: ManagementServer.Username / Password as HTTP Basic credentials when a password is set
        let (u, p) = (get("ManagementServer.Username"), get("ManagementServer.Password"));
        (c.inform_xml(events), (!p.is_empty()).then_some((u, p)))
    };
    let with_auth = |r: reqwest::RequestBuilder| match &auth {
        Some((u, p)) => r.basic_auth(u, Some(p)),
        None => r,
    };
    let r = with_auth(client.post(acs).header(header::CONTENT_TYPE, "text/xml").body(inform)).send().await?;
    if !r.status().is_success() {
        anyhow::bail!("Inform rejected: HTTP {}", r.status());
    }
    let cookie = r
        .headers()
        .get(header::SET_COOKIE)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(';').next())
        .map(String::from);
    let _ = r.text().await?;
    let mut body = String::new();
    let mut n = 0u32;
    loop {
        let mut req = with_auth(client.post(acs).header(header::CONTENT_TYPE, "text/xml").body(body.clone()));
        if let Some(c) = &cookie {
            req = req.header(header::COOKIE, c);
        }
        let r = req.send().await?;
        if r.status() == StatusCode::NO_CONTENT {
            break;
        }
        if !r.status().is_success() {
            anyhow::bail!("ACS answered HTTP {}", r.status());
        }
        let txt = r.text().await?;
        if txt.trim().is_empty() {
            break;
        }
        n += 1;
        body = cpe.lock().await.handle(&txt);
        if n > 5000 {
            anyhow::bail!("runaway session");
        }
    }
    Ok(n)
}

#[derive(Clone)]
struct CrState {
    cpe: Arc<Mutex<SimCpe>>,
    tx: mpsc::UnboundedSender<()>,
    nonce: String,
    stats: Arc<SimStats>,
}

async fn cr_handler(State(st): State<CrState>, uri: axum::http::Uri, headers: HeaderMap) -> Response {
    let (user, pass) = {
        let c = st.cpe.lock().await;
        (c.cr_user.clone(), c.cr_pass.clone())
    };
    let challenge = || {
        (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, format!(r#"Digest realm="BHSim", nonce="{}", qop="auth", algorithm="MD5""#, st.nonce))],
        )
            .into_response()
    };
    let Some(auth) = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()) else { return challenge() };
    let (scheme, m) = parse_challenge(auth);
    if scheme != "digest" {
        return challenge();
    }
    let g = |k: &str| m.get(k).cloned().unwrap_or_default();
    let ha1 = md5_hex(&format!("{}:BHSim:{}", g("username"), pass));
    let ha2 = md5_hex(&format!("GET:{}", g("uri")));
    let expect = if m.contains_key("qop") {
        md5_hex(&format!("{ha1}:{}:{}:{}:{}:{ha2}", g("nonce"), g("nc"), g("cnonce"), g("qop")))
    } else {
        md5_hex(&format!("{ha1}:{}:{ha2}", g("nonce")))
    };
    let uri_ok = g("uri") == uri.path() || g("uri").starts_with(uri.path());
    if g("username") == user && g("nonce") == st.nonce && g("response") == expect && uri_ok {
        st.stats.crs.fetch_add(1, Ordering::Relaxed);
        let _ = st.tx.send(());
        StatusCode::OK.into_response()
    } else {
        challenge()
    }
}

/// Run a simulated device forever: bootstrap, periodic informs and connection requests.
pub async fn run_device(
    cpe: Arc<Mutex<SimCpe>>,
    cr_listener: TcpListener,
    client: reqwest::Client,
    acs: String,
    interval: Duration,
    stats: Arc<SimStats>,
) {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let st = CrState { cpe: cpe.clone(), tx, nonce: rand_hex(8), stats: stats.clone() };
    let router = Router::new().fallback(cr_handler).with_state(st);
    tokio::spawn(async move {
        let _ = axum::serve(cr_listener, router).await;
    });
    let mut events: Vec<String> = vec!["0 BOOTSTRAP".into(), "1 BOOT".into()];
    loop {
        let t0 = Instant::now();
        match run_session(&cpe, &client, &acs, &events).await {
            Ok(n) => {
                let ms = t0.elapsed().as_millis() as u64;
                stats.sessions.fetch_add(1, Ordering::Relaxed);
                stats.rpcs.fetch_add(n as u64, Ordering::Relaxed);
                stats.total_ms.fetch_add(ms, Ordering::Relaxed);
                stats.max_ms.fetch_max(ms, Ordering::Relaxed);
            }
            Err(e) => {
                let n = stats.errors.fetch_add(1, Ordering::Relaxed);
                if n < 10 || n % 500 == 0 {
                    eprintln!("session error #{}: {e:#}", n + 1);
                }
            }
        }
        let boot = std::mem::take(&mut cpe.lock().await.pending_boot);
        if boot {
            events = vec!["1 BOOT".into(), "M Reboot".into()];
            continue;
        }
        tokio::select! {
            _ = tokio::time::sleep(interval) => events = vec!["2 PERIODIC".into()],
            r = rx.recv() => {
                if r.is_none() { return; }
                events = vec!["6 CONNECTION REQUEST".into()];
            }
        }
    }
}

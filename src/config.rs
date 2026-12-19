use serde::Deserialize;

/// Runtime configuration. Loaded from a TOML file, then overridden by `BH_*` env vars.
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct Config {
    /// SQLite database file.
    pub db_path: String,
    pub cwmp_listen: String,
    pub nbi_listen: String,
    pub ui_listen: String,
    pub fs_listen: String,
    /// Directory holding firmware files served by the FS listener.
    pub files_dir: String,
    /// Public base URL of the FS listener, used in Download RPCs (e.g. http://acs.example.com:7567).
    pub fs_url: String,

    /// First admin account, created when the user table is empty. Afterwards users are
    /// managed from the UI (Pengguna page).
    pub admin_username: String,
    pub admin_password: String,

    /// NBI HTTP Basic auth. Empty username = NBI open (GenieACS default behaviour).
    pub nbi_username: String,
    pub nbi_password: String,
    /// NBI clients allowed without Basic auth (exact IP or IPv4 CIDR), e.g. the billing server.
    /// Same idea as the nginx `satisfy any` setup used in front of GenieACS. Empty = everyone needs auth.
    pub nbi_allow_ips: Vec<String>,

    /// CWMP HTTP Basic auth required from CPEs. Empty username = no auth.
    pub cwmp_username: String,
    pub cwmp_password: String,
    /// Push cwmp_username/password to CPEs but also accept CPEs that send no / other credentials, like GenieACS
    /// without `cwmp.auth`. Used after migrating from GenieACS so not-yet-provisioned CPEs are not locked out.
    pub cwmp_auth_optional: bool,
    /// Also offer / accept HTTP Digest for CWMP auth, like GenieACS over plain HTTP. Off by default: some CPE
    /// firmwares pick Digest when offered and get it wrong, so turning it on can lock out CPEs that log in fine
    /// with Basic today. false = Basic-only challenge (behaviour before 0.1.5).
    pub cwmp_auth_digest: bool,

    /// Pushed to <root>ManagementServer.URL on bootstrap when set (domain migration).
    pub acs_url: String,
    /// Pushed to ConnectionRequestUsername/Password on bootstrap when set,
    /// so the ACS always knows the credentials needed to summon the CPE.
    pub cr_username: String,
    pub cr_password: String,
    /// Pushed to PeriodicInformInterval (and PeriodicInformEnable=true) when > 0.
    pub periodic_inform_interval: u32,

    /// Full parameter discovery (GetParameterNames + GetParameterValues) on first contact / BOOTSTRAP.
    pub refresh_on_bootstrap: bool,
    /// Refresh the summary subtrees at most every N seconds (0 = never).
    pub summary_refresh_secs: i64,
    /// Re-read fast-changing values (optical power, temperature, uptime, WAN IP, WiFi client count, LAN
    /// hosts) at most every N seconds (0 = off). GenieACS re-read them on every inform.
    pub live_refresh_secs: i64,
    /// Look for new / gone LAN hosts and WiFi clients (GetParameterNames) at most every N seconds (0 = off).
    pub hosts_refresh_secs: i64,
    /// Summary subtrees, relative to the data-model root ("InternetGatewayDevice." / "Device.").
    pub summary_igd: Vec<String>,
    pub summary_tr181: Vec<String>,

    /// Idle CWMP session timeout.
    pub session_timeout_secs: u64,
    /// HTTP timeout for connection requests.
    pub cr_timeout_ms: u64,
    /// Default wait for NBI task completion when `timeout` is not given.
    pub task_wait_ms: u64,
    /// Number of finished tasks kept in history.
    pub task_history_keep: i64,
    /// Faults older than this many days are pruned.
    pub fault_keep_days: i64,
    /// Parameter names per GetParameterValues RPC during discovery.
    pub gpv_chunk: usize,

    /// VPN L2TP menu: router list written here (routers.conf), applied by the root helper
    /// `billinghub-l2tp` (systemd path unit). Empty = "<directory of db_path>/l2tp".
    pub l2tp_dir: String,
    /// Status written by the helper (server, peers/<name>).
    pub l2tp_run_dir: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            db_path: "billinghub-acs.db".into(),
            cwmp_listen: "0.0.0.0:7547".into(),
            nbi_listen: "0.0.0.0:7557".into(),
            ui_listen: "0.0.0.0:3000".into(),
            fs_listen: "0.0.0.0:7567".into(),
            files_dir: "files".into(),
            fs_url: String::new(),
            admin_username: "admin".into(),
            admin_password: "admin".into(),
            nbi_username: String::new(),
            nbi_password: String::new(),
            nbi_allow_ips: Vec::new(),
            cwmp_username: String::new(),
            cwmp_password: String::new(),
            cwmp_auth_optional: false,
            cwmp_auth_digest: false,
            acs_url: String::new(),
            cr_username: String::new(),
            cr_password: String::new(),
            periodic_inform_interval: 0,
            refresh_on_bootstrap: true,
            summary_refresh_secs: 3600,
            live_refresh_secs: 180,
            hosts_refresh_secs: 900,
            summary_igd: vec![
                "DeviceInfo.".into(),
                "ManagementServer.".into(),
                "WANDevice.1.WANConnectionDevice.".into(),
                // vendor PON objects: RX power / transceiver temperature (X_GponInterafceConfig, X_CT-COM_Epon..)
                "WANDevice.1.X_".into(),
                "LANDevice.1.WLANConfiguration.".into(),
                "LANDevice.1.Hosts.".into(),
            ],
            summary_tr181: vec![
                "DeviceInfo.".into(),
                "ManagementServer.".into(),
                "PPP.Interface.".into(),
                "IP.Interface.".into(),
                "WiFi.SSID.".into(),
                "WiFi.AccessPoint.".into(),
                "Hosts.".into(),
            ],
            session_timeout_secs: 30,
            cr_timeout_ms: 5000,
            task_wait_ms: 3000,
            task_history_keep: 5000,
            fault_keep_days: 7,
            gpv_chunk: 200,
            l2tp_dir: String::new(),
            l2tp_run_dir: "/run/billinghub-l2tp".into(),
        }
    }
}

impl Config {
    pub fn load(path: Option<&str>) -> anyhow::Result<Self> {
        let mut cfg = match path {
            Some(p) if std::path::Path::new(p).exists() => {
                let txt = std::fs::read_to_string(p)?;
                toml::from_str(&txt)?
            }
            Some(p) => anyhow::bail!("config file not found: {p}"),
            None => Config::default(),
        };
        cfg.apply_env();
        Ok(cfg)
    }

    fn apply_env(&mut self) {
        let s = |k: &str, v: &mut String| {
            if let Ok(x) = std::env::var(k) {
                *v = x;
            }
        };
        s("BH_DB_PATH", &mut self.db_path);
        s("BH_CWMP_LISTEN", &mut self.cwmp_listen);
        s("BH_NBI_LISTEN", &mut self.nbi_listen);
        s("BH_UI_LISTEN", &mut self.ui_listen);
        s("BH_FS_LISTEN", &mut self.fs_listen);
        s("BH_FILES_DIR", &mut self.files_dir);
        s("BH_FS_URL", &mut self.fs_url);
        s("BH_ADMIN_USERNAME", &mut self.admin_username);
        s("BH_ADMIN_PASSWORD", &mut self.admin_password);
        s("BH_NBI_USERNAME", &mut self.nbi_username);
        s("BH_NBI_PASSWORD", &mut self.nbi_password);
        s("BH_CWMP_USERNAME", &mut self.cwmp_username);
        s("BH_CWMP_PASSWORD", &mut self.cwmp_password);
        s("BH_ACS_URL", &mut self.acs_url);
        s("BH_CR_USERNAME", &mut self.cr_username);
        s("BH_CR_PASSWORD", &mut self.cr_password);
        s("BH_L2TP_DIR", &mut self.l2tp_dir);
        s("BH_L2TP_RUN_DIR", &mut self.l2tp_run_dir);
        if let Ok(v) = std::env::var("BH_NBI_ALLOW_IPS") {
            self.nbi_allow_ips = v.split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect();
        }
        if let Ok(v) = std::env::var("BH_PERIODIC_INFORM_INTERVAL") {
            if let Ok(n) = v.parse() {
                self.periodic_inform_interval = n;
            }
        }
    }

    /// Directory of the VPN L2TP router list.
    pub fn l2tp_dir(&self) -> std::path::PathBuf {
        if !self.l2tp_dir.is_empty() {
            return self.l2tp_dir.clone().into();
        }
        let db = std::path::Path::new(&self.db_path);
        db.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(std::path::Path::new(".")).join("l2tp")
    }

    pub fn summary_prefixes(&self, root: &str) -> Vec<String> {
        let list = if root == "Device." { &self.summary_tr181 } else { &self.summary_igd };
        list.iter().map(|p| format!("{root}{p}")).collect()
    }
}

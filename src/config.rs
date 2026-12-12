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

    /// Admin UI login.
    pub admin_username: String,
    pub admin_password: String,

    /// NBI HTTP Basic auth. Empty username = NBI open (GenieACS default behaviour).
    pub nbi_username: String,
    pub nbi_password: String,

    /// CWMP HTTP Basic auth required from CPEs. Empty username = no auth.
    pub cwmp_username: String,
    pub cwmp_password: String,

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
            cwmp_username: String::new(),
            cwmp_password: String::new(),
            acs_url: String::new(),
            cr_username: String::new(),
            cr_password: String::new(),
            periodic_inform_interval: 0,
            refresh_on_bootstrap: true,
            summary_refresh_secs: 3600,
            summary_igd: vec![
                "DeviceInfo.".into(),
                "ManagementServer.".into(),
                "WANDevice.1.WANConnectionDevice.".into(),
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
        if let Ok(v) = std::env::var("BH_PERIODIC_INFORM_INTERVAL") {
            if let Ok(n) = v.parse() {
                self.periodic_inform_interval = n;
            }
        }
    }

    /// Fingerprint of the provisioning values; devices are re-provisioned when it changes.
    pub fn provision_hash(&self) -> String {
        if self.cr_username.is_empty() && self.acs_url.is_empty() && self.periodic_inform_interval == 0 {
            return String::new();
        }
        crate::util::md5_hex(&format!(
            "{}|{}|{}|{}",
            self.acs_url, self.cr_username, self.cr_password, self.periodic_inform_interval
        ))
    }

    /// (name, value, type) set on bootstrap / when provisioning values change.
    pub fn provision_values(&self, root: &str) -> Vec<(String, String, String)> {
        let mut v = Vec::new();
        let ms = format!("{root}ManagementServer.");
        if !self.cr_username.is_empty() {
            v.push((format!("{ms}ConnectionRequestUsername"), self.cr_username.clone(), "xsd:string".into()));
            v.push((format!("{ms}ConnectionRequestPassword"), self.cr_password.clone(), "xsd:string".into()));
        }
        if self.periodic_inform_interval > 0 {
            v.push((format!("{ms}PeriodicInformEnable"), "true".into(), "xsd:boolean".into()));
            v.push((
                format!("{ms}PeriodicInformInterval"),
                self.periodic_inform_interval.to_string(),
                "xsd:unsignedInt".into(),
            ));
        }
        if !self.acs_url.is_empty() {
            v.push((format!("{ms}URL"), self.acs_url.clone(), "xsd:string".into()));
        }
        v
    }

    pub fn summary_prefixes(&self, root: &str) -> Vec<String> {
        let list = if root == "Device." { &self.summary_tr181 } else { &self.summary_igd };
        list.iter().map(|p| format!("{root}{p}")).collect()
    }
}

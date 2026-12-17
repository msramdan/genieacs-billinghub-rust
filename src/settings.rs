//! Runtime-editable settings. Defaults come from config.toml / BH_* env; values saved from the
//! admin UI are stored in the `settings` table and take precedence.

use crate::config::Config;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Settings {
    /// Public host/domain shown in the UI (ACS URL hint, NBI URL). Empty = browser host.
    pub public_host: String,
    pub acs_url: String,
    pub cr_username: String,
    pub cr_password: String,
    pub periodic_inform_interval: u32,
    pub nbi_username: String,
    pub nbi_password: String,
    pub cwmp_username: String,
    pub cwmp_password: String,
}

pub const KEYS: &[&str] = &[
    "publicHost",
    "acsUrl",
    "crUsername",
    "crPassword",
    "periodicInformInterval",
    "nbiUsername",
    "nbiPassword",
    "cwmpUsername",
    "cwmpPassword",
];

impl Settings {
    pub fn from_config(c: &Config) -> Self {
        Self {
            public_host: String::new(),
            acs_url: c.acs_url.clone(),
            cr_username: c.cr_username.clone(),
            cr_password: c.cr_password.clone(),
            periodic_inform_interval: c.periodic_inform_interval,
            nbi_username: c.nbi_username.clone(),
            nbi_password: c.nbi_password.clone(),
            cwmp_username: c.cwmp_username.clone(),
            cwmp_password: c.cwmp_password.clone(),
        }
    }

    /// Apply stored key/value overrides.
    pub fn apply(&mut self, kv: &HashMap<String, String>) {
        for (k, v) in kv {
            match k.as_str() {
                "publicHost" => self.public_host = v.clone(),
                "acsUrl" => self.acs_url = v.clone(),
                "crUsername" => self.cr_username = v.clone(),
                "crPassword" => self.cr_password = v.clone(),
                "periodicInformInterval" => self.periodic_inform_interval = v.parse().unwrap_or(0),
                "nbiUsername" => self.nbi_username = v.clone(),
                "nbiPassword" => self.nbi_password = v.clone(),
                "cwmpUsername" => self.cwmp_username = v.clone(),
                "cwmpPassword" => self.cwmp_password = v.clone(),
                _ => {}
            }
        }
    }

    pub fn get(&self, key: &str) -> Option<String> {
        Some(match key {
            "publicHost" => self.public_host.clone(),
            "acsUrl" => self.acs_url.clone(),
            "crUsername" => self.cr_username.clone(),
            "crPassword" => self.cr_password.clone(),
            "periodicInformInterval" => self.periodic_inform_interval.to_string(),
            "nbiUsername" => self.nbi_username.clone(),
            "nbiPassword" => self.nbi_password.clone(),
            "cwmpUsername" => self.cwmp_username.clone(),
            "cwmpPassword" => self.cwmp_password.clone(),
            _ => return None,
        })
    }

    /// Fingerprint of the provisioning values; devices are re-provisioned when it changes.
    pub fn provision_hash(&self) -> String {
        if self.cr_username.is_empty() && self.acs_url.is_empty() && self.periodic_inform_interval == 0 && self.cwmp_username.is_empty() {
            return String::new();
        }
        crate::util::md5_hex(&format!(
            "{}|{}|{}|{}|{}|{}",
            self.acs_url, self.cr_username, self.cr_password, self.periodic_inform_interval, self.cwmp_username, self.cwmp_password
        ))
    }

    /// (name, value, type) set on bootstrap, when provisioning values change and once a day (like the
    /// GenieACS `inform` provision: ACS URL, ACS username/password, connection-request credentials, periodic
    /// inform). MikroTik gets no connection-request credentials (GenieACS skipped them too).
    pub fn provision_values(&self, root: &str, mikrotik: bool) -> Vec<(String, String, String)> {
        let mut v = Vec::new();
        let ms = format!("{root}ManagementServer.");
        if !self.cwmp_username.is_empty() {
            // the credentials the CPE already authenticates with; re-set so a reset CPE gets them back
            v.push((format!("{ms}Username"), self.cwmp_username.clone(), "xsd:string".into()));
            v.push((format!("{ms}Password"), self.cwmp_password.clone(), "xsd:string".into()));
        }
        if !self.cr_username.is_empty() && !mikrotik {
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
}

/// DHCP option 43 value (TR-069 vendor sub-option 1 = ACS URL) in MikroTik hex form.
pub fn option43_hex(url: &str) -> String {
    let b = url.as_bytes();
    if b.is_empty() || b.len() > 255 {
        return String::new();
    }
    let mut s = format!("0x01{:02x}", b.len());
    for c in b {
        s.push_str(&format!("{c:02x}"));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn option43_matches_known_value() {
        // value deployed on a production MikroTik for http://glosindo.acspro.my.id:7547
        assert_eq!(
            option43_hex("http://glosindo.acspro.my.id:7547"),
            "0x0121687474703a2f2f676c6f73696e646f2e61637370726f2e6d792e69643a37353437"
        );
    }
    #[test]
    fn overrides() {
        let mut s = Settings::from_config(&Config::default());
        s.apply(&HashMap::from([("crUsername".to_string(), "x".to_string()), ("periodicInformInterval".into(), "300".into())]));
        assert_eq!(s.cr_username, "x");
        assert_eq!(s.provision_values("Device.", false).len(), 4);
    }
}

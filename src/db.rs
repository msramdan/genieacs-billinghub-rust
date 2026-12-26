use parking_lot::Mutex;
use rusqlite::{params, params_from_iter, Connection, OptionalExtension};
use serde::Serialize;
use serde_json::Value;
use std::collections::{HashMap, HashSet};

/// SQLite storage. A single connection guarded by a mutex: every operation is short,
/// and WAL mode keeps readers (sqlite3 CLI, backups) from blocking.
pub struct Db {
    conn: Mutex<Connection>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct DeviceRow {
    pub id: String,
    pub oui: String,
    pub product_class: String,
    pub serial: String,
    pub manufacturer: String,
    pub registered: i64,
    pub last_inform: i64,
    pub last_boot: i64,
    pub last_bootstrap: i64,
    pub last_summary: i64,
    pub ip: String,
    pub root: String,
    pub tags: Vec<String>,
    pub provisioned: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct ParamRow {
    pub path: String,
    pub value: Option<String>,
    #[serde(rename = "type")]
    pub typ: String,
    pub writable: Option<bool>,
    pub object: bool,
    pub ts: i64,
}

#[derive(Clone, Debug, Serialize)]
pub struct TaskRow {
    pub id: i64,
    pub device_id: String,
    pub name: String,
    pub payload: Value,
    pub status: String,
    pub created: i64,
    pub updated: i64,
    pub fault: Option<Value>,
}

#[derive(Clone, Debug, Serialize)]
pub struct FaultRow {
    pub id: i64,
    pub device_id: String,
    pub channel: String,
    pub code: String,
    pub message: String,
    pub detail: String,
    pub ts: i64,
}

pub struct InformInfo<'a> {
    pub id: &'a str,
    pub oui: &'a str,
    pub product_class: &'a str,
    pub serial: &'a str,
    pub manufacturer: &'a str,
    pub ip: &'a str,
    pub root: &'a str,
    pub boot: bool,
    pub bootstrap: bool,
    pub now: i64,
}

const SCHEMA: &str = r#"
PRAGMA journal_mode=WAL;
PRAGMA synchronous=NORMAL;
PRAGMA busy_timeout=5000;
PRAGMA cache_size=-16000;
PRAGMA temp_store=MEMORY;
CREATE TABLE IF NOT EXISTS devices(
  id TEXT PRIMARY KEY,
  oui TEXT NOT NULL DEFAULT '',
  product_class TEXT NOT NULL DEFAULT '',
  serial TEXT NOT NULL DEFAULT '',
  manufacturer TEXT NOT NULL DEFAULT '',
  registered INTEGER NOT NULL DEFAULT 0,
  last_inform INTEGER NOT NULL DEFAULT 0,
  last_boot INTEGER NOT NULL DEFAULT 0,
  last_bootstrap INTEGER NOT NULL DEFAULT 0,
  last_summary INTEGER NOT NULL DEFAULT 0,
  ip TEXT NOT NULL DEFAULT '',
  root TEXT NOT NULL DEFAULT 'InternetGatewayDevice.',
  tags TEXT NOT NULL DEFAULT '[]',
  provisioned TEXT NOT NULL DEFAULT ''
);
CREATE INDEX IF NOT EXISTS devices_serial ON devices(serial);
CREATE INDEX IF NOT EXISTS devices_last_inform ON devices(last_inform);
CREATE TABLE IF NOT EXISTS params(
  device_id TEXT NOT NULL,
  path TEXT NOT NULL,
  value TEXT,
  type TEXT NOT NULL DEFAULT 'xsd:string',
  writable INTEGER,
  object INTEGER NOT NULL DEFAULT 0,
  ts INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY(device_id, path)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS params_path ON params(path);
CREATE TABLE IF NOT EXISTS tasks(
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  device_id TEXT NOT NULL,
  name TEXT NOT NULL,
  payload TEXT NOT NULL,
  status TEXT NOT NULL,
  created INTEGER NOT NULL,
  updated INTEGER NOT NULL,
  fault TEXT
);
CREATE INDEX IF NOT EXISTS tasks_dev ON tasks(device_id, status);
CREATE TABLE IF NOT EXISTS faults(
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  device_id TEXT NOT NULL,
  channel TEXT NOT NULL,
  code TEXT NOT NULL,
  message TEXT NOT NULL,
  detail TEXT NOT NULL DEFAULT '',
  ts INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS faults_dev ON faults(device_id);
CREATE TABLE IF NOT EXISTS users(
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  username TEXT NOT NULL UNIQUE COLLATE NOCASE,
  password_hash TEXT NOT NULL,
  role TEXT NOT NULL,
  disabled INTEGER NOT NULL DEFAULT 0,
  created INTEGER NOT NULL,
  last_login INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS settings(key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS rules(kind TEXT NOT NULL, name TEXT NOT NULL, def TEXT NOT NULL, PRIMARY KEY(kind, name));
CREATE TABLE IF NOT EXISTS files(
  name TEXT PRIMARY KEY,
  length INTEGER NOT NULL,
  file_type TEXT NOT NULL DEFAULT '',
  oui TEXT NOT NULL DEFAULT '',
  product_class TEXT NOT NULL DEFAULT '',
  version TEXT NOT NULL DEFAULT '',
  uploaded INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS audit(
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  ts INTEGER NOT NULL,
  username TEXT NOT NULL,
  action TEXT NOT NULL,
  target TEXT NOT NULL DEFAULT '',
  detail TEXT NOT NULL DEFAULT ''
);
"#;

#[derive(Clone, Debug, Serialize)]
pub struct UserRow {
    pub id: i64,
    pub username: String,
    #[serde(skip)]
    pub password_hash: String,
    pub role: String,
    pub disabled: bool,
    pub created: i64,
    pub last_login: i64,
}

#[derive(Clone, Debug, Serialize)]
pub struct AuditRow {
    pub id: i64,
    pub ts: i64,
    pub username: String,
    pub action: String,
    pub target: String,
    pub detail: String,
}

const USER_COLS: &str = "id,username,password_hash,role,disabled,created,last_login";

fn row_user(r: &rusqlite::Row) -> rusqlite::Result<UserRow> {
    Ok(UserRow {
        id: r.get(0)?,
        username: r.get(1)?,
        password_hash: r.get(2)?,
        role: r.get(3)?,
        disabled: r.get::<_, i64>(4)? != 0,
        created: r.get(5)?,
        last_login: r.get(6)?,
    })
}

const DEV_COLS: &str = "id,oui,product_class,serial,manufacturer,registered,last_inform,last_boot,last_bootstrap,last_summary,ip,root,tags,provisioned";

fn row_device(r: &rusqlite::Row) -> rusqlite::Result<DeviceRow> {
    let tags: String = r.get(12)?;
    Ok(DeviceRow {
        id: r.get(0)?,
        oui: r.get(1)?,
        product_class: r.get(2)?,
        serial: r.get(3)?,
        manufacturer: r.get(4)?,
        registered: r.get(5)?,
        last_inform: r.get(6)?,
        last_boot: r.get(7)?,
        last_bootstrap: r.get(8)?,
        last_summary: r.get(9)?,
        ip: r.get(10)?,
        root: r.get(11)?,
        tags: serde_json::from_str(&tags).unwrap_or_default(),
        provisioned: r.get(13)?,
    })
}

fn row_param(r: &rusqlite::Row) -> rusqlite::Result<ParamRow> {
    let w: Option<i64> = r.get(3)?;
    Ok(ParamRow {
        path: r.get(0)?,
        value: r.get(1)?,
        typ: r.get(2)?,
        writable: w.map(|x| x != 0),
        object: r.get::<_, i64>(4)? != 0,
        ts: r.get(5)?,
    })
}

fn row_task(r: &rusqlite::Row) -> rusqlite::Result<TaskRow> {
    let payload: String = r.get(3)?;
    let fault: Option<String> = r.get(7)?;
    Ok(TaskRow {
        id: r.get(0)?,
        device_id: r.get(1)?,
        name: r.get(2)?,
        payload: serde_json::from_str(&payload).unwrap_or(Value::Null),
        status: r.get(4)?,
        created: r.get(5)?,
        updated: r.get(6)?,
        fault: fault.and_then(|f| serde_json::from_str(&f).ok()),
    })
}

/// LIKE patterns for the device list summary columns (IGD + TR-181).
pub const SUMMARY_LIKE: &[&str] = &[
    "%WANPPPConnection.%.Username",
    "%PPP.Interface.%.Username",
    "%ExternalIPAddress",
    "%IPv4Address.%.IPAddress",
    "%WLANConfiguration.%.SSID",
    "%WiFi.SSID.%.SSID",
    "%DeviceInfo.SoftwareVersion",
    "%DeviceInfo.UpTime",
    "%.RXPower",
];

const SEARCH_LIKE: &[&str] = &[
    "%WANPPPConnection.%.Username",
    "%PPP.Interface.%.Username",
    "%ExternalIPAddress",
    "%WLANConfiguration.%.SSID",
    "%WiFi.SSID.%.SSID",
];

const TASK_COLS: &str ="id,device_id,name,payload,status,created,updated,fault";

impl Db {
    pub fn open(path: &str) -> anyhow::Result<Self> {
        let conn = Connection::open(path)?;
        conn.execute_batch(SCHEMA)?;
        // Reads through the OS page cache instead of a read() per page; 64-bit only (address space).
        if cfg!(target_pointer_width = "64") {
            let _ = conn.execute_batch("PRAGMA mmap_size=268435456;");
        }
        Ok(Self { conn: Mutex::new(conn) })
    }

    // ---------------- devices ----------------

    /// Upsert a device on Inform. Returns (is_new, row after update).
    pub fn inform_device(&self, i: &InformInfo) -> anyhow::Result<(bool, DeviceRow)> {
        let c = self.conn.lock();
        let exists: bool = c
            .query_row("SELECT 1 FROM devices WHERE id=?1", [i.id], |_| Ok(()))
            .optional()?
            .is_some();
        if !exists {
            c.execute(
                "INSERT INTO devices(id,oui,product_class,serial,manufacturer,registered,last_inform,ip,root)
                 VALUES(?1,?2,?3,?4,?5,?6,?6,?7,?8)",
                params![i.id, i.oui, i.product_class, i.serial, i.manufacturer, i.now, i.ip, i.root],
            )?;
        }
        c.execute(
            "UPDATE devices SET manufacturer=?2, last_inform=?3, ip=?4, root=?5,
               last_boot=CASE WHEN ?6 THEN ?3 ELSE last_boot END,
               last_bootstrap=CASE WHEN ?7 THEN ?3 ELSE last_bootstrap END
             WHERE id=?1",
            params![i.id, i.manufacturer, i.now, i.ip, i.root, i.boot, i.bootstrap],
        )?;
        let row = c.query_row(&format!("SELECT {DEV_COLS} FROM devices WHERE id=?1"), [i.id], row_device)?;
        Ok((!exists, row))
    }

    /// Import a device with its parameters (migration from GenieACS). A device that already exists keeps
    /// its data and only gets the imported tags merged in. Returns true when the device was created.
    pub fn import_device(&self, d: &DeviceRow, params: &[ParamRow]) -> anyhow::Result<bool> {
        let mut c = self.conn.lock();
        let tx = c.transaction()?;
        let created = tx.execute(
            "INSERT OR IGNORE INTO devices(id,oui,product_class,serial,manufacturer,registered,last_inform,last_boot,
               last_bootstrap,last_summary,ip,root,tags,provisioned) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,0,?10,?11,?12,'')",
            params![
                d.id, d.oui, d.product_class, d.serial, d.manufacturer, d.registered, d.last_inform, d.last_boot,
                d.last_bootstrap, d.ip, d.root, serde_json::to_string(&d.tags)?
            ],
        )? == 1;
        if created {
            let mut st = tx.prepare_cached(
                "INSERT OR IGNORE INTO params(device_id,path,value,type,writable,object,ts) VALUES(?1,?2,?3,?4,?5,?6,?7)",
            )?;
            for p in params {
                st.execute(params![d.id, p.path, p.value, p.typ, p.writable.map(|w| w as i64), p.object as i64, p.ts])?;
            }
        } else if !d.tags.is_empty() {
            let cur: String = tx.query_row("SELECT tags FROM devices WHERE id=?1", [&d.id], |r| r.get(0))?;
            let mut tags: Vec<String> = serde_json::from_str(&cur).unwrap_or_default();
            for t in &d.tags {
                if !tags.contains(t) {
                    tags.push(t.clone());
                }
            }
            tx.execute("UPDATE devices SET tags=?2 WHERE id=?1", params![d.id, serde_json::to_string(&tags)?])?;
        }
        tx.commit()?;
        Ok(created)
    }

    pub fn get_device(&self, id: &str) -> Option<DeviceRow> {
        let c = self.conn.lock();
        c.query_row(&format!("SELECT {DEV_COLS} FROM devices WHERE id=?1"), [id], row_device)
            .optional()
            .ok()
            .flatten()
    }

    pub fn list_devices(&self) -> Vec<DeviceRow> {
        let c = self.conn.lock();
        let mut st = c.prepare(&format!("SELECT {DEV_COLS} FROM devices ORDER BY last_inform DESC")).unwrap();
        st.query_map([], row_device).unwrap().filter_map(Result::ok).collect()
    }

    pub fn delete_device(&self, id: &str) -> bool {
        let c = self.conn.lock();
        let n = c.execute("DELETE FROM devices WHERE id=?1", [id]).unwrap_or(0);
        let _ = c.execute("DELETE FROM params WHERE device_id=?1", [id]);
        let _ = c.execute("DELETE FROM tasks WHERE device_id=?1", [id]);
        let _ = c.execute("DELETE FROM faults WHERE device_id=?1", [id]);
        n > 0
    }

    pub fn set_last_summary(&self, id: &str, ts: i64) {
        let _ = self.conn.lock().execute("UPDATE devices SET last_summary=?2 WHERE id=?1", params![id, ts]);
    }

    pub fn set_provisioned(&self, id: &str, hash: &str) {
        let _ = self.conn.lock().execute("UPDATE devices SET provisioned=?2 WHERE id=?1", params![id, hash]);
    }

    pub fn set_tags(&self, id: &str, tags: &[String]) {
        let _ = self.conn.lock().execute(
            "UPDATE devices SET tags=?2 WHERE id=?1",
            params![id, serde_json::to_string(tags).unwrap()],
        );
    }

    /// (total, online 15 min, online 1 h, online 24 h)
    pub fn stats(&self, now: i64) -> (i64, i64, i64, i64) {
        let c = self.conn.lock();
        let q = |since: i64| -> i64 {
            c.query_row("SELECT COUNT(*) FROM devices WHERE last_inform > ?1", [since], |r| r.get(0)).unwrap_or(0)
        };
        let total = c.query_row("SELECT COUNT(*) FROM devices", [], |r| r.get(0)).unwrap_or(0);
        (total, q(now - 900_000), q(now - 3_600_000), q(now - 86_400_000))
    }

    // ---------------- params ----------------

    pub fn upsert_values(&self, id: &str, vals: &[(String, String, String)], ts: i64) {
        let mut c = self.conn.lock();
        let tx = c.transaction().unwrap();
        {
            let mut st = tx
                .prepare_cached(
                    "INSERT INTO params(device_id,path,value,type,object,ts) VALUES(?1,?2,?3,?4,0,?5)
                     ON CONFLICT(device_id,path) DO UPDATE SET value=excluded.value, type=excluded.type, object=0, ts=excluded.ts
                     WHERE params.value IS NOT excluded.value OR params.type IS NOT excluded.type OR params.object=1
                        OR excluded.ts - params.ts > 600000",
                )
                .unwrap();
            for (p, v, t) in vals {
                let _ = st.execute(params![id, p, v, t, ts]);
            }
        }
        let _ = tx.commit();
    }

    /// Store GetParameterNames results. When `sync_prefix` is given (full-subtree discovery),
    /// parameters under that prefix that the CPE no longer reports are deleted.
    pub fn upsert_names(&self, id: &str, names: &[(String, bool)], ts: i64, sync_prefix: Option<&str>) {
        let mut c = self.conn.lock();
        let tx = c.transaction().unwrap();
        {
            let mut obj = tx
                .prepare_cached(
                    "INSERT INTO params(device_id,path,value,type,writable,object,ts) VALUES(?1,?2,NULL,'object',?3,1,?4)
                     ON CONFLICT(device_id,path) DO UPDATE SET writable=excluded.writable, object=1",
                )
                .unwrap();
            let mut leaf = tx
                .prepare_cached(
                    "INSERT INTO params(device_id,path,value,type,writable,object,ts) VALUES(?1,?2,NULL,'xsd:string',?3,0,0)
                     ON CONFLICT(device_id,path) DO UPDATE SET writable=excluded.writable",
                )
                .unwrap();
            for (p, w) in names {
                if p.ends_with('.') {
                    let _ = obj.execute(params![id, p, *w as i64, ts]);
                } else {
                    let _ = leaf.execute(params![id, p, *w as i64]);
                }
            }
            if let Some(prefix) = sync_prefix {
                let keep: HashSet<&str> = names.iter().map(|(p, _)| p.as_str()).collect();
                let existing: Vec<String> = {
                    let mut st = tx
                        .prepare("SELECT path FROM params WHERE device_id=?1 AND substr(path,1,?2)=?3")
                        .unwrap();
                    st.query_map(params![id, prefix.len() as i64, prefix], |r| r.get(0))
                        .unwrap()
                        .filter_map(Result::ok)
                        .collect()
                };
                for p in existing {
                    if p != prefix && !keep.contains(p.as_str()) {
                        let _ = tx.execute("DELETE FROM params WHERE device_id=?1 AND path=?2", params![id, p]);
                    }
                }
            }
        }
        let _ = tx.commit();
    }

    pub fn delete_param(&self, id: &str, path: &str) {
        let _ = self.conn.lock().execute("DELETE FROM params WHERE device_id=?1 AND path=?2", params![id, path]);
    }

    pub fn delete_prefix(&self, id: &str, prefix: &str) {
        let _ = self.conn.lock().execute(
            "DELETE FROM params WHERE device_id=?1 AND substr(path,1,?2)=?3",
            params![id, prefix.len() as i64, prefix],
        );
    }

    pub fn get_params(&self, id: &str) -> Vec<ParamRow> {
        let c = self.conn.lock();
        let mut st = c
            .prepare_cached("SELECT path,value,type,writable,object,ts FROM params WHERE device_id=?1 ORDER BY path")
            .unwrap();
        st.query_map([id], row_param).unwrap().filter_map(Result::ok).collect()
    }

    /// Parameters at or below the given paths (a NBI projection), using the primary-key range instead of reading the
    /// whole device. Paths may end in "." or "._value"; meta fields ("_id", "_lastInform", ...) are skipped.
    pub fn get_params_under(&self, id: &str, paths: &[String]) -> Vec<ParamRow> {
        let c = self.conn.lock();
        // Satu range scan di primary key (device_id, path): `path` itu sendiri, `path.` dan semua anaknya ada di
        // [path, path + "/") karena '.' < '/'. Baris lain di rentang itu (mis. "path-x") disaring di bawah.
        let mut st = c
            .prepare_cached(
                "SELECT path,value,type,writable,object,ts FROM params
                 WHERE device_id=?1 AND path>=?2 AND path<?2||'/'",
            )
            .unwrap();
        let mut out: Vec<ParamRow> = Vec::new();
        for p in paths {
            let p = p.strip_suffix("._value").unwrap_or(p).trim_end_matches('.');
            if p.is_empty() || p.starts_with('_') {
                continue;
            }
            let child = format!("{p}.");
            out.extend(
                st.query_map(params![id, p], row_param)
                    .unwrap()
                    .filter_map(Result::ok)
                    .filter(|r| r.path == p || r.path.starts_with(&child)),
            );
        }
        out.sort_by(|a, b| a.path.cmp(&b.path));
        out.dedup_by(|a, b| a.path == b.path);
        out
    }

    /// Leaf rows whose path matches one of the patterns (`*` = one segment). One range scan per literal
    /// prefix; rows outside the patterns are skipped before they are copied out of SQLite.
    pub fn get_params_matching(&self, id: &str, pats: &[String]) -> Vec<ParamRow> {
        // One pass over the device's rows (sequential in the primary key). A row is kept when its path is one
        // of the exact names, or matches a wildcard pattern with the same last segment; nothing else is copied.
        let exact: std::collections::HashSet<&str> = pats.iter().filter(|p| !p.contains('*')).map(|p| p.as_str()).collect();
        let mut by_leaf: HashMap<&str, Vec<&str>> = HashMap::new();
        for p in pats.iter().filter(|p| p.contains('*')) {
            by_leaf.entry(p.rsplit('.').next().unwrap_or("")).or_default().push(p.as_str());
        }
        // few subtrees (e.g. only pppoeUsername asked): range scans of those; many: one pass over the device
        let mut pre: Vec<&str> = pats
            .iter()
            .map(|p| match p.find(".*") {
                Some(i) => &p[..i],
                None => p.as_str(),
            })
            .collect();
        pre.sort_unstable();
        pre.dedup();
        let under = |p: &str, q: &str| p == q || (p.starts_with(q) && p.as_bytes().get(q.len()) == Some(&b'.'));
        let mut cover: Vec<&str> = Vec::new();
        for p in pre {
            if !cover.iter().any(|q| under(p, q)) {
                cover.push(p);
                if cover.len() > 4 {
                    break;
                }
            }
        }
        let scans: Vec<&str> = if cover.len() <= 4 && cover.iter().all(|p| !p.is_empty() && !p.starts_with('*')) { cover } else { vec![""] };
        let c = self.conn.lock();
        let mut all = c.prepare_cached("SELECT path,value,type,writable,object,ts FROM params WHERE device_id=?1 AND object=0").unwrap();
        let mut range = c
            .prepare_cached("SELECT path,value,type,writable,object,ts FROM params WHERE device_id=?1 AND path>=?2 AND path<?2||'/' AND object=0")
            .unwrap();
        let mut out: Vec<ParamRow> = Vec::new();
        for scan in &scans {
        let mut rows = if scan.is_empty() { all.query(params![id]).unwrap() } else { range.query(params![id, *scan]).unwrap() };
        while let Ok(Some(r)) = rows.next() {
            let keep = match r.get_ref(0).ok().and_then(|v| v.as_str().ok()) {
                Some(path) => {
                    exact.contains(path)
                        || by_leaf.get(path.rsplit('.').next().unwrap_or("")).map(|g| g.iter().any(|p| crate::rules::pat_match(p, path))).unwrap_or(false)
                }
                None => false,
            };
            if keep {
                if let Ok(row) = row_param(r) {
                    out.push(row);
                }
            }
        }
        }
        out.sort_by(|a, b| a.path.cmp(&b.path));
        out.dedup_by(|a, b| a.path == b.path);
        out
    }

    pub fn get_param(&self, id: &str, path: &str) -> Option<ParamRow> {
        let c = self.conn.lock();
        c.query_row(
            "SELECT path,value,type,writable,object,ts FROM params WHERE device_id=?1 AND path=?2",
            params![id, path],
            row_param,
        )
        .optional()
        .ok()
        .flatten()
    }

    /// Leaf parameter paths under any of the given prefixes.
    pub fn leaf_paths(&self, id: &str, prefixes: &[String]) -> Vec<String> {
        let c = self.conn.lock();
        let mut out = Vec::new();
        let mut st = c
            .prepare_cached("SELECT path FROM params WHERE device_id=?1 AND object=0 AND substr(path,1,?2)=?3 ORDER BY path")
            .unwrap();
        for p in prefixes {
            let rows = st
                .query_map(params![id, p.len() as i64, p], |r| r.get::<_, String>(0))
                .unwrap();
            out.extend(rows.filter_map(Result::ok));
        }
        out
    }

    /// Values of specific paths across all devices: (device_id, path) -> row.
    pub fn params_for_paths(&self, paths: &[String]) -> HashMap<(String, String), ParamRow> {
        let mut out = HashMap::new();
        if paths.is_empty() {
            return out;
        }
        let c = self.conn.lock();
        let ph = (1..=paths.len()).map(|i| format!("?{i}")).collect::<Vec<_>>().join(",");
        let sql = format!(
            "SELECT device_id,path,value,type,writable,object,ts FROM params WHERE path IN ({ph})"
        );
        let mut st = c.prepare(&sql).unwrap();
        let rows = st
            .query_map(params_from_iter(paths.iter()), |r| {
                let dev: String = r.get(0)?;
                let w: Option<i64> = r.get(4)?;
                Ok((
                    dev,
                    ParamRow {
                        path: r.get(1)?,
                        value: r.get(2)?,
                        typ: r.get(3)?,
                        writable: w.map(|x| x != 0),
                        object: r.get::<_, i64>(5)? != 0,
                        ts: r.get(6)?,
                    },
                ))
            })
            .unwrap();
        for (dev, p) in rows.filter_map(Result::ok) {
            out.insert((dev, p.path.clone()), p);
        }
        out
    }

    /// (device_id, path, value) of the UI summary columns for the given devices.
    pub fn summary_rows(&self, ids: &[String]) -> Vec<(String, String, String)> {
        self.summary_rows_like(ids, SUMMARY_LIKE)
    }

    /// (device, path, value) rows of `ids` whose path matches one of `patterns` (LIKE, from SUMMARY_LIKE).
    /// Queried in chunks so any number of ids stays under SQLite's bound-parameter limit, and the lock is
    /// released between chunks so informs are not held up while a large device list is sorted.
    pub fn summary_rows_like(&self, ids: &[String], patterns: &[&str]) -> Vec<(String, String, String)> {
        if ids.is_empty() || patterns.is_empty() {
            return vec![];
        }
        let like = patterns.iter().map(|p| format!("path LIKE '{p}'")).collect::<Vec<_>>().join(" OR ");
        let mut out = Vec::new();
        for chunk in ids.chunks(500) {
            let c = self.conn.lock();
            let ph = (1..=chunk.len()).map(|i| format!("?{i}")).collect::<Vec<_>>().join(",");
            let sql = format!(
                "SELECT device_id,path,value FROM params WHERE device_id IN ({ph}) AND value IS NOT NULL AND value<>'' AND ({like})"
            );
            let mut st = c.prepare_cached(&sql).unwrap();
            out.extend(
                st.query_map(params_from_iter(chunk.iter()), |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                    .unwrap()
                    .filter_map(Result::ok),
            );
        }
        out
    }

    /// Device ids whose PPPoE username, SSID or WAN IP contains `needle` (case-insensitive).
    pub fn search_values(&self, needle: &str) -> HashSet<String> {
        let c = self.conn.lock();
        let like = SEARCH_LIKE.iter().map(|p| format!("path LIKE '{p}'")).collect::<Vec<_>>().join(" OR ");
        let sql = format!("SELECT DISTINCT device_id FROM params WHERE instr(lower(value), ?1) > 0 AND ({like})");
        let mut st = c.prepare(&sql).unwrap();
        st.query_map([needle.to_lowercase()], |r| r.get(0)).unwrap().filter_map(Result::ok).collect()
    }

    // ---------------- tasks ----------------

    pub fn insert_task(&self, device_id: &str, name: &str, payload: &Value) -> i64 {
        let c = self.conn.lock();
        let now = crate::util::now_ms();
        c.execute(
            "INSERT INTO tasks(device_id,name,payload,status,created,updated) VALUES(?1,?2,?3,'pending',?4,?4)",
            params![device_id, name, payload.to_string(), now],
        )
        .unwrap();
        c.last_insert_rowid()
    }

    pub fn pending_tasks(&self, device_id: &str) -> Vec<TaskRow> {
        let c = self.conn.lock();
        let mut st = c
            .prepare_cached(&format!(
                "SELECT {TASK_COLS} FROM tasks WHERE device_id=?1 AND status='pending' ORDER BY id"
            ))
            .unwrap();
        st.query_map([device_id], row_task).unwrap().filter_map(Result::ok).collect()
    }

    pub fn get_task(&self, id: i64) -> Option<TaskRow> {
        let c = self.conn.lock();
        c.query_row(&format!("SELECT {TASK_COLS} FROM tasks WHERE id=?1"), [id], row_task)
            .optional()
            .ok()
            .flatten()
    }

    pub fn set_task_status(&self, id: i64, status: &str, fault: Option<&Value>) {
        let _ = self.conn.lock().execute(
            "UPDATE tasks SET status=?2, updated=?3, fault=?4 WHERE id=?1",
            params![id, status, crate::util::now_ms(), fault.map(|f| f.to_string())],
        );
    }

    /// Tasks left "running" by an aborted session go back to "pending".
    pub fn reset_running(&self, device_id: &str) {
        let _ = self.conn.lock().execute(
            "UPDATE tasks SET status='pending' WHERE device_id=?1 AND status='running'",
            [device_id],
        );
    }

    pub fn list_tasks(&self, device_id: Option<&str>, limit: i64) -> Vec<TaskRow> {
        let c = self.conn.lock();
        match device_id {
            Some(d) => {
                let mut st = c
                    .prepare(&format!("SELECT {TASK_COLS} FROM tasks WHERE device_id=?1 ORDER BY id DESC LIMIT ?2"))
                    .unwrap();
                st.query_map(params![d, limit], row_task).unwrap().filter_map(Result::ok).collect()
            }
            None => {
                let mut st = c
                    .prepare(&format!("SELECT {TASK_COLS} FROM tasks ORDER BY id DESC LIMIT ?1"))
                    .unwrap();
                st.query_map(params![limit], row_task).unwrap().filter_map(Result::ok).collect()
            }
        }
    }

    /// Queued tasks only (pending/running), like GenieACS' `tasks` collection where finished tasks disappear.
    /// Returns (total queued, newest-first page).
    pub fn list_open_tasks(&self, device_id: Option<&str>, limit: i64) -> (i64, Vec<TaskRow>) {
        let c = self.conn.lock();
        let (cond, dev) = match device_id {
            Some(d) => ("status IN ('pending','running') AND device_id=?1", d),
            None => ("status IN ('pending','running') AND ?1=?1", ""),
        };
        let total = c.query_row(&format!("SELECT COUNT(*) FROM tasks WHERE {cond}"), [dev], |r| r.get(0)).unwrap_or(0);
        let mut st = c.prepare(&format!("SELECT {TASK_COLS} FROM tasks WHERE {cond} ORDER BY id DESC LIMIT ?2")).unwrap();
        let rows = st.query_map(params![dev, limit], row_task).unwrap().filter_map(Result::ok).collect();
        (total, rows)
    }

    pub fn delete_task(&self, id: i64) -> bool {
        self.conn.lock().execute("DELETE FROM tasks WHERE id=?1", [id]).unwrap_or(0) > 0
    }

    pub fn retry_task(&self, id: i64) -> bool {
        self.conn
            .lock()
            .execute("UPDATE tasks SET status='pending', fault=NULL WHERE id=?1", [id])
            .unwrap_or(0)
            > 0
    }

    pub fn count_pending_tasks(&self) -> i64 {
        self.conn
            .lock()
            .query_row("SELECT COUNT(*) FROM tasks WHERE status IN ('pending','running')", [], |r| r.get(0))
            .unwrap_or(0)
    }

    // ---------------- faults ----------------

    pub fn insert_fault(&self, device_id: &str, channel: &str, code: &str, message: &str, detail: &str) {
        let _ = self.conn.lock().execute(
            "INSERT INTO faults(device_id,channel,code,message,detail,ts) VALUES(?1,?2,?3,?4,?5,?6)",
            params![device_id, channel, code, message, detail, crate::util::now_ms()],
        );
    }

    pub fn list_faults(&self, device_id: Option<&str>, limit: i64) -> Vec<FaultRow> {
        let c = self.conn.lock();
        let map = |r: &rusqlite::Row| -> rusqlite::Result<FaultRow> {
            Ok(FaultRow {
                id: r.get(0)?,
                device_id: r.get(1)?,
                channel: r.get(2)?,
                code: r.get(3)?,
                message: r.get(4)?,
                detail: r.get(5)?,
                ts: r.get(6)?,
            })
        };
        let base = "SELECT id,device_id,channel,code,message,detail,ts FROM faults";
        match device_id {
            Some(d) => {
                let mut st = c.prepare(&format!("{base} WHERE device_id=?1 ORDER BY id DESC LIMIT ?2")).unwrap();
                st.query_map(params![d, limit], map).unwrap().filter_map(Result::ok).collect()
            }
            None => {
                let mut st = c.prepare(&format!("{base} ORDER BY id DESC LIMIT ?1")).unwrap();
                st.query_map(params![limit], map).unwrap().filter_map(Result::ok).collect()
            }
        }
    }

    pub fn delete_fault(&self, id: i64) -> bool {
        self.conn.lock().execute("DELETE FROM faults WHERE id=?1", [id]).unwrap_or(0) > 0
    }

    pub fn delete_faults_of(&self, device_id: &str, channel: Option<&str>) -> usize {
        self.conn
            .lock()
            .execute("DELETE FROM faults WHERE device_id=?1 AND (?2 IS NULL OR channel=?2)", params![device_id, channel])
            .unwrap_or(0)
    }

    pub fn count_faults(&self) -> i64 {
        self.conn
            .lock()
            .query_row("SELECT COUNT(*) FROM faults", [], |r| r.get(0))
            .unwrap_or(0)
    }

    // ---------------- users ----------------

    pub fn count_users(&self) -> i64 {
        self.conn.lock().query_row("SELECT COUNT(*) FROM users", [], |r| r.get(0)).unwrap_or(0)
    }

    pub fn count_active_admins(&self) -> i64 {
        self.conn
            .lock()
            .query_row("SELECT COUNT(*) FROM users WHERE role='admin' AND disabled=0", [], |r| r.get(0))
            .unwrap_or(0)
    }

    pub fn list_users(&self) -> Vec<UserRow> {
        let c = self.conn.lock();
        let mut st = c.prepare(&format!("SELECT {USER_COLS} FROM users ORDER BY username")).unwrap();
        st.query_map([], row_user).unwrap().filter_map(Result::ok).collect()
    }

    pub fn get_user(&self, id: i64) -> Option<UserRow> {
        let c = self.conn.lock();
        c.query_row(&format!("SELECT {USER_COLS} FROM users WHERE id=?1"), [id], row_user).optional().ok().flatten()
    }

    pub fn get_user_by_name(&self, name: &str) -> Option<UserRow> {
        let c = self.conn.lock();
        c.query_row(&format!("SELECT {USER_COLS} FROM users WHERE username=?1"), [name], row_user)
            .optional()
            .ok()
            .flatten()
    }

    pub fn insert_user(&self, username: &str, hash: &str, role: &str) -> anyhow::Result<i64> {
        let c = self.conn.lock();
        c.execute(
            "INSERT INTO users(username,password_hash,role,created) VALUES(?1,?2,?3,?4)",
            params![username, hash, role, crate::util::now_ms()],
        )?;
        Ok(c.last_insert_rowid())
    }

    pub fn update_user(&self, id: i64, role: Option<&str>, hash: Option<&str>, disabled: Option<bool>) -> bool {
        let c = self.conn.lock();
        let mut n = 0;
        if let Some(r) = role {
            n += c.execute("UPDATE users SET role=?2 WHERE id=?1", params![id, r]).unwrap_or(0);
        }
        if let Some(h) = hash {
            n += c.execute("UPDATE users SET password_hash=?2 WHERE id=?1", params![id, h]).unwrap_or(0);
        }
        if let Some(d) = disabled {
            n += c.execute("UPDATE users SET disabled=?2 WHERE id=?1", params![id, d as i64]).unwrap_or(0);
        }
        n > 0
    }

    pub fn delete_user(&self, id: i64) -> bool {
        self.conn.lock().execute("DELETE FROM users WHERE id=?1", [id]).unwrap_or(0) > 0
    }

    pub fn touch_login(&self, id: i64) {
        let _ = self.conn.lock().execute(
            "UPDATE users SET last_login=?2 WHERE id=?1",
            params![id, crate::util::now_ms()],
        );
    }

    // ---------------- settings ----------------

    pub fn get_settings(&self) -> HashMap<String, String> {
        let c = self.conn.lock();
        let mut st = c.prepare("SELECT key,value FROM settings").unwrap();
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().filter_map(Result::ok).collect()
    }

    pub fn set_setting(&self, key: &str, value: &str) {
        let _ = self.conn.lock().execute(
            "INSERT INTO settings(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            params![key, value],
        );
    }

    // ---------------- rules (virtual parameters, presets) ----------------

    pub fn list_rules(&self, kind: &str) -> Vec<(String, Value)> {
        let c = self.conn.lock();
        let mut st = c.prepare("SELECT name,def FROM rules WHERE kind=?1 ORDER BY name").unwrap();
        st.query_map([kind], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .unwrap()
            .filter_map(Result::ok)
            .map(|(n, d)| (n, serde_json::from_str(&d).unwrap_or(Value::Null)))
            .collect()
    }

    pub fn put_rule(&self, kind: &str, name: &str, def: &Value) {
        let _ = self.conn.lock().execute(
            "INSERT INTO rules(kind,name,def) VALUES(?1,?2,?3) ON CONFLICT(kind,name) DO UPDATE SET def=excluded.def",
            params![kind, name, def.to_string()],
        );
    }

    pub fn delete_rule(&self, kind: &str, name: &str) -> bool {
        self.conn.lock().execute("DELETE FROM rules WHERE kind=?1 AND name=?2", params![kind, name]).unwrap_or(0) > 0
    }

    pub fn count_rules(&self, kind: &str) -> i64 {
        self.conn.lock().query_row("SELECT COUNT(*) FROM rules WHERE kind=?1", [kind], |r| r.get(0)).unwrap_or(0)
    }

    /// All (device_id, path, value, type) rows whose path matches any SQL LIKE pattern.
    pub fn params_like(&self, patterns: &[String], device: Option<&str>) -> Vec<(String, String, Option<String>, String)> {
        if patterns.is_empty() {
            return vec![];
        }
        let c = self.conn.lock();
        let like = (0..patterns.len()).map(|i| format!("path LIKE ?{}", i + 2)).collect::<Vec<_>>().join(" OR ");
        // Dua bentuk SQL terpisah: `(?1 IS NULL OR device_id=?1)` membuat SQLite tidak memakai primary key, sehingga
        // pencarian untuk satu perangkat ikut memindai parameter semua perangkat (lambat sekali di NBI per halaman).
        let sql = match device {
            Some(_) => format!("SELECT device_id,path,value,type FROM params WHERE device_id=?1 AND object=0 AND ({like})"),
            None => format!("SELECT device_id,path,value,type FROM params WHERE ?1 IS NULL AND object=0 AND ({like})"),
        };
        let mut args: Vec<rusqlite::types::Value> = vec![device.map(|d| d.to_string().into()).unwrap_or(rusqlite::types::Value::Null)];
        args.extend(patterns.iter().map(|p| rusqlite::types::Value::from(p.clone())));
        let mut st = c.prepare_cached(&sql).unwrap();
        st.query_map(params_from_iter(args), |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .unwrap()
            .filter_map(Result::ok)
            .collect()
    }

    /// Generic (label, count) aggregation for dashboard charts.
    pub fn count_by(&self, sql: &str, since: i64) -> Vec<(String, i64)> {
        let c = self.conn.lock();
        let Ok(mut st) = c.prepare(sql) else { return vec![] };
        st.query_map([since], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
            .map(|it| it.filter_map(Result::ok).collect())
            .unwrap_or_default()
    }

    // ---------------- files ----------------

    pub fn upsert_file(&self, name: &str, length: i64, file_type: &str, oui: &str, product_class: &str, version: &str) {
        let _ = self.conn.lock().execute(
            "INSERT INTO files(name,length,file_type,oui,product_class,version,uploaded) VALUES(?1,?2,?3,?4,?5,?6,?7)
             ON CONFLICT(name) DO UPDATE SET length=excluded.length, file_type=excluded.file_type, oui=excluded.oui,
               product_class=excluded.product_class, version=excluded.version, uploaded=excluded.uploaded",
            params![name, length, file_type, oui, product_class, version, crate::util::now_ms()],
        );
    }

    /// (name, length, file_type, oui, product_class, version, uploaded)
    #[allow(clippy::type_complexity)]
    pub fn list_files(&self) -> Vec<(String, i64, String, String, String, String, i64)> {
        let c = self.conn.lock();
        let mut st = c
            .prepare("SELECT name,length,file_type,oui,product_class,version,uploaded FROM files ORDER BY uploaded DESC")
            .unwrap();
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)))
            .unwrap()
            .filter_map(Result::ok)
            .collect()
    }

    pub fn delete_file_meta(&self, name: &str) {
        let _ = self.conn.lock().execute("DELETE FROM files WHERE name=?1", [name]);
    }

    // ---------------- audit ----------------

    pub fn audit(&self, username: &str, action: &str, target: &str, detail: &str) {
        let _ = self.conn.lock().execute(
            "INSERT INTO audit(ts,username,action,target,detail) VALUES(?1,?2,?3,?4,?5)",
            params![crate::util::now_ms(), username, action, target, detail],
        );
    }

    pub fn list_audit(&self, limit: i64) -> Vec<AuditRow> {
        let c = self.conn.lock();
        let mut st = c
            .prepare("SELECT id,ts,username,action,target,detail FROM audit ORDER BY id DESC LIMIT ?1")
            .unwrap();
        st.query_map([limit], |r| {
            Ok(AuditRow { id: r.get(0)?, ts: r.get(1)?, username: r.get(2)?, action: r.get(3)?, target: r.get(4)?, detail: r.get(5)? })
        })
        .unwrap()
        .filter_map(Result::ok)
        .collect()
    }

    /// Distinct device tags with counts.
    pub fn tag_counts(&self) -> Vec<(String, i64)> {
        let c = self.conn.lock();
        let mut st = c
            .prepare("SELECT j.value, COUNT(*) FROM devices, json_each(devices.tags) j GROUP BY j.value ORDER BY 2 DESC, 1")
            .unwrap();
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().filter_map(Result::ok).collect()
    }

    // ---------------- housekeeping ----------------

    pub fn prune(&self, keep_tasks: i64, fault_keep_days: i64) {
        let c = self.conn.lock();
        let _ = c.execute(
            "DELETE FROM tasks WHERE status IN ('done','fault') AND id NOT IN
               (SELECT id FROM tasks WHERE status IN ('done','fault') ORDER BY id DESC LIMIT ?1)",
            [keep_tasks],
        );
        let cutoff = crate::util::now_ms() - fault_keep_days * 86_400_000;
        let _ = c.execute("DELETE FROM faults WHERE ts < ?1", [cutoff]);
        let _ = c.execute("DELETE FROM audit WHERE ts < ?1", [crate::util::now_ms() - 180 * 86_400_000]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vals(pairs: &[(&str, &str)]) -> Vec<(String, String, String)> {
        pairs.iter().map(|(p, v)| (p.to_string(), v.to_string(), "xsd:string".to_string())).collect()
    }

    #[test]
    fn params_under_and_like_stay_per_device() {
        let db = Db::open(":memory:").unwrap();
        db.upsert_values("A", &vals(&[("X.WAN.1.IP", "1"), ("X.WAN-x", "2"), ("X.WANDevice.1", "3"), ("X.WAN", "4")]), 1);
        db.upsert_values("B", &vals(&[("X.WAN.1.IP", "9")]), 1);

        let under: Vec<String> =
            db.get_params_under("A", &["X.WAN".into()]).into_iter().filter(|p| !p.object).map(|p| p.path).collect();
        assert_eq!(under, vec!["X.WAN".to_string(), "X.WAN.1.IP".to_string()]);
        let under_b: Vec<String> =
            db.get_params_under("B", &["X.WAN.".into()]).into_iter().filter(|p| !p.object).map(|p| p.path).collect();
        assert_eq!(under_b, vec!["X.WAN.1.IP".to_string()]);

        let one: Vec<String> = db.params_like(&["%.IP".into()], Some("A")).into_iter().map(|r| r.0).collect();
        assert_eq!(one, vec!["A".to_string()]);
        let mut all: Vec<String> = db.params_like(&["%.IP".into()], None).into_iter().map(|r| r.0).collect();
        all.sort();
        assert_eq!(all, vec!["A".to_string(), "B".to_string()]);
    }

    /// cargo test --release -- --ignored --nocapture bench_vp_query
    #[test]
    #[ignore]
    fn bench_vp_query() {
        let db = Db::open(":memory:").unwrap();
        let devs: Vec<String> = (0..150).map(|i| format!("DEV{i:04}")).collect();
        for d in &devs {
            let rows: Vec<(String, String, String)> = (0..3000)
                .map(|j| (format!("InternetGatewayDevice.LANDevice.1.WLANConfiguration.{}.P{j}", j % 8 + 1), "v".into(), "xsd:string".into()))
                .collect();
            db.upsert_values(d, &rows, 1);
        }
        let pats: Vec<String> = vec!["%.WLANConfiguration.1.P8".into(), "%.RXPower".into(), "%.WANPPPConnection.%.Username".into()];
        let t = std::time::Instant::now();
        for d in devs.iter().take(50) {
            db.params_like(&pats, Some(d));
        }
        let new_ms = t.elapsed().as_millis();
        let old_sql = "SELECT device_id,path,value,type FROM params WHERE object=0 AND (?1 IS NULL OR device_id=?1) AND (path LIKE ?2 OR path LIKE ?3 OR path LIKE ?4)";
        let t = std::time::Instant::now();
        for d in devs.iter().take(50) {
            let c = db.conn.lock();
            let mut st = c.prepare_cached(old_sql).unwrap();
            let n = st.query_map(params![d, pats[0], pats[1], pats[2]], |r| r.get::<_, String>(0)).unwrap().count();
            assert!(n > 0);
        }
        println!("50 perangkat x params_like: baru {new_ms} ms, lama {} ms", t.elapsed().as_millis());
    }
}

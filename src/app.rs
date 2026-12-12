use crate::config::Config;
use crate::cwmp::Session;
use crate::db::Db;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::net::TcpListener;
use tokio::sync::Notify;

pub struct App {
    pub cfg: Config,
    pub db: Db,
    /// Active CWMP sessions by session id.
    pub sessions: Mutex<HashMap<String, Session>>,
    /// TCP peer "ip:port" -> session id, for CPEs that ignore cookies.
    pub conn_index: Mutex<HashMap<String, String>>,
    /// Woken whenever a task finishes, so NBI callers waiting on it return quickly.
    pub task_notify: Notify,
    /// UI login tokens -> expiry (ms).
    pub ui_tokens: Mutex<HashMap<String, i64>>,
    pub http: reqwest::Client,
    pub started: Instant,
}

impl App {
    pub fn new(cfg: Config) -> anyhow::Result<Arc<Self>> {
        let db = Db::open(&cfg.db_path)?;
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_millis(cfg.cr_timeout_ms))
            .build()?;
        Ok(Arc::new(Self {
            cfg,
            db,
            sessions: Mutex::new(HashMap::new()),
            conn_index: Mutex::new(HashMap::new()),
            task_notify: Notify::new(),
            ui_tokens: Mutex::new(HashMap::new()),
            http,
            started: Instant::now(),
        }))
    }
}

/// Bound listener addresses (useful when binding port 0 in tests).
#[derive(Clone)]
pub struct Servers {
    pub cwmp: SocketAddr,
    pub nbi: SocketAddr,
    pub ui: SocketAddr,
    pub fs: SocketAddr,
    pub app: Arc<App>,
}

async fn serve(listener: TcpListener, router: axum::Router) {
    let _ = axum::serve(listener, router.into_make_service_with_connect_info::<SocketAddr>()).await;
}

/// Bind all listeners, spawn them and the housekeeping loop.
pub async fn start(cfg: Config) -> anyhow::Result<Servers> {
    std::fs::create_dir_all(&cfg.files_dir).ok();
    let app = App::new(cfg)?;
    let l_cwmp = TcpListener::bind(&app.cfg.cwmp_listen).await?;
    let l_nbi = TcpListener::bind(&app.cfg.nbi_listen).await?;
    let l_ui = TcpListener::bind(&app.cfg.ui_listen).await?;
    let l_fs = TcpListener::bind(&app.cfg.fs_listen).await?;
    let servers = Servers {
        cwmp: l_cwmp.local_addr()?,
        nbi: l_nbi.local_addr()?,
        ui: l_ui.local_addr()?,
        fs: l_fs.local_addr()?,
        app: app.clone(),
    };
    tokio::spawn(serve(l_cwmp, crate::cwmp::router(app.clone())));
    tokio::spawn(serve(l_nbi, crate::nbi::router(app.clone())));
    tokio::spawn(serve(l_ui, crate::ui::router(app.clone())));
    tokio::spawn(serve(l_fs, crate::fs::router(app.clone())));

    let hk = app.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(5));
        let mut n: u64 = 0;
        loop {
            tick.tick().await;
            crate::cwmp::expire_sessions(&hk);
            n += 1;
            if n % 120 == 0 {
                hk.db.prune(hk.cfg.task_history_keep, hk.cfg.fault_keep_days);
                let now = crate::util::now_ms();
                hk.ui_tokens.lock().retain(|_, exp| *exp > now);
            }
        }
    });
    Ok(servers)
}

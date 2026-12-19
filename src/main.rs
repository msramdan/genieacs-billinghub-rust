use billinghub_acs::{start, Config};
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")))
        .init();

    let mut args = std::env::args().skip(1);
    let mut cfg_path: Option<String> = std::env::var("BH_CONFIG").ok();
    let mut reset: Option<Vec<String>> = None;
    let mut import: Option<String> = None;
    while let Some(a) = args.next() {
        match a.as_str() {
            "-c" | "--config" => cfg_path = args.next(),
            "reset-password" => {
                reset = Some(args.by_ref().collect());
                break;
            }
            "import-genieacs" => {
                import = Some(args.next().ok_or_else(|| anyhow::anyhow!("import-genieacs <file.ndjson | ->"))?);
                break;
            }
            "-V" | "--version" => {
                println!("billinghub-acs {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            "-h" | "--help" => {
                println!("billinghub-acs [-c config.toml]\nbillinghub-acs [-c config.toml] reset-password <username> [new-password]\n    set a user's password (random if omitted), make it an enabled admin; creates the user if missing\nbillinghub-acs [-c config.toml] import-genieacs <file.ndjson | ->\n    import devices (parameters, tags) and UI users from a GenieACS export (deploy/genieacs-export.js)\n\nEnv overrides: BH_DB_PATH, BH_CWMP_LISTEN, BH_NBI_LISTEN, BH_UI_LISTEN, BH_FS_LISTEN,\nBH_ADMIN_USERNAME, BH_ADMIN_PASSWORD, BH_NBI_USERNAME, BH_NBI_PASSWORD, BH_CR_USERNAME, BH_CR_PASSWORD, ...");
                return Ok(());
            }
            other => anyhow::bail!("unknown argument: {other}"),
        }
    }
    let cfg = Config::load(cfg_path.as_deref())?;
    if let Some(r) = reset {
        return reset_password(&cfg, r);
    }
    if let Some(f) = import {
        let db = billinghub_acs::db::Db::open(&cfg.db_path)?;
        let st = if f == "-" {
            billinghub_acs::import::import_genieacs(&db, std::io::stdin().lock())?
        } else {
            billinghub_acs::import::import_genieacs(&db, std::io::BufReader::new(std::fs::File::open(&f)?))?
        };
        println!(
            "devices baru: {}  sudah ada: {}  parameter: {}  device bertag: {}  user baru: {}  user diperbarui: {}  baris rusak: {}",
            st.devices_created, st.devices_existing, st.params, st.tagged, st.users_created, st.users_updated, st.bad_lines
        );
        return Ok(());
    }
    if cfg.admin_password == "admin" {
        tracing::warn!("admin UI password is the default `admin` - change admin_password in config");
    }
    let s = start(cfg).await?;
    tracing::info!(cwmp = %s.cwmp, nbi = %s.nbi, ui = %s.ui, fs = %s.fs, "BillingHub ACS {} ready", env!("CARGO_PKG_VERSION"));
    tokio::signal::ctrl_c().await?;
    tracing::info!("shutting down");
    Ok(())
}

/// `reset-password <username> [password]`: recovery for a forgotten login. Works while the service runs
/// (SQLite WAL); the user becomes an enabled admin and existing sessions of that user stay until restart/expiry.
fn reset_password(cfg: &Config, args: Vec<String>) -> anyhow::Result<()> {
    use rand::Rng;
    let user = args.first().cloned().unwrap_or_else(|| cfg.admin_username.clone());
    let generated = args.get(1).is_none();
    let pass = match args.get(1) {
        Some(p) if p.len() >= 8 => p.clone(),
        Some(_) => anyhow::bail!("password minimal 8 karakter"),
        None => rand::thread_rng()
            .sample_iter(&rand::distributions::Alphanumeric)
            .take(16)
            .map(char::from)
            .collect(),
    };
    let db = billinghub_acs::db::Db::open(&cfg.db_path)?;
    let hash = billinghub_acs::auth::hash_password(&pass);
    match db.get_user_by_name(&user) {
        Some(u) => {
            db.update_user(u.id, Some("admin"), Some(&hash), Some(false));
        }
        None => {
            db.insert_user(&user, &hash, "admin")?;
        }
    }
    db.audit("cli", "user.reset_password", &user, "");
    println!("username: {user}");
    if generated {
        println!("password: {pass}");
    } else {
        println!("password: (sesuai yang diketik)");
    }
    Ok(())
}

use billinghub_acs::{start, Config};
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")))
        .init();

    let mut args = std::env::args().skip(1);
    let mut cfg_path: Option<String> = std::env::var("BH_CONFIG").ok();
    while let Some(a) = args.next() {
        match a.as_str() {
            "-c" | "--config" => cfg_path = args.next(),
            "-V" | "--version" => {
                println!("billinghub-acs {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            "-h" | "--help" => {
                println!("billinghub-acs [-c config.toml]\n\nEnv overrides: BH_DB_PATH, BH_CWMP_LISTEN, BH_NBI_LISTEN, BH_UI_LISTEN, BH_FS_LISTEN,\nBH_ADMIN_USERNAME, BH_ADMIN_PASSWORD, BH_NBI_USERNAME, BH_NBI_PASSWORD, BH_CR_USERNAME, BH_CR_PASSWORD, ...");
                return Ok(());
            }
            other => anyhow::bail!("unknown argument: {other}"),
        }
    }
    let cfg = Config::load(cfg_path.as_deref())?;
    if cfg.admin_password == "admin" {
        tracing::warn!("admin UI password is the default `admin` - change admin_password in config");
    }
    let s = start(cfg).await?;
    tracing::info!(cwmp = %s.cwmp, nbi = %s.nbi, ui = %s.ui, fs = %s.fs, "BillingHub ACS {} ready", env!("CARGO_PKG_VERSION"));
    tokio::signal::ctrl_c().await?;
    tracing::info!("shutting down");
    Ok(())
}

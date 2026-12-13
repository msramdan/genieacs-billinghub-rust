//! Load-test tool: runs N simulated ONTs against an ACS.
//!
//!   cpe-sim --acs http://127.0.0.1:7547/ --count 300 --cr-host 127.0.0.1 --cr-port 20000 --interval 60

use billinghub_acs::sim::{run_device, SimCpe, SimStats};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::net::TcpListener;
use tokio::sync::Mutex;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let mut acs = "http://127.0.0.1:7547/".to_string();
    let mut count = 10usize;
    let mut cr_host = "127.0.0.1".to_string();
    // below the Linux ephemeral range (32768+) so it does not collide with client sockets
    let mut cr_port = 20000u16;
    let mut interval = 300u64;
    let mut prefix = "SIM".to_string();
    let mut duration = 0u64;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        let v = args.next().unwrap_or_default();
        match a.as_str() {
            "--acs" => acs = v,
            "--count" => count = v.parse()?,
            "--cr-host" => cr_host = v,
            "--cr-port" => cr_port = v.parse()?,
            "--interval" => interval = v.parse()?,
            "--prefix" => prefix = v,
            "--duration" => duration = v.parse()?,
            _ => anyhow::bail!("unknown argument {a}"),
        }
    }
    let stats = Arc::new(SimStats::default());
    let t0 = Instant::now();
    for i in 0..count {
        // preferred port, or any free one when it is taken (e.g. by an ephemeral client socket)
        let listener = match TcpListener::bind(("0.0.0.0", cr_port.wrapping_add(i as u16))).await {
            Ok(l) => l,
            Err(_) => TcpListener::bind(("0.0.0.0", 0)).await?,
        };
        let port = listener.local_addr()?.port();
        let cr_url = format!("http://{cr_host}:{port}/cr");
        let cpe = Arc::new(Mutex::new(SimCpe::new(i, &prefix, &cr_url, &acs)));
        // one client (= one keep-alive connection) per device, like real CPEs
        tokio::spawn(run_device(cpe, listener, billinghub_acs::sim::device_client(), acs.clone(), Duration::from_secs(interval), stats.clone()));
        // stagger like a real network coming back after an outage
        if i % 50 == 49 {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
    println!("{count} simulated CPEs started (CR ports from {cr_port})");
    let mut tick = tokio::time::interval(Duration::from_secs(5));
    loop {
        tick.tick().await;
        let s = stats.sessions.load(Ordering::Relaxed);
        let avg = if s > 0 { stats.total_ms.load(Ordering::Relaxed) / s } else { 0 };
        println!(
            "t={:>4}s sessions={} rpcs={} errors={} cr={} avg={}ms max={}ms",
            t0.elapsed().as_secs(),
            s,
            stats.rpcs.load(Ordering::Relaxed),
            stats.errors.load(Ordering::Relaxed),
            stats.crs.load(Ordering::Relaxed),
            avg,
            stats.max_ms.load(Ordering::Relaxed)
        );
        if duration > 0 && t0.elapsed().as_secs() >= duration {
            return Ok(());
        }
    }
}

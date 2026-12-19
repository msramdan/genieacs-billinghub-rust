//! BillingHub ACS — TR-069 (CWMP) Auto Configuration Server written in Rust.
//!
//! One binary runs four listeners:
//! * CWMP (default :7547)  — CPE/ONT sessions (Inform, RPCs)
//! * NBI  (default :7557)  — GenieACS-compatible northbound REST API (billing integration)
//! * UI   (default :3000)  — admin web dashboard
//! * FS   (default :7567)  — firmware file server for Download RPC
//!
//! Storage is a single SQLite file (WAL mode). No MongoDB / Node.js required.

pub mod app;
pub mod auth;
pub mod config;
pub mod cr;
pub mod cwmp;
pub mod db;
pub mod fs;
pub mod import;
pub mod l2tp;
pub mod nbi;
pub mod query;
pub mod rules;
pub mod settings;
pub mod sim;
pub mod soap;
pub mod tasks;
pub mod ui;
pub mod util;

pub use app::{start, App, Servers};
pub use config::Config;

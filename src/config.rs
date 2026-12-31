use clap::Parser;
use std::{net::IpAddr, path::PathBuf};

/// A routing controller for NMOS devices.
#[derive(Debug, Clone, Parser)]
#[command(version)]
pub struct Config {
    /// The address the web UI is served at.
    #[arg(long, env = "NMOUSE_BIND_ADDRESS", default_value = "0.0.0.0")]
    pub bind_address: IpAddr,
    /// The port the web UI is served at.
    #[arg(long, short, env = "NMOUSE_PORT", default_value_t = 8080)]
    pub port: u16,
    /// Where the settings are stored.
    #[arg(long, env = "NMOUSE_DATA_DIR", default_value = "./data")]
    pub data_dir: PathBuf,
    /// The registry to use, e.g. http://registry:80, unless the preferences have one. It is
    /// discovered by default.
    #[arg(long, env = "NMOUSE_REGISTRY_URL")]
    pub registry_url: Option<String>,
    /// The domain to browse for registries via unicast DNS-SD instead of the DNS search domains.
    #[arg(long, env = "NMOUSE_DNS_SD_DOMAIN")]
    pub dns_sd_domain: Option<String>,
    /// Whether worterbuch is read-only for everyone but nmouse. Not an option, so that release
    /// builds are always protected. Debug builds aren't, for accessing worterbuch directly.
    #[arg(skip = !cfg!(debug_assertions))]
    pub access_control: bool,
}

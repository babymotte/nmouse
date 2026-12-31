//! A routing controller for NMOS devices.

pub mod auth;
pub mod config;
pub mod connection;
pub mod keys;
pub mod model;
pub mod presets;
pub mod publish;
pub mod registry;
pub mod rest;
pub mod settings;

use crate::{
    auth::Tokens,
    config::Config,
    connection::{
        client::ConnectionClient,
        endpoint::EndpointReader,
        mapping::{Mapper, MappingReader},
        monitor::Monitors,
        reader,
        route::Router,
        switch::Switcher,
    },
    model::SharedModel,
    presets::Presets,
    registry::discovery::RegistrySettings,
    settings::{Settings, SettingsStore},
};
use axum_server::Handle;
use miette::{Context, IntoDiagnostic, Result};
use std::{
    convert::Infallible,
    net::{Ipv4Addr, SocketAddr},
    sync::Arc,
    time::Duration,
};
use tokio::{
    net::TcpListener,
    select,
    sync::{Notify, watch},
};
use tosub::Subsystem;
use tracing::{info, warn};
use worterbuch::{PersistenceMode, server::axum::build_worterbuch_router};

/// Starts nmouse and returns the address it is listening on.
pub async fn start(subsys: &Subsystem, config: Config) -> Result<SocketAddr> {
    let address = SocketAddr::new(config.bind_address, config.port);
    let listener = TcpListener::bind(address)
        .await
        .into_diagnostic()
        .wrap_err_with(|| format!("Could not listen on {address}"))?;
    let address = listener.local_addr().into_diagnostic()?;

    let client = ConnectionClient::new()
        .into_diagnostic()
        .wrap_err("Could not set up HTTP")?;
    let registry_client = registry::subscription::http_client()
        .into_diagnostic()
        .wrap_err("Could not set up HTTP")?;

    let tokens = config.access_control.then(Tokens::default);
    if tokens.is_none() {
        warn!(
            "Everyone who can reach nmouse can write to worterbuch because this is a debug build."
        );
    }
    tokio::fs::create_dir_all(&config.data_dir)
        .await
        .into_diagnostic()
        .wrap_err_with(|| format!("Could not create {}", config.data_dir.display()))?;
    let mut wb_config = worterbuch::Config::new(None).await.into_diagnostic()?;
    wb_config.persistence_mode = PersistenceMode::SQLite;
    wb_config.use_persistence = true;
    wb_config.data_dir = config.data_dir.display().to_string();
    wb_config.ws_endpoint = None;
    wb_config.tcp_endpoint = None;
    wb_config.unix_endpoint = None;
    wb_config.quic_endpoint = None;
    wb_config.web_root_path = None;
    wb_config.auth_token_key = tokens.as_ref().map(|t| t.secret().to_owned());
    let worterbuch = worterbuch::spawn_worterbuch(subsys, wb_config, None)
        .await
        .into_diagnostic()?;
    let wb = worterbuch_client::local_client_wrapper(worterbuch.clone());
    // left over from the last run
    wb.pdelete_generic(format!("{}/#", keys::STATE), true)
        .await
        .into_diagnostic()?;

    let settings = SettingsStore::load(wb.clone()).await;
    let (model, changes) = SharedModel::new();
    let router = Router::new(model.clone(), client.clone(), settings.subscribe());
    let presets = Presets::load(model.clone(), settings.clone()).await;
    let mapper = Mapper::new(model.clone(), client.clone());
    let switcher = Switcher::load(
        subsys.clone(),
        model.clone(),
        router.clone(),
        mapper.clone(),
        settings.clone(),
    )
    .await;
    let monitors = Monitors::new(model.clone());

    macro_rules! spawn {
        ($name:literal, $run:expr) => {
            subsys.spawn($name, async move |s: Subsystem| {
                $run(s).await;
                Ok::<(), Infallible>(())
            });
        };
    }

    let (registry_settings_tx, registry_settings) =
        watch::channel(wanted_registry(&settings.subscribe().borrow(), &config));
    {
        let mut settings = settings.subscribe();
        spawn!("registry-settings", async |s: Subsystem| loop {
            select! {
                changed = settings.changed() => if changed.is_err() { break },
                _ = s.shutdown_requested() => break,
            }
            let wanted = wanted_registry(&settings.borrow_and_update(), &config);
            registry_settings_tx.send_if_modified(|current| {
                let modified = *current != wanted;
                *current = wanted;
                modified
            });
        });
    }
    let (services_tx, services) = watch::channel(Vec::new());
    let requery = Arc::new(Notify::new());
    {
        let requery = requery.clone();
        spawn!("discovery", |s| registry::discovery::run(
            s,
            registry_settings,
            services_tx,
            requery
        ));
    }
    {
        let (model, router, settings) = (model.clone(), router.clone(), settings.clone());
        spawn!("restore", |s| connection::restore::run(
            s, model, router, settings, changes
        ));
    }
    {
        let (model, reader) = (model.clone(), EndpointReader(client.clone()));
        spawn!("endpoints", |s| reader::run(s, model, reader));
    }
    {
        let (model, reader) = (model.clone(), MappingReader(client));
        spawn!("mappings", |s| reader::run(s, model, reader));
    }
    {
        let monitors = monitors.clone();
        spawn!("monitors", |s| monitors.run(s));
    }
    {
        let model = model.clone();
        spawn!("publisher", |s| publish::run(s, model, wb));
    }
    {
        let model = model.clone();
        spawn!("registry", |s| registry::subscription::run(
            s,
            model,
            services,
            requery,
            registry_client
        ));
    }

    let app = build_worterbuch_router(
        subsys,
        worterbuch,
        false,
        address.port(),
        Ipv4Addr::LOCALHOST.into(),
        true,
    )
    .await
    .into_diagnostic()?
    .merge(rest::routes(rest::Api {
        model,
        router,
        mapper,
        switcher,
        presets,
        monitors,
        settings,
        tokens,
    }));
    let handle = Handle::new();
    let server = axum_server::from_tcp(listener.into_std().into_diagnostic()?)
        .into_diagnostic()?
        .handle(handle.clone());
    subsys.spawn("web-server", async move |s: Subsystem| {
        let mut serve =
            Box::pin(server.serve(app.into_make_service_with_connect_info::<SocketAddr>()));
        select! {
            result = &mut serve => result,
            _ = s.shutdown_requested() => {
                handle.graceful_shutdown(Some(Duration::from_secs(1)));
                serve.await
            }
        }
    });
    info!("The web UI is available at http://{address}");
    Ok(address)
}

fn wanted_registry(settings: &Settings, config: &Config) -> RegistrySettings {
    RegistrySettings {
        url: settings
            .registry_url
            .clone()
            .or_else(|| config.registry_url.clone()),
        domain: config.dns_sd_domain.clone(),
    }
}

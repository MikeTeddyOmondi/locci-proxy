use std::sync::Arc;
use tokio::signal::unix::{SignalKind, signal};
use tracing::{error, info};

#[cfg(target_env = "musl")]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

mod api;
mod config;
mod errors;
mod metrics;
mod services;

use config::{OperationMode, UnifiedConfig, cli::parse_cli};
use errors::ProxyResult;
use services::{Proxy, ServiceManager};

fn main() -> ProxyResult<()> {
    // Load .env first so RUST_LOG is in the environment before anything reads it.
    dotenvy::dotenv().ok();

    let cli = parse_cli();

    // Config is loaded before tracing so we can use the log level it specifies.
    // Any errors here go to stderr via eprintln since the subscriber isn't up yet.
    let mut config = UnifiedConfig::load_from_file(&cli.config).unwrap_or_else(|e| {
        eprintln!("error: {e}");
        std::process::exit(1);
    });

    // Initialise tracing.
    // Priority: RUST_LOG env var  >  config.yaml logging.level  >  "info"
    {
        use tracing_subscriber::EnvFilter;
        let config_level = config
            .logging
            .as_ref()
            .map(|l| l.level.as_str())
            .unwrap_or("info");
        let filter =
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(config_level));
        tracing_subscriber::fmt().with_env_filter(filter).init();
    }

    // CLI overrides
    if let Some(mode_str) = &cli.mode {
        config.mode = match mode_str.as_str() {
            "lb" => OperationMode::LoadBalancer,
            "gateway" => OperationMode::ApiGateway,
            other => {
                eprintln!("error: unknown mode '{other}' — use lb | gateway");
                std::process::exit(1);
            }
        };
    }
    if let Some(bind) = &cli.bind {
        config.server.bind_address = bind.clone();
    }

    if let Err(e) = config.validate() {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
    let api = &config.control_api;
    if api.enabled && !api.is_loopback() && api.key().is_some_and(|k| k.len() < 32) {
        tracing::warn!(
            bind = %api.bind_address,
            "control_api.api_key is shorter than 32 characters on a non-loopback address"
        );
    }

    info!(
        mode = ?config.mode,
        bind = %config.server.bind_address,
        "Starting Locci Proxy"
    );

    // Force-initialise all metric descriptors so they appear in scrape output
    // from startup, before any requests arrive.
    metrics::init();

    // Pingora owns its runtime; plain fn main() + run_forever() is required.
    let pingora_server_config = {
        let mut server_conf = pingora_core::server::configuration::ServerConf::default();
        if let Some(w) = config.server.workers {
            server_conf.threads = w;
        }
        if let Some(n) = config
            .server
            .connection_pool
            .as_ref()
            .and_then(|p| p.max_idle)
        {
            server_conf.upstream_keepalive_pool_size = n;
        }
        server_conf
    };
    let mut server =
        pingora_core::server::Server::new_with_opt_and_conf(None, pingora_server_config);
    server.bootstrap();

    let setup = match config.mode {
        OperationMode::LoadBalancer => {
            services::lb::add_lb_service(&mut server, &config).map(Proxy::Lb)
        }
        OperationMode::ApiGateway => {
            services::gateway::add_gateway_service(&mut server, &config).map(Proxy::Gateway)
        }
    };
    let proxy = setup.unwrap_or_else(|e| {
        eprintln!("error: {e}");
        std::process::exit(1);
    });
    let manager = Arc::new(ServiceManager::new(config.clone(), proxy));

    // SIGHUP reload and the control API share one tokio runtime in a background thread.
    // The handler and listener are set up here, before serving: an early SIGHUP must not
    // kill the process, and a busy control port must stop startup.
    let rt = tokio::runtime::Runtime::new().expect("start tokio runtime");
    let (mut hup, control) = {
        let _guard = rt.enter();
        let hup = signal(SignalKind::hangup()).expect("install SIGHUP handler");
        let control = config.control_api.enabled.then(|| {
            api::bind(&config.control_api).unwrap_or_else(|e| {
                eprintln!("error: {e}");
                std::process::exit(1);
            })
        });
        (hup, control)
    };
    let config_path = cli.config.clone();
    std::thread::spawn(move || {
        rt.block_on(async move {
            let mgr = manager.clone();
            tokio::spawn(async move {
                while hup.recv().await.is_some() {
                    match mgr.reload_from_file(&config_path) {
                        Ok(()) => info!(path = %config_path, "config reloaded"),
                        Err(e) => error!(path = %config_path, "reload failed, keeping current config: {e}"),
                    }
                }
            });
            match control {
                Some(listener) => api::start_control_api(manager, listener).await,
                None => std::future::pending::<()>().await,
            }
        });
    });

    server.run_forever();
}

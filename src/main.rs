#[cfg(not(feature = "servelet-surface"))]
use hub_lib::routes;
use hub_lib::types::GatewayConfig;
use hub_lib::{config, state::AppState};
use std::sync::Arc;
// The management server's tracing layer is axum's in both arms: the management router is a
// separate surface and moves with its own slice.
use tower_http::trace::TraceLayer;
use tracing::{Level, debug, error, info};

// Always import database components - mode detection happens at runtime
use {hub_lib::management::db_based_config_integration, sqlx::PgPool, std::time::Duration};

#[allow(dead_code)]
const DEFAULT_CONFIG_PATH: &str = "config.yaml";
const DEFAULT_PORT: &str = "3000";
const DEFAULT_MANAGEMENT_PORT: &str = "8080";
const DEFAULT_DB_POLL_INTERVAL_SECONDS: u64 = 30;

// Error handling constants
const MAX_CONSECUTIVE_FAILURES: u32 = 5;
const MAX_BACKOFF_SECONDS: u64 = 300; // 5 minutes

#[derive(Debug, Clone)]
pub enum ConfigMode {
    Yaml { path: String },
    Database { pool: PgPool },
}

type ConfigProvider =
    Arc<hub_lib::management::services::config_provider_service::ConfigProviderService>;

async fn determine_config_mode() -> anyhow::Result<ConfigMode> {
    // Check HUB_MODE environment variable first
    match std::env::var("HUB_MODE").as_deref() {
        Ok("database") => {
            debug!("HUB_MODE=database detected. Initializing database mode.");
            let database_url = std::env::var("DATABASE_URL")
                .map_err(|e| anyhow::anyhow!("DATABASE_URL not set for database mode: {e}"))?;

            debug!("Connecting to database: {}", database_url);

            // Use connection pool with optimized settings
            let pool = PgPool::connect(&database_url).await.map_err(|e| {
                anyhow::anyhow!("Failed to connect to database at {database_url}: {e}")
            })?;

            info!("Database connection established successfully.");
            Ok(ConfigMode::Database { pool })
        }
        Ok("yaml") => {
            debug!("HUB_MODE=yaml detected. Using YAML configuration mode.");
            let config_path = std::env::var("CONFIG_FILE_PATH")
                .unwrap_or_else(|_| DEFAULT_CONFIG_PATH.to_string());
            Ok(ConfigMode::Yaml { path: config_path })
        }
        Ok(invalid_mode) => {
            error!(
                "Invalid HUB_MODE '{}'. Valid options: 'yaml', 'database'",
                invalid_mode
            );
            Err(anyhow::anyhow!("Invalid HUB_MODE: {invalid_mode}"))
        }
        Err(_) => {
            // HUB_MODE not set, fallback to yaml mode
            debug!("HUB_MODE not set. Defaulting to YAML configuration mode.");
            let config_path = std::env::var("CONFIG_FILE_PATH")
                .unwrap_or_else(|_| DEFAULT_CONFIG_PATH.to_string());
            Ok(ConfigMode::Yaml { path: config_path })
        }
    }
}

async fn get_initial_config_and_services(
    mode: ConfigMode,
) -> anyhow::Result<(GatewayConfig, Option<axum::Router>, Option<ConfigProvider>)> {
    match mode {
        ConfigMode::Database { pool } => {
            debug!("Initializing database-based configuration.");

            let db_integration = db_based_config_integration(pool).await?;
            debug!("Database integration initialized successfully.");

            match db_integration.config_provider.fetch_live_config().await {
                Ok(initial_db_config) => {
                    info!("Successfully fetched initial configuration from database.");

                    // Validate configuration before proceeding
                    if let Err(val_errors) =
                        config::validation::validate_gateway_config(&initial_db_config)
                    {
                        error!(
                            "Initial database configuration is invalid: {:?}. Application cannot start.",
                            val_errors
                        );
                        return Err(anyhow::anyhow!(
                            "Invalid initial database configuration: {val_errors:?}"
                        ));
                    }

                    info!(
                        "Initial database configuration validated successfully. Config has {} providers, {} models, {} pipelines.",
                        initial_db_config.providers.len(),
                        initial_db_config.models.len(),
                        initial_db_config.pipelines.len()
                    );

                    Ok((
                        initial_db_config,
                        Some(db_integration.router.clone()),
                        Some(db_integration.config_provider.clone()),
                    ))
                }
                Err(e) => {
                    error!(
                        "Failed to fetch initial configuration from database: {:?}. Application cannot start.",
                        e
                    );
                    Err(anyhow::anyhow!(
                        "Failed to fetch initial database config: {e}"
                    ))
                }
            }
        }
        ConfigMode::Yaml { path } => {
            debug!("Loading configuration from YAML file: {}", path);
            let yaml_config = config::load_config(&path).map_err(|e| {
                anyhow::anyhow!("Failed to load YAML configuration from {path}: {e}")
            })?;

            if let Err(val_errors) = config::validation::validate_gateway_config(&yaml_config) {
                error!(
                    "YAML configuration from {} is invalid: {:?}. Halting.",
                    path, val_errors
                );
                return Err(anyhow::anyhow!("Invalid YAML config: {val_errors:?}"));
            }
            debug!("YAML configuration validated successfully.");
            Ok((yaml_config, None, None))
        }
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // hub --version names the commit this binary was built from (build.rs); it runs before any config is read.
    if matches!(std::env::args().nth(1).as_deref(), Some("--version" | "-V")) {
        println!("{}", hub_lib::version::banner());
        return Ok(());
    }
    // Operator-only local derivation. Key bytes come from stdin, never argv/logs;
    // the existing API_KEY_SERVER_SECRET environment supplies the seed.
    if std::env::args().nth(1).as_deref() == Some("key-digest") {
        use std::io::Read;
        let seed = std::env::var("API_KEY_SERVER_SECRET")
            .map_err(|_| anyhow::anyhow!("API_KEY_SERVER_SECRET is required"))?;
        let mut input = String::new();
        std::io::stdin().take(1026).read_to_string(&mut input)?;
        let raw_key = input.strip_suffix('\n').unwrap_or(&input);
        let digest = hub_lib::auth::runtime_key_digest(&seed, raw_key)
            .ok_or_else(|| anyhow::anyhow!("invalid operator key or seed"))?;
        println!("{digest}");
        return Ok(());
    }
    let log_level = std::env::var("RUST_LOG")
        .ok()
        .and_then(|level| level.parse::<Level>().ok())
        .unwrap_or(Level::WARN);

    tracing_subscriber::fmt()
        .json()
        .with_max_level(log_level)
        // Seam B: every log line is written through the one redaction function, so no log
        // site can bypass it by forgetting to redact its own fields.
        .with_writer(|| hub_lib::redact::RedactingWriter::new(std::io::stdout()))
        .init();

    info!("Starting Traceloop Hub Gateway...");

    let config_mode = determine_config_mode().await?;
    info!("Configuration mode determined: {:?}", config_mode);

    let (initial_config, management_router_opt, config_provider_opt) =
        get_initial_config_and_services(config_mode.clone()).await?;

    let app_state = Arc::new(
        AppState::new(initial_config)
            .map_err(|e| anyhow::anyhow!("Failed to create app state: {e}"))?,
    );

    // Create LLM Gateway router. On the house stack the process serves servelet; the axum
    // router is still built when the feature is off, because axum is the default until the
    // port is finished.
    #[cfg(not(feature = "servelet-surface"))]
    let gateway_router = routes::create_router(app_state.clone());

    // Start configuration polling only in database mode
    if let Some(config_provider) = config_provider_opt {
        // Clone Arcs for the poller task
        let poller_app_state = app_state.clone();
        let poller_config_provider = config_provider.clone();

        let poll_interval_seconds = std::env::var("DB_POLL_INTERVAL_SECONDS")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(DEFAULT_DB_POLL_INTERVAL_SECONDS);
        let poll_duration = Duration::from_secs(poll_interval_seconds);

        info!(
            "Starting database configuration poller with interval: {:?}.",
            poll_duration
        );
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(poll_duration);
            let mut consecutive_failures = 0u32;

            loop {
                interval.tick().await;
                debug!("Polling database for configuration updates...");

                match poller_config_provider.fetch_live_config().await {
                    Ok(new_config) => {
                        consecutive_failures = 0; // Reset failure counter on success

                        debug!("Successfully fetched configuration from database.");
                        debug!(
                            "Config has {} providers, {} models, {} pipelines",
                            new_config.providers.len(),
                            new_config.models.len(),
                            new_config.pipelines.len()
                        );

                        // Use AppState's efficient change detection - it handles validation internally
                        match poller_app_state.update_config(new_config) {
                            Ok(()) => {
                                debug!("Configuration update completed successfully.");
                            }
                            Err(update_err) => {
                                error!("Failed to apply updated configuration: {:?}", update_err);
                            }
                        }
                    }
                    Err(e) => {
                        consecutive_failures += 1;

                        if consecutive_failures <= MAX_CONSECUTIVE_FAILURES {
                            error!(
                                "Failed to fetch configuration from DB (attempt {}/{}): {:?}",
                                consecutive_failures, MAX_CONSECUTIVE_FAILURES, e
                            );
                        } else {
                            error!(
                                "Failed to fetch configuration from DB {} consecutive times. Will keep retrying but reducing log verbosity.",
                                consecutive_failures
                            );
                        }

                        if consecutive_failures > 3 {
                            let backoff_duration = std::cmp::min(
                                poll_duration * consecutive_failures,
                                Duration::from_secs(MAX_BACKOFF_SECONDS),
                            );
                            debug!("Applying backoff: {:?}", backoff_duration);
                            tokio::time::sleep(backoff_duration).await;
                        }
                    }
                }
            }
        });
    }

    // The gateway's application. On the house stack the servelet surface carries its own
    // tracing layer (one span per request, the same fields); on axum the TraceLayer is added
    // here.
    #[cfg(not(feature = "servelet-surface"))]
    let gateway_app = gateway_router
        .layer(TraceLayer::new_for_http().make_span_with(hub_lib::redact::RedactedMakeSpan));
    #[cfg(feature = "servelet-surface")]
    let gateway_app = hub_lib::routes_servelet::create_servelet_router(app_state.clone());

    // Get port configurations
    let gateway_port = std::env::var("PORT").unwrap_or_else(|_| DEFAULT_PORT.to_string());
    // HUB_BIND_HOST (default 0.0.0.0, unchanged): set 127.0.0.1 to keep the gateway on loopback
    // (the /v1 routes are not behind the API-key middleware, which guards /api/v1 and /metrics).
    let bind_host = std::env::var("HUB_BIND_HOST").unwrap_or_else(|_| "0.0.0.0".to_string());
    let gateway_bind_address = format!("{bind_host}:{gateway_port}");

    info!("Starting LLM Gateway server on {}", gateway_bind_address);
    let gateway_listener = tokio::net::TcpListener::bind(&gateway_bind_address)
        .await
        .map_err(|e| {
            anyhow::anyhow!("Failed to bind LLM Gateway to {gateway_bind_address}: {e}")
        })?;

    // Phase 2.5 slice 2/2 — publish the gateway's dialkey record so
    // fleet-daemon-style probes can discover /metrics, /health, and
    // /api/v1/chat/completions via pkarr/pkarr-relay. Mirrors the
    // fleet-daemon::publish_dialkey pattern verbatim.
    hub_lib::dialkey_publish::spawn(&gateway_bind_address);

    // Start servers based on mode
    match management_router_opt {
        Some(management_router) => {
            // Database mode - start both servers
            let management_port = std::env::var("MANAGEMENT_PORT")
                .unwrap_or_else(|_| DEFAULT_MANAGEMENT_PORT.to_string());
            let management_bind_address = format!("{bind_host}:{management_port}");

            info!(
                "Starting Management API server on {}",
                management_bind_address
            );
            let management_listener = tokio::net::TcpListener::bind(&management_bind_address)
                .await
                .map_err(|e| {
                    anyhow::anyhow!(
                        "Failed to bind Management API to {management_bind_address}: {e}"
                    )
                })?;

            // Apply tracing layer to management router
            let management_app = management_router.layer(
                TraceLayer::new_for_http().make_span_with(hub_lib::redact::RedactedMakeSpan),
            );

            // `tokio::select!` cannot carry a `#[cfg]` on a branch, so the gateway's future
            // is built per arm and the select arms are plain futures.
            #[cfg(feature = "servelet-surface")]
            let gateway_server = servelet_h1::serve_gracefully(
                gateway_listener,
                gateway_app,
                Duration::from_secs(30),
            );
            #[cfg(not(feature = "servelet-surface"))]
            let gateway_server = axum::serve(gateway_listener, gateway_app);

            tokio::select! {
                res = gateway_server => {
                    if let Err(e) = res {
                        error!("LLM Gateway server failed: {}", e);
                    }
                },
                res = axum::serve(management_listener, management_app) => {
                    if let Err(e) = res {
                        error!("Management API server failed: {}", e);
                    }
                },
            }
        }
        None => {
            // YAML mode - only start the gateway server
            #[cfg(feature = "servelet-surface")]
            {
                servelet_h1::serve_gracefully(
                    gateway_listener,
                    gateway_app,
                    Duration::from_secs(30),
                )
                .await
                .map_err(|e| anyhow::anyhow!("LLM Gateway server failed: {e}"))?;
            }
            #[cfg(not(feature = "servelet-surface"))]
            {
                let app = gateway_app;
                axum::serve(gateway_listener, app)
                    .await
                    .map_err(|e| anyhow::anyhow!("LLM Gateway server failed: {e}"))?;
            }
        }
    }

    Ok(())
}

//! Low-latency browser viewer for Swann DVR cameras.
//!
//! Each camera being watched runs one `ffmpeg -c:v copy`, shared by all its
//! viewers, which repackages the DVR's H.264 stream into fragmented MP4 without
//! re-encoding. The browser decodes it with Media Source Extensions, so the
//! server does very little work.

mod auth;
mod cameras;
mod config;
mod devices;
mod dvr;
mod feed;
mod ffmpeg;
mod files;
mod health;
mod limit;
mod mp4;
mod pages;
mod problem;
mod proxy;
mod recordings;
mod replay;
mod saves;
mod setup;
mod snapshot;
mod source;
mod spool;
mod stream;
mod tls;
mod uploader;

#[cfg(test)]
mod admin_tests;
#[cfg(test)]
mod e2e;
#[cfg(test)]
mod tests;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::DefaultBodyLimit;
use axum::middleware::{from_fn, from_fn_with_state};
use axum::response::Redirect;
use axum::routing::{get, post};
use axum::Router;
use axum_server::tls_rustls::RustlsAcceptor;
use hyper_util::rt::TokioTimer;

use cameras::Names;
use config::Config;
use devices::Devices;
use dvr::{Dvr, Timing};
use feed::Feeds;
use limit::Limiter;
use recordings::Recordings;
use saves::Saves;
use snapshot::Snapshots;

/// Time allowed for a request's headers, and for an idle connection to be reused.
const HEADER_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone)]
pub struct AppState {
    pub cfg: Arc<Config>,
    pub devices: Arc<Devices>,
    pub snapshots: Arc<Snapshots>,
    pub feeds: Arc<Feeds>,
    pub sign_ins: Arc<Limiter>,
    pub recordings: Arc<Recordings>,
    pub saves: Arc<Saves>,
    pub names: Arc<Names>,
    pub connections: Arc<tls::Connections>,
    pub started: Instant,
}

impl AppState {
    fn new(cfg: Arc<Config>, timing: Timing) -> Self {
        let (user, pass) = (&cfg.dvr_user, &cfg.dvr_pass);
        let dvr = Dvr::new(&cfg.dvr_host, cfg.dvr_port, user, pass, timing);
        AppState {
            devices: Arc::new(Devices::load(
                &format!("{}/devices.json", cfg.data_dir),
                &cfg.ui_password,
            )),
            snapshots: Arc::new(Snapshots::new(&cfg.cameras)),
            feeds: Feeds::new(cfg.clone()),
            sign_ins: Arc::new(Limiter::for_passwords()),
            saves: Saves::new(&cfg, &dvr),
            names: Arc::new(Names::load(&cfg)),
            connections: Arc::default(),
            started: Instant::now(),
            recordings: Recordings::new(dvr, &cfg.cameras),
            cfg,
        }
    }
}

fn router(state: AppState) -> Router {
    let api = Router::new()
        .route("/api/devices", get(auth::devices_list))
        .route("/api/health", get(health::handler))
        .route("/api/password", post(auth::prove_handler))
        .route("/api/cameras/{id}/name", post(cameras::rename_handler))
        .route("/api/cameras/{id}/restart", post(cameras::restart_handler))
        .route("/api/recordings", get(recordings::list_handler))
        .route("/api/recordings/days", get(recordings::days_handler))
        .route(
            "/api/saves",
            get(saves::list_handler).post(saves::add_handler),
        )
        .route("/api/saves/{id}/retry", post(saves::retry_handler))
        .route("/api/saves/{id}/cancel", post(saves::cancel_handler))
        .route_layer(from_fn_with_state(state.clone(), auth::api));
    Router::new()
        .route("/", get(pages::index))
        .route("/recordings", get(pages::index))
        .route("/admin", get(pages::index))
        .route("/static/{version}/{file}", get(pages::static_file))
        .route("/login", get(auth::login_page).post(auth::login_submit))
        .route("/logout", post(auth::logout))
        .route(
            "/devices",
            // The address of the old devices page, which may be bookmarked.
            get(|| async { Redirect::to("/admin") }).post(auth::devices_remove),
        )
        .route("/snap/{cam}", get(snapshot::handler))
        .route("/ws/{cam}", get(stream::ws_handler))
        .route("/ws/playback/{cam}", get(replay::ws_handler))
        .route("/log", post(pages::client_log))
        .route("/manifest.webmanifest", get(pages::manifest))
        .route("/icon.svg", get(pages::icon_svg))
        .route("/icon-192.png", get(pages::icon_192))
        .route("/icon-512.png", get(pages::icon_512))
        .route("/apple-touch-icon.png", get(pages::apple_touch_icon))
        .route("/healthz", get(|| async { "ok" }))
        .merge(api)
        // Nothing that a page sends is longer, and signing in is open to anyone.
        .layer(DefaultBodyLimit::max(pages::MAX_BODY))
        .layer(from_fn_with_state(state.clone(), auth::hurry_strangers))
        .layer(from_fn(auth::same_origin))
        .layer(from_fn(pages::time_limit))
        .layer(from_fn(pages::security_headers))
        .layer(from_fn_with_state(state.clone(), auth::make_way))
        .with_state(state)
}

#[tokio::main]
async fn main() {
    let done = match std::env::args().nth(1).as_deref() {
        Some("setup") => Some(setup::run().map_err(|e| format!("setup failed: {e}"))),
        Some("uploader") => Some(uploader::run().await),
        Some("proxy") => Some(proxy::run().await),
        _ => None,
    };
    if let Some(result) = done {
        if let Err(e) = result {
            eprintln!("{e}");
            std::process::exit(1);
        }
        return;
    }

    let cfg = Arc::new(Config::from_env());
    let state = AppState::new(cfg.clone(), Timing::default());
    state.snapshots.warm_up(&cfg);
    let (devices, saves) = (state.devices.clone(), state.saves.clone());
    tokio::spawn(saves.clone().run());

    let connections = state.connections.clone();
    let app = router(state);

    let handle = axum_server::Handle::new();
    tokio::spawn(shutdown_on_signal(handle.clone()));
    if let Err(e) = serve(&cfg, app, connections, handle).await {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
    devices.flush();
    saves.flush();
    println!("stopped");
}

/// Serves the site over TLS until `handle` is told to stop.
async fn serve(
    cfg: &Config,
    app: Router,
    connections: Arc<tls::Connections>,
    handle: axum_server::Handle<SocketAddr>,
) -> Result<(), String> {
    // ring lacks post-quantum key exchange, which isn't needed for a LAN/Tailscale service.
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();

    let dir = &cfg.data_dir;
    let tls = tls::load(dir, &cfg.tls_hosts)
        .await
        .map_err(|e| format!("could not prepare TLS certificate in {dir}: {e}"))?;
    tokio::spawn(tls::keep_renewed(
        tls.clone(),
        cfg.data_dir.clone(),
        cfg.tls_hosts.clone(),
    ));

    let addr = SocketAddr::from(([0, 0, 0, 0], cfg.port));
    println!(
        "listening on https://{addr} (cameras {:?}, certificate for {})",
        cfg.cameras,
        cfg.tls_hosts.join(", ")
    );
    let acceptor = RustlsAcceptor::new(tls).acceptor(tls::Limited(connections));
    let mut server = axum_server::bind(addr).acceptor(acceptor).handle(handle);
    let http = server.http_builder();
    http.http1()
        .timer(TokioTimer::new())
        .header_read_timeout(HEADER_TIMEOUT);
    // Not offered, but a client can still start HTTP/2 unasked.
    http.http2()
        .timer(TokioTimer::new())
        .keep_alive_interval(HEADER_TIMEOUT)
        .max_concurrent_streams(16);
    server
        .serve(app.into_make_service_with_connect_info::<SocketAddr>())
        .await
        .map_err(|e| format!("server stopped: {e}"))
}

/// Stops the server on Ctrl+C or SIGTERM. Open streams are closed at once; dropping
/// them kills their ffmpeg processes.
async fn shutdown_on_signal(handle: axum_server::Handle<SocketAddr>) {
    stop_signal().await;
    println!("shutting down");
    handle.shutdown();
}

/// Waits for Ctrl+C or SIGTERM (`docker stop`). As PID 1 in a container the process
/// would otherwise ignore SIGTERM and be killed after the grace period.
pub async fn stop_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let term = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut s) => {
                s.recv().await;
            }
            Err(_) => std::future::pending().await,
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! {
        () = ctrl_c => {},
        () = term => {},
    }
}

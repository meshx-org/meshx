//! The wash-runtime host `meshx dev` runs: the dev plugin set (local
//! keyvalue and blobstore, the `meshx:query` store, fiber authz) behind an
//! HTTP ingress routed by `Host` header, which trusts principal headers from
//! loopback peers.
//!
//! Dev only. `meshx host` builds its own, smaller host (see `cli::host`);
//! nothing here is meant to be shared with it.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context as _, ensure};
use fiber_authz_cedar::{AuthzEngine, PRINCIPAL_EMAIL_HEADER, PRINCIPAL_SUB_HEADER};
use tracing::{debug, info};
use wash_runtime::host::Host;
use wash_runtime::host::http::{Ingress, IngressPeer, TlsConfig};
use wash_runtime::observability::{MeterKind, Meters};
use wash_runtime::plugin::{
    wasi_blobstore::FilesystemBlobstore,
    wasi_config::DynamicConfig,
    wasi_keyvalue::{FilesystemKeyValue, InMemoryKeyValue},
    wasi_logging::TracingLogger,
    wasi_otel::WasiOtel,
    wasmcloud_messaging::{InMemoryMessaging, NatsMessaging},
};
use wash_runtime::washlet::{NatsConnectionOptions, connect_nats};

use crate::dev_router::DevRouter;

/// Certificate files for an HTTPS ingress.
#[derive(Debug, Clone)]
pub(crate) struct TlsPaths {
    pub cert: PathBuf,
    pub key: PathBuf,
    /// CA for verifying client certificates; none means clients are not asked
    /// for one.
    pub ca: Option<PathBuf>,
}

/// What to build the host with.
#[derive(Debug, Clone)]
pub(crate) struct HostOptions {
    /// Where the workload HTTP ingress listens.
    pub http_addr: SocketAddr,
    /// Serve HTTPS with these files; none serves plain HTTP.
    pub tls: Option<TlsPaths>,
    /// Keep plain `wasi:keyvalue` buckets in this folder; none keeps them in
    /// memory.
    pub keyvalue_path: Option<PathBuf>,
    /// Root folder for plain `wasi:blobstore` containers. Created if missing.
    pub blobstore_root: PathBuf,
    /// Offer `wasi:otel`, so components export their own telemetry through
    /// this process's OpenTelemetry exporters.
    pub wasi_otel: bool,
    /// What to measure about guests (`--meters`).
    pub meters: MeterKind,
    /// Serve `wasmcloud:messaging` through this NATS server; none keeps
    /// messages in memory, within each workload.
    pub nats_url: Option<String>,
}

/// A started host and the router its ingress uses.
pub(crate) struct RunningHost {
    pub host: Arc<Host>,
    /// Shares state with the ingress, so a command can bind a workload's
    /// egress secrets before starting it.
    pub router: DevRouter,
    /// `http` or `https`, for telling the user where to send requests.
    pub scheme: &'static str,
}

/// Build and start the host.
pub(crate) async fn start(options: HostOptions) -> anyhow::Result<RunningHost> {
    // rustls needs a process-wide crypto provider for HTTPS ingress and for
    // outgoing HTTPS (where secrets are substituted).
    wash_runtime::init_crypto();

    // As in upstream `wash dev`, enable the host side of loopback access. A
    // workload must still list each loopback host and port explicitly in
    // `allowedHosts`; a `*` entry never grants loopback.
    let socket_policy = Arc::new(wash_runtime::sockets::policy::SocketPolicy {
        host_loopback_enabled: true,
        host_owned_ports: Some(wash_runtime::host::ports::PortTable::new()),
        ..Default::default()
    });
    let engine = wash_runtime::engine::Engine::builder()
        .with_socket_policy(socket_policy)
        .with_fuel_consumption(options.meters.consumes_fuel())
        .build()?;
    let mut host_builder = Host::builder()
        .with_engine(engine)
        .with_meters(Meters::new(options.meters));

    host_builder = host_builder.with_plugin(Arc::new(DynamicConfig::default()))?;

    tokio::fs::create_dir_all(&options.blobstore_root)
        .await
        .with_context(|| {
            format!(
                "failed to create blobstore root directory {}",
                options.blobstore_root.display()
            )
        })?;
    debug!(path = %options.blobstore_root.display(), "using blobstore root directory");

    // Route by Host header, as configured on each workload's
    // wasi:http/incoming-handler interface, and hold each workload's egress
    // secrets.
    let router = DevRouter::default();
    let mut ingress_builder = Ingress::builder(router.clone(), options.http_addr)
        // The authz principal travels in these headers. Ingress strips them
        // unless the peer is trusted: on loopback (a local gateway or a dev
        // running curl) or presenting a verified client certificate.
        .protected_gateway_headers([
            reqwest::header::HeaderName::from_static(PRINCIPAL_SUB_HEADER),
            reqwest::header::HeaderName::from_static(PRINCIPAL_EMAIL_HEADER),
        ])
        .trusted_gateway(|peer: &IngressPeer| {
            peer.addr().ip().is_loopback() || peer.client_certificate().is_some()
        });

    let scheme = if let Some(tls_paths) = &options.tls {
        ensure!(
            tls_paths.cert.exists(),
            "TLS certificate file does not exist: {}",
            tls_paths.cert.display()
        );
        ensure!(
            tls_paths.key.exists(),
            "TLS private key file does not exist: {}",
            tls_paths.key.display()
        );
        let mut tls = TlsConfig::new(&tls_paths.cert, &tls_paths.key);
        if let Some(ca_path) = &tls_paths.ca {
            ensure!(
                ca_path.exists(),
                "CA certificate file does not exist: {}",
                ca_path.display()
            );
            tls = tls.with_ca(ca_path);
        }
        ingress_builder = ingress_builder.tls(tls);
        debug!("TLS configured - server will use HTTPS");
        "https"
    } else {
        debug!("No TLS configuration provided - server will use HTTP");
        "http"
    };
    let ingress = ingress_builder.build().await?;
    host_builder = host_builder.with_http_handler(Arc::new(ingress));

    host_builder = host_builder.with_plugin(Arc::new(TracingLogger::default()))?;
    host_builder = host_builder.with_plugin(Arc::new(AuthzEngine::default()))?;
    // `meshx:query`: each binding names its own database in its config.
    host_builder = host_builder.with_plugin(Arc::new(meshx_query_store::QueryStore::new()))?;
    // Plain (unnamed) wasi:keyvalue and wasi:blobstore imports
    if let Some(path) = &options.keyvalue_path {
        tokio::fs::create_dir_all(path)
            .await
            .with_context(|| format!("failed to create keyvalue directory {}", path.display()))?;
        info!(path = %path.display(), "wasi:keyvalue stored on disk");
        host_builder = host_builder.with_plugin(Arc::new(FilesystemKeyValue::new(path.clone())))?;
    } else {
        host_builder = host_builder.with_plugin(Arc::new(InMemoryKeyValue::default()))?;
    }
    host_builder =
        host_builder.with_plugin(Arc::new(FilesystemBlobstore::new(&options.blobstore_root)))?;
    if options.wasi_otel {
        host_builder = host_builder.with_plugin(Arc::new(WasiOtel::default()))?;
        debug!("wasi:otel enabled");
    }
    // Named-interface (`implements`) plugins: a host interface with a `name`
    // picks its backend from its own config (`backend`, `url`, ...).
    // wash-runtime only serves these when the embedder registers them.
    host_builder = host_builder.with_multiplexed_plugins()?;
    // Plain `wasmcloud:messaging`, both sides: publishing and requesting, and
    // the `handler` export's subscriptions, which only these plugins serve.
    host_builder = match &options.nats_url {
        Some(url) => {
            let mut connect = NatsConnectionOptions::default();
            connect.connect_retry = Some(std::time::Duration::from_secs(30));
            let client = connect_nats(url.as_str(), connect)
                .await
                .with_context(|| format!("failed to connect to NATS at {url}"))?;
            info!(url, "wasmcloud:messaging through NATS");
            host_builder.with_plugin(Arc::new(NatsMessaging::new(Arc::new(client))))?
        }
        None => host_builder.with_plugin(Arc::new(InMemoryMessaging::new()))?,
    };
    debug!("host plugins registered");

    let host = host_builder.build()?.start().await?;
    Ok(RunningHost {
        host,
        router,
        scheme,
    })
}

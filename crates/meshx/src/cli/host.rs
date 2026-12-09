//! `meshx host`: run a wash-runtime host that takes its workloads from a
//! controller over a control socket.
//!
//! Built the way upstream `wash host` builds its host, minus the NATS
//! control plane and NATS-backed plugins: the controller is anything speaking
//! the `host_control` envelope, over vsock from inside a VM, a Unix socket
//! or a Windows named pipe. The ingress routes by each workload's `wasi:http` `host` config, as
//! `wash host` does, and none of `meshx dev`'s local conveniences (filesystem
//! keyvalue and blobstore, loopback-trusted principal headers, the fiber authz
//! plugin) are here.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context as _;
use clap::Args;
use tracing::{error, info, warn};
use wash_runtime::engine::Engine;
use wash_runtime::host::http::{DynamicRouter, Ingress, TlsConfig};
use wash_runtime::host::workload_identity::{Ed25519LeaseVerifier, WorkloadCredentials};
use wash_runtime::host::{Host, HostConfig};
use wash_runtime::observability::Meters;
use wash_runtime::oci::OciConfig;
use wash_runtime::plugin;

mod flags;

pub use flags::{HttpClientTrustRoots, SocketEgressMode};
use flags::{
    ProcessMemoryPolicy, connection_quotas, parse_guest_memory_mode,
    parse_ip_name_lookup_grant_lifetime, parse_max_initial_guest_memory,
    parse_max_oci_component_size, parse_memory_layout, parse_tls_reload_interval,
    within_max_permits,
};
use wash_runtime::engine::WasmProposal;
use wash_runtime::engine::guest_memory::GuestMemoryMode;

use crate::cli::oci::OCI_CACHE_DIR;
use crate::cli::{CliCommand, CliContext, CommandOutput};
use crate::host_control::{
    ControlCore, ControlEndpoint, ControllerIssuer, ControllerLink, bus, transport,
};

/// Commands the bus holds before transports wait for the core.
const BUS_CAPACITY: usize = 64;

#[derive(Debug, Clone, Args)]
pub struct HostCommand {
    /// Where to take commands from: `vsock:<port>` (dial the hypervisor host
    /// from inside a VM, Linux), `unix:<path>` (dial a controller's socket)
    /// or `listen:<path>` (serve controllers on a socket, mode 0600). On
    /// Windows, `pipe:<name>` and `listen-pipe:<name>` do the same over a
    /// named pipe.
    #[arg(long = "control", env = "MESHX_HOST_CONTROL")]
    pub control: ControlEndpoint,

    /// Serve workload HTTP on this address. Unset, the host has no ingress.
    #[arg(long = "http-addr", env = "MESHX_HTTP_ADDR")]
    pub http_addr: Option<SocketAddr>,

    /// TLS certificate for the ingress.
    #[arg(long = "tls-cert-path", requires = "tls_key_path")]
    pub tls_cert_path: Option<PathBuf>,

    /// TLS private key for the ingress.
    #[arg(long = "tls-key-path", requires = "tls_cert_path")]
    pub tls_key_path: Option<PathBuf>,

    /// CA bundle for verifying client certificates at the ingress.
    #[arg(long = "tls-ca-path", requires = "tls_cert_path")]
    pub tls_ca_path: Option<PathBuf>,

    /// Pull images over plain HTTP.
    #[arg(long = "allow-insecure-registries", default_value_t = false)]
    pub allow_insecure_registries: bool,

    /// Extra CA bundles to trust for registries (PEM), comma-separated in the
    /// environment variable.
    #[arg(
        long = "oci-ca-path",
        env = "MESHX_OCI_CA_PATHS",
        value_delimiter = ','
    )]
    pub oci_ca_paths: Vec<PathBuf>,

    /// How long one image pull may take, e.g. `30s` or `2m`.
    #[arg(
        long = "registry-pull-timeout",
        value_parser = wash_runtime::duration::parse_duration,
        default_value = "30s"
    )]
    pub registry_pull_timeout: Duration,

    /// The largest component this host pulls from an OCI registry (e.g.
    /// `512MiB`).
    ///
    /// A pull holds the whole component in memory, so this bounds what one
    /// registry can make the host allocate. Unset, it is 256 MiB.
    #[arg(
        long = "max-oci-component-size",
        env = "MESHX_HOST_MAX_OCI_COMPONENT_SIZE"
    )]
    pub max_oci_component_size: Option<String>,

    /// How long to keep serving after a shutdown signal, before stopping
    /// (e.g. `10s`).
    ///
    /// Whatever sends traffic here (a load balancer, a Kubernetes Service)
    /// takes time to learn the host is going away, and a host that stops the
    /// moment it is signalled refuses the requests still in flight toward it.
    /// This is that gap: the ingress and the control channel keep answering
    /// until the delay is up. A second signal stops at once. Zero stops
    /// immediately, which is what a developer pressing Ctrl-C wants.
    #[arg(
        long = "drain-delay",
        env = "MESHX_DRAIN_DELAY",
        value_parser = wash_runtime::duration::parse_duration,
        default_value = "0s"
    )]
    pub drain_delay: Duration,

    /// Where pulled images are cached. Defaults to the meshx cache directory.
    #[arg(long = "oci-cache-dir")]
    pub oci_cache_dir: Option<PathBuf>,

    /// Offer `wasi:otel`, so components export telemetry through this
    /// process's OpenTelemetry exporters (`OTEL_*`).
    #[arg(long = "wasi-otel", default_value_t = false)]
    pub wasi_otel: bool,

    /// Offer `wasi:webgpu` (not on Windows).
    #[arg(long = "wasi-webgpu", default_value_t = false)]
    pub wasi_webgpu: bool,

    /// Let workloads reach loopback addresses they list in `allowedHosts`.
    #[arg(long = "allow-host-loopback", default_value_t = false)]
    pub allow_host_loopback: bool,

    /// Host ID the host reports to its controller; defaults to a random UUID.
    /// Use a unique ID per running host, with 1–128 ASCII letters, digits, '_' or '-'.
    #[arg(long, env = "MESHX_HOST_ID")]
    pub host_id: Option<String>,

    /// The host name to assign to the host
    #[arg(long = "host-name")]
    pub host_name: Option<String>,

    /// Environment the host advertises about itself, such as a tenant or a
    /// Kubernetes namespace, for a scheduler to keep workloads apart by.
    #[arg(long = "environment", env = "MESHX_HOST_ENVIRONMENT")]
    pub environment: Option<String>,

    /// Re-read the HTTP server's certificate, key and CA on this interval,
    /// such as `30s` or `5m` (minimum `1s`).
    ///
    /// New connections use the files once they change, and existing
    /// connections keep the configuration they started with. A file set that
    /// fails to load is logged and the current configuration is kept. Without
    /// it, the files are read once at startup. To revoke a CA, provide a
    /// replacement bundle excluding it. A deleted or empty CA file rejects
    /// every client after two consecutive reloads until a bundle with
    /// certificates loads; a malformed one keeps the previous CA trusted.
    /// An unreadable key or invalid replacement certificate chain also keeps
    /// the previous CA trusted, even if its file is deleted. Restore valid
    /// serving files or stop the host in that case. Close existing connections
    /// to revoke their negotiated trust.
    #[arg(
        long = "tls-reload-interval",
        env = "MESHX_TLS_RELOAD_INTERVAL",
        requires = "tls_cert_path",
        value_parser = parse_tls_reload_interval
    )]
    pub tls_reload_interval: Option<Duration>,

    /// Extra CA certificate bundle files (PEM) trusted for outbound HTTPS
    /// requests made by components (`wasi:http` outgoing handler), layered on
    /// top of `--http-client-trust-roots`. Use this to reach hosts behind a
    /// corporate or otherwise private CA.
    ///
    /// Accepts a comma-separated list and/or repeated flags, e.g.
    /// `--http-client-ca-path /etc/meshx/ca/corp.pem,/etc/meshx/ca/staging.pem`.
    /// Paths must not contain commas.
    #[arg(
        long = "http-client-ca-path",
        env = "MESHX_HTTP_CLIENT_CA_PATHS",
        value_delimiter = ','
    )]
    pub http_client_ca_paths: Vec<PathBuf>,

    /// Built-in trust roots for outbound HTTPS requests made by components,
    /// before `--http-client-ca-path` bundles are layered on top.
    /// `webpki-and-native` also trusts the platform store (honouring
    /// `SSL_CERT_FILE`/`SSL_CERT_DIR`); `extra-only` trusts exactly the
    /// configured bundles — the corporate-CA case of pinning a single
    /// private root.
    #[arg(
        long = "http-client-trust-roots",
        env = "MESHX_HTTP_CLIENT_TRUST_ROOTS",
        value_enum,
        default_value = "webpki"
    )]
    pub http_client_trust_roots: HttpClientTrustRoots,

    /// Client certificate chain (PEM) presented when a peer requests one
    /// during outbound HTTPS from components.
    ///
    /// The other half of `--http-client-ca-path`: that decides which servers
    /// this host will talk to, this decides who it says it is when one asks.
    /// Host-wide *and* destination-wide: every workload on this host
    /// authenticates as this identity, and it is presented to any peer that
    /// asks for a client certificate, with no per-destination scoping. A
    /// workload whose `allowed_hosts` reaches an arbitrary endpoint can
    /// therefore make the host disclose this certificate to it, so pair this
    /// with an `allowed_hosts` narrow enough to name the services it is for.
    ///
    /// Requires `--http-client-key-path`.
    #[arg(
        long = "http-client-cert-path",
        env = "MESHX_HTTP_CLIENT_CERT_PATH",
        requires = "http_client_key_path"
    )]
    pub http_client_cert_path: Option<PathBuf>,

    /// Private key (PEM) for `--http-client-cert-path`.
    #[arg(
        long = "http-client-key-path",
        env = "MESHX_HTTP_CLIENT_KEY_PATH",
        requires = "http_client_cert_path"
    )]
    pub http_client_key_path: Option<PathBuf>,

    /// Re-read the client identity on this interval, such as `30s` or `5m`.
    ///
    /// A failed refresh keeps the current credential. This option also checks
    /// certificate-chain expiry. Without it, the identity is read once.
    #[arg(
        long = "http-client-identity-refresh",
        env = "MESHX_HTTP_CLIENT_IDENTITY_REFRESH",
        requires = "http_client_cert_path",
        value_parser = wash_runtime::duration::parse_duration
    )]
    pub http_client_identity_refresh: Option<std::time::Duration>,

    /// Host-wide cap on live connections across every workload and surface
    /// combined — pooled HTTP, raw sockets, and inbound published ports.
    ///
    /// Size it for the number of concurrently busy workloads times their burst
    /// concurrency, kept inside the process's file-descriptor limit.
    #[arg(long = "max-connections", env = "MESHX_MAX_CONNECTIONS")]
    pub max_connections: Option<usize>,

    /// Cap on the TCP connections accepted on `--http-addr` at once.
    ///
    /// Connections, not requests: a keep-alive connection counts while it sits
    /// idle, and one HTTP/2 connection counts once however many streams it
    /// carries. Separate from `--max-connections`, which is what workloads may
    /// hold, because which workload an inbound connection belongs to is unknown
    /// until its first request names one; and from
    /// `--max-inbound-socket-connections-per-workload`, which is a workload's
    /// own published ports rather than this listener.
    ///
    /// Connections past this are closed as soon as they are accepted, so the
    /// host keeps answering rather than going silent. Defaults to a quarter of
    /// the process's descriptor limit.
    #[arg(
        long = "max-http-ingress-connections",
        env = "MESHX_MAX_HTTP_INGRESS_CONNECTIONS"
    )]
    pub max_http_ingress_connections: Option<usize>,

    /// Cap on live pooled HTTP and gRPC connections a single workload may
    /// hold, across all authorities it talks to. Idle keep-alive connections
    /// count, so this is really how large a workload's pool may grow.
    #[arg(
        long = "max-outbound-http-connections-per-workload",
        env = "MESHX_MAX_OUTBOUND_HTTP_CONNECTIONS_PER_WORKLOAD",
        default_value_t = 128
    )]
    pub max_outbound_http_connections_per_workload: usize,

    /// Cap on raw `wasi:sockets` connections a single workload may hold.
    ///
    /// Refused immediately when reached rather than queued: a guest holds
    /// sockets across yield points, so making it wait for a slot only its own
    /// progress can free would deadlock it against itself.
    #[arg(
        long = "max-outbound-socket-connections-per-workload",
        env = "MESHX_MAX_OUTBOUND_SOCKET_CONNECTIONS_PER_WORKLOAD",
        default_value_t = 256
    )]
    pub max_outbound_socket_connections_per_workload: usize,

    /// Cap on inbound published-port connections a single workload may serve
    /// at once. A separate surface from the two above, because a workload
    /// whose inbound traffic consumed its outbound allowance would deadlock
    /// serving requests that need to make outbound calls.
    #[arg(
        long = "max-inbound-socket-connections-per-workload",
        env = "MESHX_MAX_INBOUND_SOCKET_CONNECTIONS_PER_WORKLOAD",
        default_value_t = 256
    )]
    pub max_inbound_socket_connections_per_workload: usize,

    /// Total memory on this host that all guests may use (e.g. `8GiB`).
    ///
    /// Unset, it is derived: three quarters of the cgroup limit that would
    /// actually OOM-kill this process, falling back to the machine's total
    /// where there is no cgroup, clamped to 256 MiB..1 TiB. An unset flag means
    /// the derived number, never "unbounded".
    ///
    /// Swap is not part of the derived number. To let guests use swap, set this
    /// (and `--max-process-memory`) explicitly.
    ///
    /// What this bounds is the *total* of every guest's linear memory, which
    /// no other knob does: `--default-heap-memory` bounds one memory and
    /// `--max-memories` bounds a count of slots. Whether it is enforced or
    /// only accounted is `--guest-memory-mode`, which enforces by default.
    //
    // Deliberately no `default_value_t`: a parse-time default is
    // indistinguishable downstream from an operator typing the same number, and
    // the derivation has to tell them apart.
    #[arg(long = "max-guest-memory", env = "MESHX_HOST_MAX_GUEST_MEMORY")]
    pub max_guest_memory: Option<String>,

    /// Most memory this whole process may use, guests and host together
    /// (e.g. `48GiB`).
    ///
    /// Measured as the process's real footprint, which counts swapped and
    /// (on macOS) compressed pages that RSS leaves out. On Linux it also
    /// leaves out shared file and shmem pages, such as wasmtime's memory
    /// images, which RSS counts once per mapping. Past it, guest memory
    /// growth and new instances are refused until the footprint falls back
    /// below 95% of it, or holds under the limit without growing for a
    /// minute (memory the host itself retains does not shrink because guests
    /// are refused).
    ///
    /// This is sampled admission control. In-flight allocations, writes into
    /// committed guest memory, and host/plugin buffers can overshoot it.
    /// Leave headroom and use an OS/container limit for a hard boundary.
    ///
    /// Unset, it is 90% of the cgroup limit, or of physical memory where
    /// there is no cgroup, so the host never sets out to use more memory than
    /// the machine has. That matters most where nothing else stops it: macOS
    /// does not OOM-kill an ordinary process, it swaps until the machine
    /// stalls. Failed capacity detection requires an explicit limit or `off`.
    /// `off` (or `none`) holds the process to no limit at all.
    ///
    /// Swap is not part of the derived limit, though the footprint counts
    /// swapped pages. To let the host use swap before refusing guests, set
    /// this explicitly, e.g. to RAM plus the share of swap it may take.
    #[arg(long = "max-process-memory", env = "MESHX_HOST_MAX_PROCESS_MEMORY")]
    pub max_process_memory: Option<String>,

    /// Require detectable capacity and a process threshold below it.
    /// Rejects `--max-process-memory off`. This is configuration validation;
    /// OS/container limits are still needed for a hard memory boundary.
    #[arg(long, env = "MESHX_HOST_STRICT_PROCESS_MEMORY")]
    pub strict_process_memory: bool,

    /// How `--max-guest-memory` is applied.
    ///
    /// Under `enforce` (the default), a growth past the budget makes the
    /// guest's `memory.grow` return -1 — the same failure it already sees on
    /// hitting `--default-heap-memory` — rather than trapping it.
    ///
    /// `count` charges every guest `memory.grow` to the budget and records
    /// what it would have refused, but allows the growth anyway. Use it to
    /// size a budget: watch the reported high-water mark and `would_refuse`
    /// count, then return to `enforce`. The separate `--max-process-memory`
    /// limit remains enforced in every mode.
    ///
    /// `growth` enforces like `enforce`, but leaves up to 2 MiB of each
    /// memory's first allocation (its initial size) uncharged. Choose it for
    /// hosts packing many small instances.
    ///
    /// Initial memory is mapped lazily and costs only what the guest touches,
    /// which is what `--max-process-memory` measures. Charged at its declared
    /// size, a 1 MiB handler that touches 70 KiB fills the budget fifteen
    /// times faster than it fills the container.
    ///
    /// The trade is overcommit. `--max-process-memory` refuses new instances
    /// and growth once the host is over, but cannot stop admitted instances
    /// writing the initial memory they hold. `--max-initial-guest-memory`
    /// bounds how far that goes.
    ///
    /// `enforce` makes `--max-guest-memory` a real ceiling, so it has to leave
    /// the host room to be a host: wasmtime, compiled module images, the control channel, OCI
    /// pulls and HTTP buffers are not charged to this budget but do come out
    /// of the same container limit. An unset budget already reserves a quarter
    /// of the detected limit for them; a budget set to the whole container
    /// limit can be OOM-killed before it ever refuses a guest.
    //
    // Parsed through `parse_guest_memory_mode` rather than plain `value_enum`
    // so a blank value counts as unset, matching the sibling size knobs: a
    // ConfigMap key or `value: ""` reaches clap as `Some("")`, and failing to
    // parse that would refuse to start the host over a variable nobody set.
    #[arg(
        long = "guest-memory-mode",
        env = "MESHX_GUEST_MEMORY_MODE",
        value_parser = parse_guest_memory_mode,
        default_value = "enforce"
    )]
    pub guest_memory_mode: GuestMemoryMode,

    /// Under `--guest-memory-mode=growth`, the most initial memory the host
    /// leaves uncharged across all its instances (e.g. `4GiB`).
    ///
    /// This is the overcommit bound: instances may come to write all of it,
    /// and nothing else refuses them once admitted. Past it, a new instance
    /// fails to instantiate, and a running guest's first `memory.grow` of an
    /// empty memory returns -1.
    ///
    /// Unset, it is four times `--max-guest-memory`. Ignored in the other
    /// modes, which charge initial memory to `--max-guest-memory`, and the
    /// host warns if it is set there.
    #[arg(
        long = "max-initial-guest-memory",
        env = "MESHX_HOST_MAX_INITIAL_GUEST_MEMORY"
    )]
    pub max_initial_guest_memory: Option<String>,

    /// Ceiling on how large any single guest linear memory may grow
    /// (e.g. `512MiB`).
    ///
    /// This is the pooling allocator's `max_memory_size`. Unset, it stays
    /// wasmtime's own default of 4 GiB — which is what every host has run to
    /// date, and why an instance count has never implied a byte count.
    ///
    /// By default, every slot reserves 4 GiB plus a 32 MiB guard whether or
    /// not anything grows into it. Lowering this below 4 GiB caps guest heaps
    /// but does not shrink the reservation; `--memory-reservation` does. It
    /// cannot go past the reservation: the pooling allocator refuses a ceiling
    /// larger than it, and the host will not start.
    #[arg(long = "default-heap-memory", env = "MESHX_DEFAULT_HEAP_MEMORY")]
    pub default_heap_memory: Option<String>,

    /// Roughly the most bytes a guest may copy to the host in one call
    /// (e.g. `256MiB`).
    ///
    /// Also bounds each read the host makes from a future or stream, but not
    /// byte streams it reads directly, such as HTTP bodies and socket writes.
    /// wasmtime's `Store::set_hostcall_fuel`; unset, its default of 128 MiB.
    /// Past it the call traps. The host allocates these bytes outside the
    /// guest memory budget. Unrelated to `--meters fuel`, which counts
    /// instructions.
    #[arg(long = "hostcall-fuel", env = "MESHX_HOSTCALL_FUEL")]
    pub hostcall_fuel: Option<String>,

    /// Address space reserved for each guest linear memory (e.g. `1GiB`):
    /// the memory itself, plus the room it may grow into.
    /// Defaults to wasmtime's 4 GiB.
    ///
    /// Each memory's pool slot is this reservation,
    /// followed by `--memory-guard-size` of unmapped guard.
    /// With pooling, a memory never grows past its reservation,
    /// so the default pool's `--default-heap-memory` is lowered to it.
    /// Without pooling, wasmtime may relocate a memory to grow beyond it;
    /// the guest and process memory budgets still apply.
    ///
    /// At 4 GiB, the reservation covers a 32-bit dynamic index, and the guard
    /// covers many constant offsets. Larger offsets still need bounds checks.
    /// Smaller fits more memories in the address space
    /// (about 16,000 fit at 4 GiB), and costs:
    ///
    /// SECURITY: it moves an isolation boundary. A smaller reservation puts
    /// sibling memories within a 32-bit dynamic index's reach. Isolation relies
    /// more on software bounds checks, whose bugs could expose another guest's
    /// memory. This reduces defense in depth.
    ///
    /// Speed: more explicit bounds checks can slow guest memory access.
    /// The host warns at startup when the layout is below the defaults.
    #[arg(long = "memory-reservation", env = "MESHX_HOST_MEMORY_RESERVATION")]
    pub memory_reservation: Option<String>,

    /// Unmapped guard after each guest memory's reservation (e.g. `64KiB`),
    /// never accessible to a guest. Defaults to wasmtime's 32 MiB.
    ///
    /// It separates one memory's reservation from the next, and is not part of
    /// either: a slot is `--memory-reservation` plus this. It catches an access
    /// whose constant offset carries it past the reservation, so wasmtime can
    /// skip checking those offsets.
    ///
    /// Smaller shrinks each slot and protects fewer constant offsets, requiring
    /// more explicit bounds checks, including at `0`.
    #[arg(long = "memory-guard-size", env = "MESHX_HOST_MEMORY_GUARD_SIZE")]
    pub memory_guard_size: Option<String>,

    /// Linear memories the pooling allocator keeps room for, whatever
    /// triggers them, and with them the fiber stacks, component instances and
    /// GC heaps it admits, one count for all: a component instance of the
    /// usual shape takes one of each.
    ///
    /// Unset, this uses the `--core-instances` count when that is given.
    /// Otherwise it is derived from the machine: half the usable address
    /// space and at most 90% of `vm.max_map_count`, allowing six mappings per
    /// warm component (two for its stack, four for its memory; two with
    /// copy-on-write images off, `WASMTIME_MEMORY_INIT_COW=false`). The floor is
    /// 1000, which Windows, 32-bit targets, and Linux with strict overcommit
    /// accounting or a finite data-size limit keep: there the stack and
    /// table pools are committed at startup rather than reserved, 2.6 GiB at
    /// the floor (on Windows only the tables are, about 625 MiB), and
    /// `--set-max-memories-from-memory-precommit-limit` is how such a host
    /// asks to be sized past it. With a 65,530 mapping limit and 47-bit
    /// address space, Linux derives 9,829 memories.
    ///
    /// Multiplied by one memory's reservation (4 GiB plus a 32 MiB guard,
    /// whatever `--default-heap-memory` is) it is the pool's address-space
    /// reservation, so it is the knob that sizes the pool. The core-instance
    /// and table totals are multiples of it, since a component spends several
    /// of each and neither reserves anything; `WASMTIME_POOLING_TOTAL_*` set
    /// any total on its own.
    #[arg(long = "max-memories", env = "MESHX_MAX_MEMORIES")]
    pub max_memories: Option<u32>,

    /// Core instances (WebAssembly core modules) the pooling allocator admits
    /// at once. A component is several: a Rust HTTP handler is four, a
    /// Componentize-Go one five, and a composition adds every member's.
    ///
    /// Unset, this is sixteen per memory of `--max-memories`, which a
    /// component of the usual shape never fills, so that the linear memories
    /// are what a full pool runs out of first. Set alone, it sizes
    /// `--max-memories` to the same count, the pool it sized before that flag
    /// existed, with a warning at startup to move to `--max-memories`. Set
    /// beside `--max-memories`, both are installed as given, with a warning
    /// at startup when they do not match. A core instance reserves nothing,
    /// so this is a counter, not a memory budget.
    /// `WASMTIME_POOLING_TOTAL_CORE_INSTANCES` overrides it, as it does every
    /// total.
    #[arg(long = "core-instances", env = "MESHX_CORE_INSTANCES")]
    pub core_instances: Option<u32>,

    /// Set `--max-memories` from the memory precommit limit on a platform
    /// that precommits the stack and table pools, instead of keeping 1000.
    ///
    /// wasmtime's pooling allocator is three pools, all sized by
    /// `--max-memories`: the linear memories, whose 4 GiB reservations are
    /// address space and never committed, and the fiber stacks (2 MiB each)
    /// and tables (four of 160 KiB per memory), which are mapped read-write
    /// when the engine is built (on Windows, only the tables; stacks are
    /// mapped as they are used). Most kernels charge nothing for those
    /// mappings until a page is touched. Windows, Linux with
    /// `vm.overcommit_memory=2` and a process under a finite `RLIMIT_DATA`
    /// precommit them: the whole mapping is charged against the limit on
    /// such memory (`CommitLimit` in `/proc/meminfo`, `RLIMIT_DATA`, or RAM
    /// plus page file on Windows) the moment it is made, about 2.6 MiB per
    /// memory on Linux and 640 KiB on Windows, touched or not. So on those
    /// platforms an unset `--max-memories` stays at 1000 (2.6 GiB on Linux)
    /// rather than the machine's derived count (25 GiB at a default Linux's
    /// 9,829).
    ///
    /// With this on, the host instead works out how many memories' stacks
    /// and tables fit in a quarter of that precommit limit (capped by the
    /// container's limit, or by physical memory where there is none, so swap
    /// and the page file never raise it), at the sizes the pool will install:
    /// `WASMTIME_POOLING_TABLE_ELEMENTS` sizes each table, and a
    /// `WASMTIME_POOLING_TOTAL_STACKS` or `WASMTIME_POOLING_TOTAL_TABLES`
    /// total comes off the top rather than growing with the count. It takes
    /// the smallest of that, the address-space bound and the mapping bound,
    /// never below 1000: the same rule every other platform follows. The
    /// quarter is fixed, like the other derivation shares, because the
    /// commit limit is shared with every other process and with this host's
    /// own heap; a host that wants another count sets `--max-memories`.
    /// Elsewhere, and whenever `--max-memories` or `--core-instances` is set
    /// (either one turns the derivation off), this changes nothing.
    #[arg(
        long = "set-max-memories-from-memory-precommit-limit",
        env = "MESHX_SET_MAX_MEMORIES_FROM_MEMORY_PRECOMMIT_LIMIT",
        default_value_t = false
    )]
    pub max_memories_from_memory_precommit_limit: bool,

    /// How long a pooled HTTP connect waits for a slot before failing with a
    /// connect timeout (e.g. `5s`, `500ms`).
    ///
    /// Only the HTTP surface waits — see
    /// `--max-outbound-socket-connections-per-workload`. A component's own
    /// `connect-timeout` bounds its request independently, so this only
    /// decides how long an attempt nothing is waiting on may camp on a slot.
    #[arg(
        long = "http-connection-wait",
        env = "MESHX_HTTP_CONNECTION_WAIT",
        value_parser = wash_runtime::duration::parse_duration
    )]
    pub http_connection_wait: Option<Duration>,

    /// Enable same-host local routing: an outgoing HTTP request matching a
    /// co-located workload's `localRoute` interface config (`host`, or
    /// `host/path` for a prefix) is served in-memory by that workload instead
    /// of egressing to the network.
    ///
    /// One of two keys: this flag alone makes nothing locally reachable — each
    /// workload must also declare its own `localRoute` entries. Hostnames
    /// published only via `host`/`host-aliases` are never short-circuited, and
    /// `localRoute` names are never reachable from the network.
    ///
    /// SECURITY: a `localRoute` is a claim, not a proof of ownership. Any
    /// workload on this host may claim any hostname — including a public one it
    /// has nothing to do with — and will then receive its neighbours' requests
    /// to that name. Because dispatch is in-memory there is no TLS: an
    /// `https://` request to a claimed name is handed over in plaintext,
    /// certificate never checked. The caller's allowed_hosts does not help,
    /// since the caller legitimately lists the name it means to reach. Enable
    /// only where every workload on the host is equally trusted.
    ///
    /// Locally routed calls also bypass ingress middleware (auth, rate limits,
    /// mesh mTLS, network policy). allowed_hosts is still enforced first.
    #[arg(
        long = "http-local-routing",
        env = "MESHX_HTTP_LOCAL_ROUTING",
        default_value_t = false
    )]
    pub http_local_routing: bool,

    /// Host paths no workload's `hostPath` volume may lie inside or contain,
    /// on top of the ones this host reserves itself: every credential and CA
    /// file its flags name, its OCI cache, the `configs:`/`secrets:` catalog
    /// sources, and the configuration files it read. Name anything else that holds a
    /// credential, such as a file a plugin's config points at.
    ///
    /// Accepts a comma-separated list and/or repeated flags. Paths must not
    /// contain commas.
    #[arg(
        long = "reserved-host-path",
        env = "MESHX_RESERVED_HOST_PATHS",
        value_delimiter = ','
    )]
    pub reserved_host_paths: Vec<PathBuf>,

    /// Directories a workload's `hostPath` volume may lie within. A volume is
    /// judged by its canonical path, so `..` and symlinks cannot step outside
    /// one. With none, no `hostPath` volume is permitted.
    ///
    /// Even inside one, a volume is refused if it exposes a reserved host
    /// path, a directory a host plugin mounts as a volume, a kernel filesystem
    /// such as `/proc`, `/sys` or `/dev`, or the `emptyDir` scratch root.
    ///
    /// This is a host-wide guardrail, not a multi-tenant storage policy: every
    /// workload on the host may mount any directory listed here. Accepts a
    /// comma-separated list and/or repeated flags. Paths must not contain
    /// commas.
    #[arg(
        long = "allowed-host-path",
        env = "MESHX_ALLOWED_HOST_PATHS",
        value_delimiter = ','
    )]
    pub allowed_host_paths: Vec<PathBuf>,

    /// Where `emptyDir` volumes live. Defaults to `wasmcloud/scratch` under
    /// the user's cache directory. On Unix, the root must be owned by the host
    /// user with private permissions (0700). Choose a trusted parent directory
    /// that other users cannot modify. Symlinks at the root are refused.
    ///
    /// The host claims a directory of its own here, removes each workload's
    /// scratch when the workload stops, and at startup removes what hosts that
    /// are no longer running left behind. No `hostPath` volume may lie inside
    /// it or contain it.
    #[arg(long = "scratch-root", env = "MESHX_SCRATCH_ROOT")]
    pub scratch_root: Option<PathBuf>,

    /// How many workloads this host pulls and compiles at once.
    ///
    /// Each start it admits ends in a compile that spreads over every core the
    /// host can see, so this is a floor on what a burst of starts takes from
    /// the cores serving HTTP and the control channel, not a ceiling. Cap the compiles
    /// themselves with `RAYON_NUM_THREADS` or `WASMTIME_PARALLEL_COMPILATION=false`.
    /// Defaults to one fewer than the host can see, at most 4; lower it on a
    /// host that must stay responsive while it starts things.
    #[arg(long = "max-concurrent-starts", env = "MESHX_MAX_CONCURRENT_STARTS")]
    pub max_concurrent_starts: Option<usize>,

    /// How the egress policy is applied, to raw sockets and to the addresses
    /// a guest's `wasi:http` requests resolve to.
    ///
    /// `enforce` (the default) refuses a connection the policy does not permit:
    /// a workload reaches only what its `allowedHosts` declares. An entry
    /// permits an address by naming it (a literal IP, or `*`) or by naming a
    /// host the workload itself resolved into it — see
    /// `--ip-name-lookup-grant-lifetime`.
    ///
    /// `count` evaluates the policy, records what it would refuse in the
    /// `would_deny` counters, and allows the connection anyway — range
    /// refusals included, not only a missing `allowedHosts` entry.
    #[arg(long = "socket-egress", value_enum, default_value = "enforce")]
    pub socket_egress: SocketEgressMode,

    /// How long an address a workload resolved stays connectable under an
    /// `allowedHosts` entry naming the host it resolved. Unset (the default),
    /// it stays connectable for as long as the workload's store remembers the
    /// lookup, even after the name has moved off that address. Set one where
    /// addresses are reused, such as pod IPs.
    ///
    /// A raw socket carries no name, so `allowedHosts: [db.internal:5432]`
    /// permits a socket only to an address a `wasi:sockets` lookup of
    /// `db.internal` handed that workload, on that port. With a lifetime set,
    /// only for this long after the lookup: not a DNS TTL, since the resolver
    /// returns none. A workload that caches an address longer must then
    /// resolve again before a new connect or datagram; open connections are
    /// unaffected. `0s` turns name entries off for sockets.
    ///
    /// The grant is the address, not the server: two names behind one address
    /// are indistinguishable, and a name that resolves to another private
    /// service grants that service unless `--deny-private-ranges` is set.
    //
    // A blank value counts as unset, as for `--guest-memory-mode`. The full
    // path keeps clap from reading `Option` as "may be omitted": the parser
    // itself turns a blank value into `None`.
    #[arg(
        long = "ip-name-lookup-grant-lifetime",
        env = "MESHX_IP_NAME_LOOKUP_GRANT_LIFETIME",
        value_parser = parse_ip_name_lookup_grant_lifetime,
        default_value = "",
        hide_default_value = true
    )]
    pub ip_name_lookup_grant_lifetime: std::option::Option<Duration>,

    /// Deny outbound connections to loopback, link-local (including the cloud
    /// metadata address), multicast, and documentation ranges — including
    /// whatever DNS returned for a permitted name.
    //
    // Takes an optional value, unlike the default-off toggles above: presence
    // alone cannot express "off" for something whose default is on. The bare
    // flag still means `true`.
    #[arg(
        long = "deny-special-ranges",
        num_args = 0..=1,
        default_missing_value = "true",
        default_value_t = true,
        action = clap::ArgAction::Set
    )]
    pub deny_special_ranges: bool,

    /// Deny outbound connections to private ranges (RFC1918, ULA, CGNAT).
    /// Off by default: reaching a sibling service on a private address is the
    /// ordinary in-cluster case.
    #[arg(long = "deny-private-ranges", default_value_t = false)]
    pub deny_private_ranges: bool,

    /// Enable additional wasm proposals on the engine. Accepts a comma-separated
    /// list and/or repeated flags, e.g. `--wasm-proposal gc,threads`. Accepted
    /// names: component-model-async, component-model-map, gc,
    /// exception-handling, wide-arithmetic, threads, tail-call.
    #[arg(
        long = "wasm-proposal",
        env = "MESHX_WASM_PROPOSALS",
        value_delimiter = ','
    )]
    pub wasm_proposals: Vec<WasmProposal>,

    /// Run workloads under the identity their controller grants them, as
    /// SPIFFE IDs in this trust domain. The host holds each workload's keys
    /// and asks the controller, over the control channel, to issue its
    /// X.509- and JWT-SVIDs. Without it, a start that names an identity is
    /// refused.
    #[arg(
        long = "identity-trust-domain",
        env = "MESHX_IDENTITY_TRUST_DOMAIN",
        requires = "identity_trust_bundle"
    )]
    pub identity_trust_domain: Option<String>,

    /// PEM CA bundle that issued X.509-SVIDs must chain to. Fixed for the
    /// host's lifetime: preload the next CA alongside the current one before
    /// rotating.
    #[arg(
        long = "identity-trust-bundle",
        env = "MESHX_IDENTITY_TRUST_BUNDLE",
        requires = "identity_trust_domain"
    )]
    pub identity_trust_bundle: Option<PathBuf>,

    /// Ed25519 public key that signs scheduling leases, as `KEY_ID=PATH` to a
    /// PEM `PUBLIC KEY` file (`openssl pkey -pubout`). Repeat, or separate with
    /// commas, to accept several during a rotation. With any configured, every
    /// identity start and renewal needs a lease signed by one of them, for this
    /// host's ID; without one, the host trusts its controller's grants as
    /// given.
    #[arg(
        long = "identity-lease-key",
        env = "MESHX_IDENTITY_LEASE_KEYS",
        value_delimiter = ',',
        value_name = "KEY_ID=PATH",
        requires = "identity_trust_domain"
    )]
    pub identity_lease_keys: Vec<String>,

    /// Also accept unsigned leases while lease keys are configured, for
    /// migrating a controller to signed leases. A workload started with a
    /// signed lease can never renew with an unsigned one.
    #[arg(
        long = "identity-legacy-leases",
        env = "MESHX_IDENTITY_LEGACY_LEASES",
        default_value_t = false,
        requires = "identity_lease_keys"
    )]
    pub identity_legacy_leases: bool,
}

/// DER prefix of an Ed25519 `SubjectPublicKeyInfo` (RFC 8410): the key's 32
/// bytes follow it.
const ED25519_SPKI_PREFIX: [u8; 12] = [
    0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
];

/// A `KEY_ID=PATH` lease key: its ID and raw Ed25519 public key.
fn read_lease_key(spec: &str) -> anyhow::Result<(String, [u8; 32])> {
    use rustls_pki_types::SubjectPublicKeyInfoDer;
    use rustls_pki_types::pem::PemObject as _;

    let (id, path) = spec
        .split_once('=')
        .filter(|(id, path)| !id.is_empty() && !path.is_empty())
        .with_context(|| format!("--identity-lease-key {spec:?} is not KEY_ID=PATH"))?;
    let spki = SubjectPublicKeyInfoDer::from_pem_file(path)
        .with_context(|| format!("reading lease key {id:?} from {path}"))?;
    let key = spki
        .as_ref()
        .strip_prefix(&ED25519_SPKI_PREFIX)
        .and_then(|key| <[u8; 32]>::try_from(key).ok())
        .with_context(|| format!("lease key {id:?} in {path} is not an Ed25519 public key"))?;
    Ok((id.to_string(), key))
}

impl HostCommand {
    /// Paths no workload may mount: this host's own credentials, trust
    /// bundles, config, and the image cache whose contents it runs as code.
    fn reserved_paths(&self, ctx: &CliContext, oci_cache_dir: &std::path::Path) -> Vec<PathBuf> {
        let mut paths: Vec<PathBuf> = [
            &self.tls_cert_path,
            &self.tls_key_path,
            &self.tls_ca_path,
            &self.http_client_cert_path,
            &self.http_client_key_path,
        ]
        .into_iter()
        .flatten()
        .cloned()
        .chain(self.http_client_ca_paths.iter().cloned())
        .chain(self.oci_ca_paths.iter().cloned())
        .chain(self.identity_trust_bundle.iter().cloned())
        .chain(
            self.identity_lease_keys
                .iter()
                .filter_map(|spec| spec.split_once('=').map(|(_, path)| PathBuf::from(path))),
        )
        .chain(self.reserved_host_paths.iter().cloned())
        .collect();
        paths.push(oci_cache_dir.to_path_buf());
        paths.push(ctx.user_config_path());
        paths
    }

    /// Outbound TLS for components, refreshing the client identity when
    /// asked to.
    fn egress_handler(&self) -> anyhow::Result<wash_runtime::host::http::DefaultOutgoingHandler> {
        use wash_runtime::host::client_identity::{RotatingClientIdentity, spawn_refresh};
        use wash_runtime::host::http::DefaultOutgoingHandler;

        let options = self.client_tls_options()?;
        if self.http_client_identity_refresh.is_some() && options.client_identity.is_none() {
            anyhow::bail!("--http-client-identity-refresh needs --http-client-cert-path");
        }
        let (Some(interval), Some(identity)) = (
            self.http_client_identity_refresh,
            options.client_identity.clone(),
        ) else {
            return DefaultOutgoingHandler::from_tls_options(options)
                .context("failed to load --http-client-ca-path CA certificates");
        };
        let rotating = RotatingClientIdentity::load(&identity)
            .context("failed to load the outbound client identity")?;
        let config = options
            .build_with_resolver(Arc::clone(&rotating) as _)
            .context("failed to load --http-client-ca-path CA certificates")?;
        spawn_refresh(rotating, identity, interval)
            .context("invalid --http-client-identity-refresh")?;
        Ok(DefaultOutgoingHandler::with_tls_config(config))
    }

    /// Which servers components may trust, and which identity to present
    /// when one asks for a client certificate.
    /// The store for workload identity, issuing through `link`, when the
    /// host was given a trust domain.
    fn workload_credentials(
        &self,
        link: &ControllerLink,
    ) -> anyhow::Result<Option<WorkloadCredentials>> {
        use rustls_pki_types::CertificateDer;
        use rustls_pki_types::pem::PemObject as _;

        let (Some(domain), Some(bundle)) =
            (&self.identity_trust_domain, &self.identity_trust_bundle)
        else {
            return Ok(None);
        };
        let roots = CertificateDer::pem_file_iter(bundle)
            .and_then(|certs| certs.collect::<Result<Vec<_>, _>>())
            .with_context(|| format!("reading the identity trust bundle {}", bundle.display()))?;
        anyhow::ensure!(
            !roots.is_empty(),
            "the identity trust bundle {} has no certificates",
            bundle.display()
        );
        // mTLS destinations are verified with the same roots as any outbound
        // HTTPS, never presenting the host's own client certificate.
        let destinations = self.client_tls_options()?.build()?;
        let mut credentials =
            WorkloadCredentials::new(Arc::new(ControllerIssuer::new(link.clone())), destinations)
                .with_x509_trust(domain, roots)
                .context("invalid identity trust")?;
        if self.identity_lease_keys.is_empty() {
            warn!(
                "no --identity-lease-key: any controller that can reach the control channel \
                 can grant workload identities"
            );
        } else {
            let keys = self
                .identity_lease_keys
                .iter()
                .map(|spec| read_lease_key(spec))
                .collect::<anyhow::Result<Vec<_>>>()?;
            credentials = credentials
                .with_lease_verifier(Arc::new(Ed25519LeaseVerifier::new(keys)?))?
                .with_legacy_leases(self.identity_legacy_leases)?;
        }
        info!(trust_domain = domain, "workload identity enabled");
        Ok(Some(credentials))
    }

    fn client_tls_options(
        &self,
    ) -> anyhow::Result<wash_runtime::host::http_client::ClientTlsOptions> {
        let mut options = wash_runtime::host::http_client::ClientTlsOptions::default();
        options.roots = self.http_client_trust_roots.into();
        options.extra_ca_paths = self.http_client_ca_paths.clone();
        match (
            self.http_client_cert_path.clone(),
            self.http_client_key_path.clone(),
        ) {
            (Some(cert_path), Some(key_path)) => {
                options.client_identity = Some(
                    wash_runtime::host::http_client::ClientIdentity::CertificatePem {
                        cert_path,
                        key_path,
                    },
                );
            }
            (None, None) => {}
            (Some(_), None) => {
                anyhow::bail!("--http-client-cert-path needs --http-client-key-path")
            }
            (None, Some(_)) => {
                anyhow::bail!("--http-client-key-path needs --http-client-cert-path")
            }
        }
        Ok(options)
    }
}

impl CliCommand for HostCommand {
    async fn handle(&self, ctx: &CliContext) -> anyhow::Result<CommandOutput> {
        // Armed before startup, so a signal while the host starts still ends
        // the process rather than being ignored.
        let shutdown = crate::cli::signal::arm()?;

        // Validated before anything is built: a bad size is a typo in a
        // flag, and should be reported as one.
        use wash_runtime::engine::host_memory as hm;
        let host_memory = hm::HostMemoryBudgets::resolve_strs(
            self.max_guest_memory.as_deref(),
            self.default_heap_memory.as_deref(),
            self.max_memories,
            self.core_instances,
        )
        .map_err(|e| anyhow::anyhow!(e))?;
        let process_memory_policy = ProcessMemoryPolicy::parse(self.max_process_memory.as_deref())?;
        let max_initial_guest_memory =
            parse_max_initial_guest_memory(self.max_initial_guest_memory.as_deref())?;
        let max_oci_component_size =
            parse_max_oci_component_size(self.max_oci_component_size.as_deref())?;
        let hostcall_fuel = hm::parse_hostcall_fuel(self.hostcall_fuel.as_deref())
            .map_err(|e| anyhow::anyhow!("invalid hostcall-fuel: {e}"))?;
        let memory_layout = parse_memory_layout(
            self.memory_reservation.as_deref(),
            self.memory_guard_size.as_deref(),
        )?;
        anyhow::ensure!(
            self.max_http_ingress_connections != Some(0),
            "max_http_ingress_connections must be at least 1"
        );
        within_max_permits(
            self.max_http_ingress_connections,
            "max_http_ingress_connections",
        )?;
        within_max_permits(self.max_concurrent_starts, "max_concurrent_starts")?;

        let oci_cache_dir = self
            .oci_cache_dir
            .clone()
            .unwrap_or_else(|| ctx.cache_dir().join(OCI_CACHE_DIR));
        let host_config = HostConfig::default()
            .with_allow_oci_insecure(self.allow_insecure_registries)
            .with_oci_pull_timeout(Some(self.registry_pull_timeout))
            .with_oci_max_component_size_bytes(max_oci_component_size)
            .with_oci_cache_dir(Some(oci_cache_dir.clone()))
            .with_oci_ca_paths(self.oci_ca_paths.clone());
        wash_runtime::oci::set_extra_ca_certificates(&host_config.oci_ca_paths)
            .context("failed to load --oci-ca-path CA certificates")?;
        wash_runtime::init_crypto();
        // Before any ceiling below is derived: each is a share of the soft
        // descriptor limit, and this is what that limit ends up being.
        match wash_runtime::host::quota::raise_descriptor_limit() {
            Some(limit) => tracing::debug!(descriptors = limit, "descriptor limit"),
            None => tracing::debug!("descriptor limit is not known on this platform"),
        }

        let mut engine_builder = Engine::builder()
            .with_pooling_allocator(true)
            .with_fuel_consumption(ctx.meters().consumes_fuel())
            .with_reserved_host_paths(self.reserved_paths(ctx, &oci_cache_dir))
            .with_allowed_host_paths(self.allowed_host_paths.iter().cloned());
        if let Some(root) = &self.scratch_root {
            engine_builder = engine_builder.with_scratch_root(root);
        }
        for proposal in &self.wasm_proposals {
            engine_builder = engine_builder.with_wasm_proposal(*proposal);
        }
        // One registry for the whole host: a workload's HTTP pool, its raw
        // sockets, and its inbound published ports all draw on the allowance
        // it mints, so a per-workload ceiling really is per workload.
        let quotas = connection_quotas(
            self.max_connections,
            Some(self.max_outbound_http_connections_per_workload),
            Some(self.max_outbound_socket_connections_per_workload),
            Some(self.max_inbound_socket_connections_per_workload),
            self.http_connection_wait,
        )?;
        let socket_policy = Arc::new(wash_runtime::sockets::policy::SocketPolicy {
            host_loopback_enabled: self.allow_host_loopback,
            egress_mode: self.socket_egress.into(),
            egress_addrs: wash_runtime::host::egress_policy::EgressAddressPolicy {
                deny_special: self.deny_special_ranges,
                allow_private: !self.deny_private_ranges,
            },
            quotas: Some(Arc::clone(&quotas)),
            // Published as metrics, so the policy's would-deny counters can be
            // watched before switching to enforce, and refusals seen.
            meters: Some(wash_runtime::host::quota::PolicyMeters::default().into_metered()),
            host_owned_ports: Some(wash_runtime::host::ports::PortTable::new()),
            resolved_names: wash_runtime::sockets::resolved_names::ResolvedNameLimits {
                lifetime: self.ip_name_lookup_grant_lifetime,
                ..Default::default()
            },
            ..Default::default()
        });
        engine_builder = engine_builder
            .with_socket_policy(Arc::clone(&socket_policy))
            .with_host_memory(host_memory);
        if let Some(layout) = memory_layout {
            engine_builder = engine_builder.with_memory_layout(layout);
        }
        // A host runs one engine, so a pool count nobody named is sized to the
        // machine rather than left at the engine's library default.
        if self.max_memories.is_none() && self.core_instances.is_none() {
            engine_builder = engine_builder.with_derived_max_memories(
                hm::MaxMemoriesDerivation::default()
                    .with_memory_precommit_limit(self.max_memories_from_memory_precommit_limit),
            );
        }
        engine_builder = engine_builder.with_guest_memory_mode(self.guest_memory_mode);
        if let Some(fuel) = hostcall_fuel {
            engine_builder = engine_builder.with_hostcall_fuel(fuel);
        }
        engine_builder = engine_builder.with_strict_process_memory(self.strict_process_memory);
        match process_memory_policy {
            ProcessMemoryPolicy::Limit(bytes) => {
                engine_builder = engine_builder.with_max_process_memory_bytes(bytes);
            }
            ProcessMemoryPolicy::Disabled => {
                engine_builder = engine_builder.without_max_process_memory();
            }
            ProcessMemoryPolicy::Automatic => {}
        }
        if let Some(bytes) = max_initial_guest_memory {
            engine_builder = engine_builder.with_max_initial_guest_memory_bytes(bytes);
        }
        let engine = engine_builder.build()?;

        let mut builder = Host::builder();
        if let Some(id) = &self.host_id {
            builder = builder.with_id(id).context("invalid host ID")?;
        }
        if let Some(name) = &self.host_name {
            builder = builder.with_hostname(name);
        }
        if let Some(environment) = &self.environment {
            builder = builder.with_environment(environment);
        }
        let mut builder = builder
            .with_engine(engine)
            .with_config(host_config.clone())
            .with_meters(Meters::new(ctx.meters()))
            .with_plugin(Arc::new(
                plugin::wasi_config::DynamicConfig::builder()
                    .copy_environment(true)
                    .build(),
            ))?
            .with_plugin(Arc::new(plugin::wasi_logging::TracingLogger::default()))?;

        let mut ingress_connections = None;
        if let Some(addr) = self.http_addr {
            // Outbound trust for components calling HTTPS hosts, drawing on
            // the same connection registry as the socket policy.
            let outgoing_handler = self.egress_handler()?.with_quotas(Arc::clone(&quotas));
            let mut ingress = Ingress::builder(DynamicRouter::default(), addr)
                .outgoing_handler(outgoing_handler)
                .local_routing(self.http_local_routing)
                .quotas(Arc::clone(&quotas));
            if let Some(max) = self.max_http_ingress_connections {
                ingress = ingress.max_connections(max);
            }
            if let (Some(cert), Some(key)) = (&self.tls_cert_path, &self.tls_key_path) {
                let mut tls = TlsConfig::new(cert, key);
                if let Some(ca) = &self.tls_ca_path {
                    tls = tls.with_ca(ca);
                }
                if let Some(interval) = self.tls_reload_interval {
                    tls = tls.with_reload_interval(interval)?;
                }
                ingress = ingress.tls(tls);
            }
            let ingress = ingress.build().await?;
            ingress_connections = Some(ingress.connection_limit());
            builder = builder.with_http_handler(Arc::new(ingress));
            info!(%addr, "serving workload HTTP");
        }
        if self.wasi_otel {
            builder = builder.with_plugin(Arc::new(plugin::wasi_otel::WasiOtel::default()))?;
        }
        #[cfg(not(target_os = "windows"))]
        if self.wasi_webgpu {
            builder = builder.with_plugin(Arc::new(plugin::wasi_webgpu::WebGpu::new(
                plugin::wasi_webgpu::WebGpuBackend::All,
            )?))?;
        }
        #[cfg(target_os = "windows")]
        if self.wasi_webgpu {
            tracing::warn!("--wasi-webgpu is not supported on Windows and is ignored");
        }

        let link = ControllerLink::new();
        if let Some(credentials) = self.workload_credentials(&link)? {
            builder = builder.with_workload_credentials(credentials);
        }

        let host = builder.build()?.start().await?;

        // Every pull shares the host's own cache, as wash's washlet does.
        let oci = OciConfig {
            insecure: host_config.allow_oci_insecure,
            cache: Some(host.oci_cache()),
            timeout: host_config.oci_pull_timeout,
            max_component_size_bytes: host_config.oci_max_component_size_bytes,
            ..Default::default()
        };
        let mut core = ControlCore::new(&host, oci);
        if let Some(starts) = self.max_concurrent_starts {
            core = core.with_max_concurrent_starts(starts);
        }
        let (bus, commands) = bus::channel(BUS_CAPACITY);

        // From here a signal stops the host cleanly; a second exits at once.
        let signalled = shutdown.ready();
        let stop = async {
            let ingress_stopped = async {
                match &ingress_connections {
                    Some(connections) => connections.stopped().await,
                    None => std::future::pending().await,
                }
            };
            let stopped_itself = tokio::select! {
                () = signalled => false,
                () = ingress_stopped => {
                    error!("HTTP ingress stopped accepting connections; stopping the host");
                    true
                }
            };
            // Nothing to keep serving when the ingress that would serve it is
            // the thing that stopped.
            if !stopped_itself && !self.drain_delay.is_zero() {
                info!(delay = ?self.drain_delay, "Draining...");
                tokio::time::sleep(self.drain_delay).await;
            }
        };

        info!(control = %self.control, "host started (Ctrl+C or SIGTERM to stop)");
        // The core runs until the transport is gone and with it every handle
        // on the bus, so stopping the transport is what stops the core.
        let (served, ()) = tokio::join!(
            transport::serve(&self.control, bus, link, stop),
            core.run(commands)
        );

        info!("Stopping host...");
        let stopped = host.stop().await;
        served?;
        stopped?;

        Ok(CommandOutput::ok("Host exited successfully", None))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Parser)]
    struct Cli {
        #[command(flatten)]
        host: HostCommand,
    }

    fn parse(args: &[&str]) -> Result<HostCommand, clap::Error> {
        Cli::try_parse_from(std::iter::once("host").chain(args.iter().copied())).map(|c| c.host)
    }

    #[test]
    fn flags_parse_like_wash_host() {
        let host = parse(&[
            "--control=vsock:5000",
            "--http-addr=0.0.0.0:80",
            "--registry-pull-timeout=2m",
            "--oci-ca-path=a.pem",
            "--oci-ca-path=b.pem",
        ])
        .unwrap();
        assert_eq!(host.control, ControlEndpoint::Vsock { port: 5000 });
        assert_eq!(host.http_addr, Some("0.0.0.0:80".parse().unwrap()));
        assert_eq!(host.registry_pull_timeout, Duration::from_secs(120));
        assert_eq!(host.oci_ca_paths.len(), 2);
        assert!(!host.allow_insecure_registries && !host.wasi_otel);
    }

    #[test]
    fn a_control_endpoint_is_required_and_checked() {
        assert!(parse(&[]).is_err());
        assert!(parse(&["--control=tcp:1"]).is_err());
        assert!(parse(&["--control=listen:/tmp/h.sock", "--tls-cert-path=c"]).is_err());
    }

    #[test]
    fn no_one_waits_for_a_drain_by_default() {
        let host = parse(&["--control=listen:/tmp/h.sock"]).unwrap();
        assert!(host.drain_delay.is_zero());
        assert!(host.max_oci_component_size.is_none());
    }

    #[test]
    fn a_drain_delay_parses_like_wash() {
        let host = parse(&["--control=listen:/tmp/h.sock", "--drain-delay=1d 12h"]).unwrap();
        assert_eq!(host.drain_delay, Duration::from_secs(129_600));
        let host = parse(&["--control=listen:/tmp/h.sock", "--drain-delay=15s"]).unwrap();
        assert_eq!(host.drain_delay, Duration::from_secs(15));
    }

    fn host(args: &[&str]) -> HostCommand {
        let mut all = vec!["--control=listen:/tmp/h.sock"];
        all.extend_from_slice(args);
        parse(&all).unwrap()
    }

    #[test]
    fn hostcall_fuel_flag_is_parsed_by_the_host_command() {
        use wash_runtime::engine::host_memory::parse_hostcall_fuel;
        let fuel = |args: &[&str]| parse_hostcall_fuel(host(args).hostcall_fuel.as_deref());
        assert_eq!(
            fuel(&["--hostcall-fuel", "256MiB"]).unwrap(),
            std::num::NonZeroUsize::new(256 << 20)
        );
        assert_eq!(fuel(&[]).unwrap(), None);
        assert_eq!(fuel(&["--hostcall-fuel", " "]).unwrap(), None);
        assert!(fuel(&["--hostcall-fuel", "0"]).is_err());
    }

    #[test]
    fn a_host_given_no_flags_enforces_both_policies() {
        let host = host(&[]);
        assert_eq!(host.guest_memory_mode, GuestMemoryMode::Enforce);
        assert_eq!(host.socket_egress, SocketEgressMode::Enforce);
        assert!(host.deny_special_ranges && !host.deny_private_ranges);
    }

    /// A blank environment value must read as unset, not as a way out of
    /// enforcement.
    #[test]
    fn a_blank_guest_memory_mode_enforces() {
        assert_eq!(
            host(&["--guest-memory-mode="]).guest_memory_mode,
            GuestMemoryMode::Enforce
        );
    }

    #[test]
    fn the_growth_mode_is_spelled_growth() {
        assert_eq!(
            host(&["--guest-memory-mode=growth"]).guest_memory_mode,
            GuestMemoryMode::Growth
        );
    }

    #[test]
    fn an_ip_name_lookup_grant_lapses_only_when_given_a_lifetime() {
        assert_eq!(host(&[]).ip_name_lookup_grant_lifetime, None);
        assert_eq!(
            host(&["--ip-name-lookup-grant-lifetime=5m"]).ip_name_lookup_grant_lifetime,
            Some(Duration::from_secs(300))
        );
        assert_eq!(
            host(&["--ip-name-lookup-grant-lifetime="]).ip_name_lookup_grant_lifetime,
            None
        );
    }

    #[test]
    fn count_is_still_selectable() {
        let host = host(&["--guest-memory-mode=count", "--socket-egress=count"]);
        assert_eq!(host.guest_memory_mode, GuestMemoryMode::Count);
        assert_eq!(host.socket_egress, SocketEgressMode::Count);
    }

    #[test]
    fn special_ranges_can_be_allowed_explicitly() {
        assert!(!host(&["--deny-special-ranges=false"]).deny_special_ranges);
        assert!(host(&["--deny-special-ranges"]).deny_special_ranges);
    }

    #[test]
    fn strict_process_memory_is_exposed_by_the_cli() {
        let host = host(&["--strict-process-memory", "--max-process-memory", "1GiB"]);
        assert!(host.strict_process_memory);
        assert_eq!(host.max_process_memory.as_deref(), Some("1GiB"));
    }

    #[test]
    fn path_lists_take_commas_and_repeats() {
        let host = host(&[
            "--allowed-host-path=/data/a,/data/b",
            "--allowed-host-path=/data/c",
            "--reserved-host-path=/etc/secret",
        ]);
        assert_eq!(host.allowed_host_paths.len(), 3);
        assert_eq!(host.reserved_host_paths, [PathBuf::from("/etc/secret")]);
        assert!(self::host(&[]).allowed_host_paths.is_empty());
    }

    #[test]
    fn client_identity_and_reload_flags_need_their_partners() {
        assert!(parse(&["--control=listen:/x", "--http-client-cert-path=c"]).is_err());
        assert!(parse(&["--control=listen:/x", "--http-client-identity-refresh=5m"]).is_err());
        assert!(parse(&["--control=listen:/x", "--tls-reload-interval=30s"]).is_err());
        assert!(
            parse(&[
                "--control=listen:/x",
                "--tls-cert-path=c",
                "--tls-key-path=k",
                "--tls-reload-interval=500ms",
            ])
            .is_err(),
            "a reload interval under 1s is refused"
        );
        let host = host(&["--http-client-trust-roots=extra-only"]);
        assert_eq!(
            host.http_client_trust_roots,
            HttpClientTrustRoots::ExtraOnly
        );
    }

    #[test]
    fn connection_limits_default_like_wash() {
        let host = host(&[]);
        assert_eq!(host.max_outbound_http_connections_per_workload, 128);
        assert_eq!(host.max_outbound_socket_connections_per_workload, 256);
        assert_eq!(host.max_inbound_socket_connections_per_workload, 256);
        assert!(host.max_connections.is_none() && host.max_concurrent_starts.is_none());
    }

    #[test]
    fn identity_flags_come_together() {
        assert!(parse(&["--control=vsock:1", "--identity-trust-domain=example.org"]).is_err());
        assert!(parse(&["--control=vsock:1", "--identity-trust-bundle=ca.pem"]).is_err());
        assert!(parse(&["--control=vsock:1", "--identity-lease-key=k=a.pem"]).is_err());
        assert!(
            parse(&[
                "--control=vsock:1",
                "--identity-trust-domain=example.org",
                "--identity-trust-bundle=ca.pem",
                "--identity-legacy-leases",
            ])
            .is_err()
        );
        let host = host(&[
            "--identity-trust-domain=example.org",
            "--identity-trust-bundle=ca.pem",
            "--identity-lease-key=current=a.pem,next=b.pem",
        ]);
        assert_eq!(host.identity_lease_keys, ["current=a.pem", "next=b.pem"]);
        // Identity material is never mountable by a workload.
        let root = tempfile::tempdir().unwrap();
        let ctx = crate::cli::test_support::context(root.path());
        let reserved = host.reserved_paths(&ctx, std::path::Path::new("/cache"));
        for path in ["ca.pem", "a.pem", "b.pem"] {
            assert!(
                reserved.contains(&PathBuf::from(path)),
                "{path} is not reserved"
            );
        }
    }

    #[test]
    fn lease_keys_are_ed25519_public_keys_by_id() {
        let dir = tempfile::tempdir().unwrap();
        let ed25519 = rcgen::KeyPair::generate_for(&rcgen::PKCS_ED25519).unwrap();
        let path = dir.path().join("lease.pub");
        std::fs::write(&path, ed25519.public_key_pem()).unwrap();
        let (id, key) = read_lease_key(&format!("current={}", path.display())).unwrap();
        assert_eq!(id, "current");
        assert_eq!(key.as_slice(), ed25519.public_key_raw());

        let p256 = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
        let other = dir.path().join("p256.pub");
        std::fs::write(&other, p256.public_key_pem()).unwrap();
        let err = read_lease_key(&format!("k={}", other.display())).unwrap_err();
        assert!(format!("{err:#}").contains("not an Ed25519"), "{err:#}");
        assert!(read_lease_key("no-separator").is_err());
        assert!(read_lease_key("=path").is_err());
        assert!(read_lease_key(&format!("k={}", dir.path().join("missing").display())).is_err());
    }

    /// The whole path: a host built from the identity flags starts a workload
    /// under a grant, asks its controller to sign the request for the key it
    /// made, checks the certificate against the trust bundle, and presents it.
    #[tokio::test]
    async fn a_granted_workload_gets_an_svid_its_controller_signed() {
        use crate::host_control::envelope::{
            ControlResponse, IssueResponse, X509Chain, control_response, issue_request,
            issue_response,
        };
        use crate::host_control::identity::grant_from_wire;
        use wash_runtime::washlet::types::v2;

        // The controller's CA, and the bundle the host trusts it by.
        let ca_key = rcgen::KeyPair::generate().unwrap();
        let mut ca = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
        ca.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        ca.key_usages = vec![
            rcgen::KeyUsagePurpose::KeyCertSign,
            rcgen::KeyUsagePurpose::DigitalSignature,
        ];
        let ca_cert = ca.self_signed(&ca_key).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let bundle = dir.path().join("ca.pem");
        std::fs::write(&bundle, ca_cert.pem()).unwrap();
        let issuer = rcgen::Issuer::new(ca, ca_key);

        let cmd = host(&[
            "--identity-trust-domain=example.org",
            &format!("--identity-trust-bundle={}", bundle.display()),
        ]);
        let link = ControllerLink::new();
        let credentials = cmd.workload_credentials(&link).unwrap().unwrap();
        let host = Host::builder()
            .with_workload_credentials(credentials.clone())
            .build()
            .unwrap()
            .start()
            .await
            .unwrap();

        // The controller: sign each request as the workload's SPIFFE ID.
        let (outbox, mut asked) = tokio::sync::mpsc::unbounded_channel::<ControlResponse>();
        let _attached = link.attach(outbox);
        let controller = {
            let link = link.clone();
            tokio::spawn(async move {
                let message = asked.recv().await.unwrap();
                let Some(control_response::Body::Issue(request)) = message.body else {
                    panic!("expected an issue request");
                };
                let Some(issue_request::Credential::X509Csr(csr)) = &request.credential else {
                    panic!("expected an X.509 request");
                };
                let mut params = rcgen::CertificateSigningRequestParams::from_der(
                    &rustls_pki_types::CertificateSigningRequestDer::from(csr.as_slice()),
                )
                .unwrap();
                params.params.subject_alt_names = vec![rcgen::SanType::URI(
                    "spiffe://example.org/ns/team-a/id/api".try_into().unwrap(),
                )];
                params.params.is_ca = rcgen::IsCa::ExplicitNoCa;
                params.params.key_usages = vec![rcgen::KeyUsagePurpose::DigitalSignature];
                params.params.extended_key_usages = vec![
                    rcgen::ExtendedKeyUsagePurpose::ClientAuth,
                    rcgen::ExtendedKeyUsagePurpose::ServerAuth,
                ];
                let leaf = params.signed_by(&issuer).unwrap();
                link.answer(
                    &message.id,
                    IssueResponse {
                        result: Some(issue_response::Result::X509(X509Chain {
                            certificates: vec![leaf.der().to_vec()],
                        })),
                    },
                );
                request
            })
        };

        let component = b"\0asm\x0d\0\x01\0".to_vec();
        let digest = wash_runtime::host::workload_identity::sha256_digest(&component);
        let grant = grant_from_wire(
            "team-a",
            v2::WorkloadIdentity {
                identity_ref: "api".into(),
                approved_digests: vec![digest.clone()],
                scheduling_lease: b"lease".to_vec(),
                scheduling_lease_expires_at: (std::time::SystemTime::now()
                    + Duration::from_secs(600))
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs() as i64,
                // A destination is what makes the host want an X.509-SVID.
                mtls_destinations: vec![v2::MtlsDestination {
                    host: "db.example.org".into(),
                    port: 5432,
                    ..Default::default()
                }],
                ..Default::default()
            },
        )
        .unwrap();
        let started = host
            .workload_start_with_identity(
                wash_runtime::types::WorkloadStartRequest {
                    workload_id: "w-1".into(),
                    workload: wash_runtime::types::Workload {
                        namespace: "team-a".into(),
                        name: "api".into(),
                        annotations: Default::default(),
                        service: None,
                        components: vec![wash_runtime::types::Component {
                            name: "api".into(),
                            bytes: component.into(),
                            digest: None,
                            local_resources: Default::default(),
                            pool_size: 0,
                            max_invocations: 0,
                            max_concurrency: 0,
                            reclaim_window_seconds: 0,
                            reclaim_min_instances: 0,
                        }],
                        host_interfaces: vec![],
                        volumes: vec![],
                        owner: None,
                    },
                },
                grant,
            )
            .await
            .unwrap();
        assert_eq!(
            started.workload_status.workload_state,
            wash_runtime::types::WorkloadState::Running,
            "{}",
            started.workload_status.message
        );

        let request = tokio::time::timeout(Duration::from_secs(10), controller)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(request.workload_id, "w-1");
        assert_eq!(request.namespace, "team-a");
        assert_eq!(request.identity_ref, "api");
        assert_eq!(request.loaded_digests, [digest]);
        assert_eq!(request.scheduling_lease, b"lease");

        let presented = async {
            loop {
                if let Some(id) = credentials.spiffe_id("w-1") {
                    return id;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        let id = tokio::time::timeout(Duration::from_secs(10), presented)
            .await
            .expect("the host never installed the SVID");
        assert_eq!(id, "spiffe://example.org/ns/team-a/id/api");
        host.stop().await.unwrap();
    }
}

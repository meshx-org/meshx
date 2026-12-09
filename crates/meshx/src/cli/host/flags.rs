//! Parsers and value types for `meshx host`'s resource and network flags,
//! ported from upstream `wash host` so the same values mean the same thing.

use std::time::Duration;

use wash_runtime::engine::guest_memory::GuestMemoryMode;

pub(super) fn parse_tls_reload_interval(raw: &str) -> Result<Duration, String> {
    match wash_runtime::duration::parse_duration(raw) {
        Ok(interval) if interval < wash_runtime::host::http::TlsConfig::MIN_RELOAD_INTERVAL => {
            Err("must be at least 1s".to_string())
        }
        Ok(interval) => Ok(interval),
        Err(err) => Err(format!("{err:#}")),
    }
}

/// `--ip-name-lookup-grant-lifetime` from a flag or environment value, reading a
/// blank one as unset.
pub(super) fn parse_ip_name_lookup_grant_lifetime(raw: &str) -> Result<Option<Duration>, String> {
    if raw.trim().is_empty() {
        return Ok(None);
    }
    wash_runtime::duration::parse_duration(raw)
        .map(Some)
        .map_err(|e| e.to_string())
}

/// `--memory-reservation` and `--memory-guard-size`, reading a blank value as
/// unset; either one set lays memories out with the other at wasmtime's default.
pub(super) fn parse_memory_layout(
    reservation: Option<&str>,
    guard: Option<&str>,
) -> anyhow::Result<Option<wash_runtime::engine::host_memory::MemoryLayout>> {
    use wash_runtime::engine::host_memory::{MemoryLayout, parse_bytes};
    let parse = |raw: Option<&str>, flag: &str| -> anyhow::Result<Option<u64>> {
        raw.map(str::trim)
            .filter(|raw| !raw.is_empty())
            .map(|raw| parse_bytes(raw).map_err(|e| anyhow::anyhow!("invalid {flag}: {e}")))
            .transpose()
    };
    let reservation = parse(reservation, "memory-reservation")?;
    let guard = parse(guard, "memory-guard-size")?;
    if reservation.is_none() && guard.is_none() {
        return Ok(None);
    }
    let default = MemoryLayout::default();
    let layout = MemoryLayout {
        reservation: reservation.unwrap_or(default.reservation),
        guard: guard.unwrap_or(default.guard),
    };
    anyhow::ensure!(
        layout.reservation > 0,
        "memory-reservation must be greater than zero"
    );
    Ok(Some(layout))
}

/// `--max-initial-guest-memory`, reading a blank value as unset.
pub(super) fn parse_max_initial_guest_memory(raw: Option<&str>) -> anyhow::Result<Option<u64>> {
    let Some(raw) = raw.map(str::trim).filter(|raw| !raw.is_empty()) else {
        return Ok(None);
    };
    let bytes = wash_runtime::engine::host_memory::parse_bytes(raw)
        .map_err(|e| anyhow::anyhow!("invalid max-initial-guest-memory: {e}"))?;
    anyhow::ensure!(
        bytes > 0,
        "max-initial-guest-memory must be greater than zero"
    );
    Ok(Some(bytes))
}

/// `--max-oci-component-size`, reading a blank value as unset.
pub(super) fn parse_max_oci_component_size(raw: Option<&str>) -> anyhow::Result<Option<u64>> {
    let Some(raw) = raw.map(str::trim).filter(|raw| !raw.is_empty()) else {
        return Ok(None);
    };
    let bytes = wash_runtime::engine::host_memory::parse_bytes(raw)
        .map_err(|e| anyhow::anyhow!("invalid max-oci-component-size: {e}"))?;
    anyhow::ensure!(
        bytes > 0,
        "max-oci-component-size must be greater than zero"
    );
    Ok(Some(bytes))
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum ProcessMemoryPolicy {
    Automatic,
    Disabled,
    Limit(u64),
}

impl ProcessMemoryPolicy {
    pub(super) fn parse(raw: Option<&str>) -> anyhow::Result<Self> {
        let Some(raw) = raw.map(str::trim).filter(|raw| !raw.is_empty()) else {
            return Ok(Self::Automatic);
        };
        if raw.eq_ignore_ascii_case("off") || raw.eq_ignore_ascii_case("none") {
            return Ok(Self::Disabled);
        }
        let bytes = wash_runtime::engine::host_memory::parse_bytes(raw)
            .map_err(|e| anyhow::anyhow!("invalid max-process-memory: {e}"))?;
        anyhow::ensure!(
            bytes > 0,
            "max-process-memory must be greater than zero; use `off` for no limit"
        );
        Ok(Self::Limit(bytes))
    }
}

/// Parse the guest mode with the runtime's own parser,
/// treating a blank environment value as unset.
pub(super) fn parse_guest_memory_mode(raw: &str) -> Result<GuestMemoryMode, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(GuestMemoryMode::default());
    }
    raw.parse()
}

/// CLI spelling of [`wash_runtime::sockets::policy::EgressMode`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, clap::ValueEnum)]
pub enum SocketEgressMode {
    /// Record what the policy would refuse; allow it anyway.
    Count,
    /// Refuse what the policy refuses.
    #[default]
    Enforce,
}

impl From<SocketEgressMode> for wash_runtime::sockets::policy::EgressMode {
    fn from(mode: SocketEgressMode) -> Self {
        match mode {
            SocketEgressMode::Count => Self::Count,
            SocketEgressMode::Enforce => Self::Enforce,
        }
    }
}

/// Built-in trust roots for outbound HTTPS from components, before any extra
/// CA bundles are layered on top. CLI/config mirror of
/// [`wash_runtime::host::http_client::TrustRoots`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, clap::ValueEnum)]
pub enum HttpClientTrustRoots {
    /// Compiled-in webpki roots plus the platform's native store.
    /// The native store honours `SSL_CERT_FILE`/`SSL_CERT_DIR`.
    WebpkiAndNative,
    /// Compiled-in webpki roots only — reproducible, ignores the host
    /// environment. The default, matching the behavior before this option
    /// existed.
    #[default]
    Webpki,
    /// Platform native store only.
    Native,
    /// No built-in roots: trust exactly the configured extra CA bundles.
    ExtraOnly,
}

impl From<HttpClientTrustRoots> for wash_runtime::host::http_client::TrustRoots {
    fn from(roots: HttpClientTrustRoots) -> Self {
        match roots {
            HttpClientTrustRoots::WebpkiAndNative => Self::WebpkiAndNative,
            HttpClientTrustRoots::Webpki => Self::Webpki,
            HttpClientTrustRoots::Native => Self::Native,
            HttpClientTrustRoots::ExtraOnly => Self::ExtraOnly,
        }
    }
}

/// Build the host's [`QuotaRegistry`] from optional config/CLI overrides.
///
/// One registry governs every surface a guest can hold a connection on, so
/// these are the numbers an operator tunes. `None` keeps the built-in default
/// for that setting.
///
/// # Errors
///
/// Rejects a zero for any ceiling or for the wait, which would silently mean
/// "no connections" or "never wait" rather than what the operator meant, and
/// any ceiling above [`tokio::sync::Semaphore::MAX_PERMITS`], which would panic
/// inside the semaphore — for per-workload ceilings, only once the first
/// workload claims a quota.
///
/// [`QuotaRegistry`]: wash_runtime::host::quota::QuotaRegistry
pub fn connection_quotas(
    max_connections: Option<usize>,
    max_http_per_workload: Option<usize>,
    max_sockets_per_workload: Option<usize>,
    max_inbound_per_workload: Option<usize>,
    http_connection_wait: Option<std::time::Duration>,
) -> anyhow::Result<std::sync::Arc<wash_runtime::host::quota::QuotaRegistry>> {
    let checked = |value: Option<usize>, name: &str| -> anyhow::Result<Option<usize>> {
        anyhow::ensure!(value != Some(0), "{name} must be at least 1");
        within_max_permits(value, name)?;
        Ok(value)
    };
    let defaults = wash_runtime::host::quota::QuotaLimits::default();
    let resolve = |value: Option<usize>, default: usize, name: &str| -> anyhow::Result<usize> {
        Ok(checked(value, name)?.unwrap_or(default))
    };
    let limits = wash_runtime::host::quota::QuotaLimits {
        outbound_http: resolve(
            max_http_per_workload,
            defaults.outbound_http,
            "max_outbound_http_connections_per_workload",
        )?,
        outbound_sockets: resolve(
            max_sockets_per_workload,
            defaults.outbound_sockets,
            "max_outbound_socket_connections_per_workload",
        )?,
        inbound_sockets: resolve(
            max_inbound_per_workload,
            defaults.inbound_sockets,
            "max_inbound_socket_connections_per_workload",
        )?,
    };
    let max_connections = checked(max_connections, "max_connections")?;
    if let Some(total) = max_connections
        && limits
            .outbound_http
            .max(limits.outbound_sockets)
            .max(limits.inbound_sockets)
            > total
    {
        // Harmless (the host-wide ceiling simply gates first), but almost
        // certainly an operator mixing the two knobs up.
        tracing::warn!(
            ?limits,
            max_connections = total,
            "a per-workload ceiling exceeds max_connections; the host-wide cap will gate first"
        );
    }

    // An unset flag means the built-in ceiling, not "unbounded": without one, a
    // crowd of workloads each holding its per-guest allowance exhausts the
    // host's file descriptors, and the failures land on ingress and OCI pulls
    // rather than on whoever caused them.
    let host_wide =
        max_connections.or_else(|| Some(wash_runtime::host::quota::default_max_connections()));
    let registry = wash_runtime::host::quota::QuotaRegistry::new(limits, host_wide);
    match http_connection_wait {
        Some(wait) if wait.is_zero() => {
            anyhow::bail!("http_connection_wait must be greater than zero")
        }
        Some(wait) => Ok(std::sync::Arc::new(
            registry.as_ref().clone().with_http_wait(wait),
        )),
        None => Ok(registry),
    }
}

/// Rejects a ceiling above [`tokio::sync::Semaphore::MAX_PERMITS`], where
/// `Semaphore::new` panics, so it fails at startup instead.
pub fn within_max_permits(value: Option<usize>, name: &str) -> anyhow::Result<()> {
    const MAX_PERMITS: usize = tokio::sync::Semaphore::MAX_PERMITS;
    match value {
        Some(v) if v > MAX_PERMITS => {
            anyhow::bail!(
                "{name} must be at most {MAX_PERMITS} (the most a semaphore can hold), got {v}"
            )
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distinguishes_automatic_disabled_and_explicit_limits() -> anyhow::Result<()> {
        for raw in [None, Some(""), Some("  ")] {
            assert_eq!(
                ProcessMemoryPolicy::parse(raw)?,
                ProcessMemoryPolicy::Automatic
            );
        }
        for raw in ["off", " NONE "] {
            assert_eq!(
                ProcessMemoryPolicy::parse(Some(raw))?,
                ProcessMemoryPolicy::Disabled
            );
        }
        assert_eq!(
            ProcessMemoryPolicy::parse(Some("1GiB"))?,
            ProcessMemoryPolicy::Limit(1 << 30)
        );
        assert!(ProcessMemoryPolicy::parse(Some("0")).is_err());
        assert!(ProcessMemoryPolicy::parse(Some("invalid")).is_err());
        Ok(())
    }

    #[test]
    fn max_initial_guest_memory_reads_blank_as_unset() -> anyhow::Result<()> {
        for raw in [None, Some(""), Some("  ")] {
            assert_eq!(parse_max_initial_guest_memory(raw)?, None);
        }
        assert_eq!(parse_max_initial_guest_memory(Some("4GiB"))?, Some(4 << 30));
        assert!(parse_max_initial_guest_memory(Some("0")).is_err());
        assert!(parse_max_initial_guest_memory(Some("off")).is_err());
        Ok(())
    }

    #[test]
    fn max_oci_component_size_parses_sizes_and_reads_blank_as_unset() -> anyhow::Result<()> {
        for raw in [None, Some(""), Some("  ")] {
            assert_eq!(parse_max_oci_component_size(raw)?, None);
        }
        assert_eq!(parse_max_oci_component_size(Some("1GiB"))?, Some(1 << 30));
        assert!(parse_max_oci_component_size(Some("0")).is_err());
        assert!(parse_max_oci_component_size(Some("big")).is_err());
        Ok(())
    }

    #[test]
    fn a_memory_layout_is_named_by_either_flag() -> anyhow::Result<()> {
        use wash_runtime::engine::host_memory::MemoryLayout;
        assert_eq!(parse_memory_layout(None, Some(" "))?, None);
        let default = MemoryLayout::default();
        assert_eq!(
            parse_memory_layout(Some("1GiB"), None)?,
            Some(MemoryLayout {
                reservation: 1 << 30,
                guard: default.guard,
            })
        );
        assert_eq!(
            parse_memory_layout(None, Some("0"))?,
            Some(MemoryLayout {
                reservation: default.reservation,
                guard: 0,
            })
        );
        assert!(parse_memory_layout(Some("0"), None).is_err());
        Ok(())
    }
}

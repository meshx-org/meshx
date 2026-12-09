//! Workload identity: what the control plane grants a workload on the wire,
//! as the host takes it.
//!
//! Translated the way wash-runtime's washlet does (`bind_identity`,
//! `identity_renew`). Whether a host can honour a grant depends on the
//! identity issuer it was built with; without one, a start that names an
//! identity and every renewal are refused with wash's own messages.

use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use wash_runtime::host::trust_bundle::SpiffePeer;
use wash_runtime::host::workload_identity::{IdentityGrant, MtlsDestination, SchedulingLease};
use wash_runtime::host::{Host, HostApi};
use wash_runtime::types::{WorkloadStartRequest, WorkloadStartResponse};
use wash_runtime::washlet::types::v2;

/// A start refused because the host cannot hold identity (wash-runtime's
/// message for the same case).
pub const NO_IDENTITY_ISSUER: &str =
    "the workload names an identity, but this host has no identity issuer";

/// A renewal refused for the same reason (the washlet's message).
pub const NO_ISSUER_TO_RENEW: &str = "this host has no identity issuer";

/// What the control core needs from a host beyond [`HostApi`] to run
/// workloads under an identity.
pub trait IdentityHost: HostApi {
    /// Whether the host was built with an identity issuer.
    fn has_identity_issuer(&self) -> bool;

    /// Start `request` bound to `grant`, reserving the id first so the grant
    /// can never land on another start of the same id.
    fn workload_start_with_identity(
        &self,
        request: WorkloadStartRequest,
        grant: IdentityGrant,
    ) -> impl Future<Output = anyhow::Result<WorkloadStartResponse>>;

    /// Replace a running workload's scheduling lease.
    fn renew_lease(
        &self,
        workload_id: &str,
        identity_ref: Option<&str>,
        lease: SchedulingLease,
    ) -> anyhow::Result<()>;
}

impl IdentityHost for Arc<Host> {
    fn has_identity_issuer(&self) -> bool {
        self.workload_credentials().is_some()
    }

    fn workload_start_with_identity(
        &self,
        request: WorkloadStartRequest,
        grant: IdentityGrant,
    ) -> impl Future<Output = anyhow::Result<WorkloadStartResponse>> {
        Host::workload_start_with_identity(self, request, grant)
    }

    fn renew_lease(
        &self,
        workload_id: &str,
        identity_ref: Option<&str>,
        lease: SchedulingLease,
    ) -> anyhow::Result<()> {
        self.workload_credentials()
            .ok_or_else(|| anyhow::anyhow!(NO_ISSUER_TO_RENEW))?
            .renew_lease(workload_id, identity_ref, lease)
    }
}

/// The grant for a workload in `namespace`, from the identity on the wire.
/// Mirrors the washlet's `bind_identity`, short of binding it.
pub fn grant_from_wire(
    namespace: &str,
    mut identity: v2::WorkloadIdentity,
) -> Result<IdentityGrant, String> {
    let expires_at = lease_expiry(identity.scheduling_lease_expires_at)?;
    let mut lease =
        SchedulingLease::new(std::mem::take(&mut identity.scheduling_lease), expires_at);
    if !identity.signed_lease.is_empty() {
        lease = lease.with_signed_lease(std::mem::take(&mut identity.signed_lease));
    }
    let mtls_destinations = identity
        .mtls_destinations
        .iter()
        .map(|d| {
            let port =
                u16::try_from(d.port).map_err(|_| format!("port {} is out of range", d.port))?;
            let destination = MtlsDestination::new(&d.host, port).map_err(|e| format!("{e:#}"))?;
            if d.server_spiffe_id.is_empty() {
                return Ok(destination);
            }
            let server = SpiffePeer::parse(&d.server_spiffe_id)
                .map_err(|e| format!("mTLS destination {}:{port}: {e:#}", d.host))?;
            Ok(destination.with_server(server))
        })
        .collect::<Result<Vec<_>, String>>()?;

    let mut grant = IdentityGrant::new(identity.approved_digests, lease)
        .with_mtls_destinations(mtls_destinations)
        .with_jwt_audiences(identity.jwt_audiences)
        .with_ingress_hosts(identity.ingress_hosts);
    if !namespace.is_empty() {
        grant = grant.with_namespace(namespace.to_string());
    }
    if !identity.identity_ref.is_empty() {
        grant = grant.with_identity_ref(identity.identity_ref);
    }
    Ok(grant)
}

/// Replace a running workload's scheduling lease. Mirrors the washlet's
/// `identity_renew`: an empty `error` means it was renewed.
pub fn renew(
    host: &impl IdentityHost,
    mut request: v2::WorkloadIdentityRenewRequest,
) -> v2::WorkloadIdentityRenewResponse {
    let renewed = lease_expiry(request.scheduling_lease_expires_at).and_then(|expires_at| {
        let mut lease =
            SchedulingLease::new(std::mem::take(&mut request.scheduling_lease), expires_at);
        if !request.signed_lease.is_empty() {
            lease = lease.with_signed_lease(std::mem::take(&mut request.signed_lease));
        }
        host.renew_lease(
            &request.workload_id,
            Some(request.identity_ref.as_str()).filter(|r| !r.is_empty()),
            lease,
        )
        .map_err(|e| format!("{e:#}"))
    });
    v2::WorkloadIdentityRenewResponse {
        error: renewed.err().unwrap_or_default(),
    }
}

/// A lease expiry in seconds since the Unix epoch.
fn lease_expiry(seconds: i64) -> Result<SystemTime, String> {
    u64::try_from(seconds)
        .ok()
        .and_then(|secs| UNIX_EPOCH.checked_add(Duration::from_secs(secs)))
        .ok_or_else(|| format!("the scheduling lease expiry {seconds} is out of range"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity() -> v2::WorkloadIdentity {
        v2::WorkloadIdentity {
            identity_ref: "api".into(),
            approved_digests: vec!["sha256:abc".into()],
            scheduling_lease: b"lease".to_vec(),
            scheduling_lease_expires_at: 4_000_000_000,
            mtls_destinations: vec![v2::MtlsDestination {
                host: "db.internal".into(),
                port: 5432,
                server_spiffe_id: "spiffe://example.org/db".into(),
            }],
            jwt_audiences: vec!["queue".into()],
            ingress_hosts: vec!["api.example.org".into()],
            ..Default::default()
        }
    }

    #[test]
    fn every_granted_field_lands_in_the_grant() {
        let grant = grant_from_wire("team-a", identity()).unwrap();
        assert_eq!(grant.namespace(), Some("team-a"));
        assert_eq!(grant.identity_ref(), Some("api"));
        assert_eq!(grant.approved_digests(), ["sha256:abc"]);
        assert_eq!(grant.jwt_audiences(), ["queue"]);
        assert_eq!(grant.ingress_hosts(), ["api.example.org"]);
        assert_eq!(grant.mtls_destinations().len(), 1);
        assert_eq!(
            grant.scheduling_lease().expires_at(),
            UNIX_EPOCH + Duration::from_secs(4_000_000_000)
        );
    }

    #[test]
    fn empty_names_are_absent_and_a_signed_lease_is_kept() {
        let mut wire = identity();
        wire.identity_ref.clear();
        wire.signed_lease = b"signed".to_vec();
        let grant = grant_from_wire("", wire).unwrap();
        assert_eq!(grant.namespace(), None);
        assert_eq!(grant.identity_ref(), None);
    }

    #[test]
    fn malformed_grants_are_refused() {
        let mut wire = identity();
        wire.scheduling_lease_expires_at = -1;
        assert!(
            grant_from_wire("ns", wire)
                .unwrap_err()
                .contains("out of range")
        );

        let mut wire = identity();
        wire.mtls_destinations[0].port = 70_000;
        assert!(grant_from_wire("ns", wire).unwrap_err().contains("70000"));

        let mut wire = identity();
        wire.mtls_destinations[0].server_spiffe_id = "not-spiffe".into();
        assert!(
            grant_from_wire("ns", wire)
                .unwrap_err()
                .contains("db.internal")
        );
    }
}

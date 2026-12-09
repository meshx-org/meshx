//! The control envelope: package `meshx.vm.control.v1`, wrapping the
//! `wasmcloud.runtime.v2` workload messages unchanged.
//!
//! As a schema, for controllers written in other languages:
//!
//! ```proto
//! message ControlRequest {
//!   string traceparent = 1;
//!   string id = 2;
//!   oneof body {
//!     wasmcloud.runtime.v2.WorkloadStartRequest start = 3;
//!     wasmcloud.runtime.v2.WorkloadStopRequest stop = 4;
//!     wasmcloud.runtime.v2.WorkloadStatusRequest status = 5;
//!     wasmcloud.runtime.v2.WorkloadStatusBatchRequest status_batch = 6;
//!     wasmcloud.runtime.v2.WorkloadIdentityRenewRequest identity_renew = 7;
//!     // The controller's answer to the host's `issue` with the same id.
//!     IssueResponse issued = 8;
//!   }
//! }
//! message ControlResponse {
//!   string id = 1;
//!   oneof body {
//!     wasmcloud.runtime.v2.WorkloadStartResponse start = 2;
//!     wasmcloud.runtime.v2.WorkloadStopResponse stop = 3;
//!     wasmcloud.runtime.v2.WorkloadStatusResponse status = 4;
//!     wasmcloud.runtime.v2.WorkloadStatusBatchResponse status_batch = 5;
//!     wasmcloud.runtime.v2.WorkloadIdentityRenewResponse identity_renew = 6;
//!     // A request of the host's own; see "Host requests" below.
//!     IssueRequest issue = 7;
//!   }
//!   // Set, with no body, when the request could not be carried out at all.
//!   string error = 15;
//! }
//!
//! // Credentials for a workload the host runs under an identity. The
//! // controller decides, from the scheduling lease, whether to issue them.
//! message IssueRequest {
//!   string workload_id = 1;
//!   string namespace = 2;
//!   string identity_ref = 3;
//!   // `sha256:<hex>` of each component the host loaded.
//!   repeated string loaded_digests = 4;
//!   // The lease the workload was started or last renewed with, as granted.
//!   bytes scheduling_lease = 5;
//!   oneof credential {
//!     // A PKCS#10 request, DER, for a key the host holds: sign an X.509-SVID.
//!     bytes x509_csr = 6;
//!     // Mint a JWT-SVID for this audience alone.
//!     string jwt_audience = 7;
//!   }
//! }
//! message IssueResponse {
//!   oneof result {
//!     X509Chain x509 = 1;
//!     string jwt = 2;
//!     // The controller decided this workload may not have the credential.
//!     string refused = 3;
//!     // The controller could not issue now; the host retries.
//!     string unavailable = 4;
//!   }
//! }
//! message X509Chain {
//!   // DER certificates, leaf first. The leaf must be an X.509-SVID the host
//!   // accepts: one `spiffe://` URI SAN in its trust domain, CA=false, a
//!   // critical key usage allowing digital signatures and no CA signing, and
//!   // no extended key usage or both client and server authentication. It
//!   // must chain to the host's identity trust bundle.
//!   repeated bytes certificates = 1;
//! }
//! ```
//!
//! ## Host requests
//!
//! Each direction carries one message type, so the host's own requests ride
//! the types already flowing: the host sends a `ControlResponse` whose body
//! is `issue`, under an id of its choosing, and the controller answers with a
//! `ControlRequest` whose body is `issued` and whose id echoes it. Ids in the
//! two directions are independent. A host sends `issue` only when it was
//! started with workload identity, so controllers that never grant identity
//! never see one.
//!
//! The runtime messages are wash-runtime's own generated types
//! (`wash_runtime::washlet::types::v2`), not a vendored copy of the protos, so
//! the schema is always the one the linked runtime speaks. Written by hand
//! rather than generated: a handful of messages do not justify a `protoc` build
//! step.

use wash_runtime::washlet::types::v2;

/// A command for the host, correlated by `id`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct ControlRequest {
    /// W3C `traceparent` of the sender's span; empty when it has none.
    #[prost(string, tag = "1")]
    pub traceparent: String,
    /// Echoed in the response so the sender can match them up.
    #[prost(string, tag = "2")]
    pub id: String,
    #[prost(oneof = "control_request::Body", tags = "3, 4, 5, 6, 7, 8")]
    pub body: Option<control_request::Body>,
}

pub mod control_request {
    use super::v2;

    // As prost would generate it; a start carries the whole workload.
    #[allow(clippy::large_enum_variant)]
    #[derive(Clone, PartialEq, prost::Oneof)]
    pub enum Body {
        #[prost(message, tag = "3")]
        Start(v2::WorkloadStartRequest),
        #[prost(message, tag = "4")]
        Stop(v2::WorkloadStopRequest),
        #[prost(message, tag = "5")]
        Status(v2::WorkloadStatusRequest),
        #[prost(message, tag = "6")]
        StatusBatch(v2::WorkloadStatusBatchRequest),
        #[prost(message, tag = "7")]
        IdentityRenew(v2::WorkloadIdentityRenewRequest),
        /// The answer to the host's own `issue` request with the same id.
        #[prost(message, tag = "8")]
        Issued(super::IssueResponse),
    }
}

/// The host's answer to the [`ControlRequest`] with the same `id`.
#[derive(Clone, PartialEq, prost::Message)]
pub struct ControlResponse {
    #[prost(string, tag = "1")]
    pub id: String,
    /// Unset only when `error` says why.
    #[prost(oneof = "control_response::Body", tags = "2, 3, 4, 5, 6, 7")]
    pub body: Option<control_response::Body>,
    /// Why the request could not be carried out at all: it had no body, or
    /// it was malformed in a way its own response type cannot report.
    #[prost(string, tag = "15")]
    pub error: String,
}

pub mod control_response {
    use super::v2;

    // As prost would generate it; a start carries the whole workload.
    #[allow(clippy::large_enum_variant)]
    #[derive(Clone, PartialEq, prost::Oneof)]
    pub enum Body {
        #[prost(message, tag = "2")]
        Start(v2::WorkloadStartResponse),
        #[prost(message, tag = "3")]
        Stop(v2::WorkloadStopResponse),
        #[prost(message, tag = "4")]
        Status(v2::WorkloadStatusResponse),
        #[prost(message, tag = "5")]
        StatusBatch(v2::WorkloadStatusBatchResponse),
        #[prost(message, tag = "6")]
        IdentityRenew(v2::WorkloadIdentityRenewResponse),
        /// A request of the host's own, under an id of its choosing.
        #[prost(message, tag = "7")]
        Issue(super::IssueRequest),
    }
}

/// Credentials the host asks its controller to issue for a workload.
#[derive(Clone, PartialEq, prost::Message)]
pub struct IssueRequest {
    #[prost(string, tag = "1")]
    pub workload_id: String,
    #[prost(string, tag = "2")]
    pub namespace: String,
    #[prost(string, tag = "3")]
    pub identity_ref: String,
    /// `sha256:<hex>` of each component the host loaded.
    #[prost(string, repeated, tag = "4")]
    pub loaded_digests: Vec<String>,
    /// The lease the workload was started or last renewed with.
    #[prost(bytes = "vec", tag = "5")]
    pub scheduling_lease: Vec<u8>,
    #[prost(oneof = "issue_request::Credential", tags = "6, 7")]
    pub credential: Option<issue_request::Credential>,
}

pub mod issue_request {
    #[derive(Clone, PartialEq, prost::Oneof)]
    pub enum Credential {
        /// A DER PKCS#10 request for a key the host holds.
        #[prost(bytes = "vec", tag = "6")]
        X509Csr(Vec<u8>),
        /// The one audience a JWT-SVID is minted for.
        #[prost(string, tag = "7")]
        JwtAudience(String),
    }
}

/// The controller's answer to an [`IssueRequest`].
#[derive(Clone, PartialEq, prost::Message)]
pub struct IssueResponse {
    #[prost(oneof = "issue_response::Result", tags = "1, 2, 3, 4")]
    pub result: Option<issue_response::Result>,
}

pub mod issue_response {
    #[derive(Clone, PartialEq, prost::Oneof)]
    pub enum Result {
        #[prost(message, tag = "1")]
        X509(super::X509Chain),
        #[prost(string, tag = "2")]
        Jwt(String),
        /// The controller decided the workload may not have it.
        #[prost(string, tag = "3")]
        Refused(String),
        /// The controller could not issue now.
        #[prost(string, tag = "4")]
        Unavailable(String),
    }
}

/// An issued X.509-SVID.
#[derive(Clone, PartialEq, prost::Message)]
pub struct X509Chain {
    /// DER certificates, leaf first.
    #[prost(bytes = "vec", repeated, tag = "1")]
    pub certificates: Vec<Vec<u8>>,
}

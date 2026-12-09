//! An identity issuer that asks the controller.
//!
//! wash-runtime holds every workload's keys and asks an [`IdentityIssuer`]
//! only to sign a request for one, or to mint a JWT-SVID. This one sends each
//! such request to the controller over the control channel, with the
//! workload's scheduling lease, and leaves the decision to it: whether to
//! sign itself or pass the request on to a signer it trusts is the
//! controller's business.

use std::time::Duration;

use rustls_pki_types::CertificateDer;
use wash_runtime::host::workload_identity::{
    IdentityIssuer, IssueRequest as RuntimeIssueRequest, IssuerError, JwtSvid, X509Svid,
};

use super::envelope::{IssueRequest, issue_request, issue_response};
use super::link::ControllerLink;

/// How long one request waits for the controller. wash-runtime abandons an
/// issuer call after 30 seconds and retries; answering first lets the
/// request be forgotten here before it is retried.
pub const ISSUE_TIMEOUT: Duration = Duration::from_secs(25);

/// Issues through whichever controller is connected.
pub struct ControllerIssuer {
    link: ControllerLink,
    timeout: Duration,
}

impl ControllerIssuer {
    pub fn new(link: ControllerLink) -> Self {
        Self {
            link,
            timeout: ISSUE_TIMEOUT,
        }
    }

    async fn ask(&self, request: IssueRequest) -> Result<issue_response::Result, IssuerError> {
        let response = self
            .link
            .issue(request, self.timeout)
            .await
            .map_err(|e| IssuerError::Unavailable(e.to_string()))?;
        match response.result {
            Some(issue_response::Result::Refused(why)) => Err(IssuerError::Refused(why)),
            Some(issue_response::Result::Unavailable(why)) => Err(IssuerError::Unavailable(why)),
            Some(issued) => Ok(issued),
            None => Err(IssuerError::Unavailable(
                "the controller answered without a result".into(),
            )),
        }
    }
}

/// The wire request for wash-runtime's.
fn wire_request(
    request: &RuntimeIssueRequest<'_>,
    credential: issue_request::Credential,
) -> IssueRequest {
    IssueRequest {
        workload_id: request.workload_id.to_string(),
        namespace: request.namespace.unwrap_or_default().to_string(),
        identity_ref: request.identity_ref.unwrap_or_default().to_string(),
        loaded_digests: request.loaded_digests.to_vec(),
        scheduling_lease: request.scheduling_lease.to_vec(),
        credential: Some(credential),
    }
}

fn x509_svid(issued: issue_response::Result) -> Result<X509Svid, IssuerError> {
    match issued {
        issue_response::Result::X509(chain) if !chain.certificates.is_empty() => Ok(X509Svid::new(
            chain
                .certificates
                .into_iter()
                .map(CertificateDer::from)
                .collect(),
        )),
        _ => Err(wrong_kind("an X.509 certificate chain")),
    }
}

fn jwt_svid(issued: issue_response::Result) -> Result<JwtSvid, IssuerError> {
    match issued {
        issue_response::Result::Jwt(token) if !token.is_empty() => Ok(JwtSvid::new(token)),
        _ => Err(wrong_kind("a JWT-SVID")),
    }
}

/// A well-formed answer of the wrong kind is the controller's fault, not a
/// decision about the workload, so the host retries rather than giving up.
fn wrong_kind(wanted: &str) -> IssuerError {
    IssuerError::Unavailable(format!("the controller answered without {wanted}"))
}

#[async_trait::async_trait]
impl IdentityIssuer for ControllerIssuer {
    async fn issue_x509(
        &self,
        request: &RuntimeIssueRequest<'_>,
        csr_der: &[u8],
    ) -> Result<X509Svid, IssuerError> {
        let credential = issue_request::Credential::X509Csr(csr_der.to_vec());
        x509_svid(self.ask(wire_request(request, credential)).await?)
    }

    async fn issue_jwt(
        &self,
        request: &RuntimeIssueRequest<'_>,
        audience: &str,
    ) -> Result<JwtSvid, IssuerError> {
        let credential = issue_request::Credential::JwtAudience(audience.to_string());
        jwt_svid(self.ask(wire_request(request, credential)).await?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host_control::envelope::{
        ControlResponse, IssueResponse, X509Chain, control_response,
    };
    use crate::host_control::link::Attachment;
    use tokio::sync::mpsc;

    /// A controller that answers one request with `answer`, and hands back
    /// what the host sent.
    fn controller(
        link: &ControllerLink,
        answer: issue_response::Result,
    ) -> (Attachment, tokio::task::JoinHandle<IssueRequest>) {
        let (outbox, mut sent) = mpsc::unbounded_channel::<ControlResponse>();
        let attached = link.attach(outbox);
        let link = link.clone();
        let answering = tokio::spawn(async move {
            let message = sent.recv().await.unwrap();
            let Some(control_response::Body::Issue(request)) = message.body else {
                panic!("expected an issue request");
            };
            link.answer(
                &message.id,
                IssueResponse {
                    result: Some(answer),
                },
            );
            request
        });
        (attached, answering)
    }

    fn csr_request() -> IssueRequest {
        IssueRequest {
            workload_id: "w-1".into(),
            credential: Some(issue_request::Credential::X509Csr(b"csr".to_vec())),
            ..Default::default()
        }
    }

    async fn ask_x509(issuer: &ControllerIssuer) -> Result<X509Svid, IssuerError> {
        x509_svid(issuer.ask(csr_request()).await?)
    }

    #[tokio::test]
    async fn the_request_reaches_the_controller_and_the_chain_comes_back() {
        let link = ControllerLink::new();
        let issuer = ControllerIssuer::new(link.clone());
        let (_attached, answering) = controller(
            &link,
            issue_response::Result::X509(X509Chain {
                certificates: vec![b"leaf".to_vec(), b"ca".to_vec()],
            }),
        );
        let svid = ask_x509(&issuer).await.unwrap();
        assert_eq!(svid.chain().len(), 2);
        assert_eq!(svid.chain()[0].as_ref(), b"leaf");
        assert_eq!(answering.await.unwrap(), csr_request());
    }

    #[tokio::test]
    async fn a_refusal_is_final_and_everything_else_is_retried() {
        let link = ControllerLink::new();
        let issuer = ControllerIssuer::new(link.clone());

        let (_a, _) = controller(&link, issue_response::Result::Refused("no lease".into()));
        assert_eq!(
            ask_x509(&issuer).await.err(),
            Some(IssuerError::Refused("no lease".into()))
        );
        let (_b, _) = controller(&link, issue_response::Result::Unavailable("busy".into()));
        assert_eq!(
            ask_x509(&issuer).await.err(),
            Some(IssuerError::Unavailable("busy".into()))
        );
        let (_c, _) = controller(&link, issue_response::Result::Jwt("token".into()));
        assert!(matches!(
            ask_x509(&issuer).await,
            Err(IssuerError::Unavailable(_))
        ));
        let (_d, _) = controller(&link, issue_response::Result::X509(X509Chain::default()));
        assert!(matches!(
            ask_x509(&issuer).await,
            Err(IssuerError::Unavailable(_))
        ));
    }

    #[tokio::test]
    async fn without_a_controller_the_issuer_is_unavailable() {
        let issuer = ControllerIssuer::new(ControllerLink::new());
        assert!(matches!(
            ask_x509(&issuer).await,
            Err(IssuerError::Unavailable(_))
        ));
    }

    #[test]
    fn a_jwt_answer_must_carry_a_token() {
        assert_eq!(
            jwt_svid(issue_response::Result::Jwt("t".into()))
                .unwrap()
                .token(),
            "t"
        );
        assert!(jwt_svid(issue_response::Result::Jwt(String::new())).is_err());
        assert!(jwt_svid(issue_response::Result::X509(X509Chain::default())).is_err());
    }
}

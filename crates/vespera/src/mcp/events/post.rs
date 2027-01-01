//! One request to the URL of a subscription.
//!
//! The connection goes to the address that was checked, never to a name that is looked up
//! once more, and there is no code here that follows a redirect or asks a proxy.

#[cfg(test)]
use std::net::IpAddr;
use std::{net::SocketAddr, sync::Arc, time::Duration};

use axum::{
    body::{Body, Bytes, to_bytes},
    http::{HeaderName, HeaderValue, Method, Request, StatusCode, header},
};
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::{TcpStream, lookup_host},
    task::JoinSet,
    time::timeout,
};
use tokio_rustls::{
    TlsConnector,
    rustls::{ClientConfig, RootCertStore, crypto::aws_lc_rs::default_provider},
};

use super::address::{Reach, Target};

/// The time a receiver has for a request, from the lookup of its name to its answer.
const PATIENCE: Duration = Duration::from_secs(10);
/// The part of it for a connection to one of its addresses, so that the next is tried.
const CONNECT: Duration = Duration::from_secs(3);
/// The most that is read of an answer.
const ANSWER: usize = 16 * 1024;

/// Why a webhook did not arrive. The specification allows a client to be told these and
/// nothing else, or the server would show it what answers inside its network.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    /// Nothing answers there, or the address is none a webhook may go to.
    ConnectionRefused,
    Timeout,
    TlsError,
    /// Any answer but a success and a `5xx`, a redirect too.
    Http4xx,
    Http5xx,
    ChallengeFailed,
}

impl Failure {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ConnectionRefused => "connection_refused",
            Self::Timeout => "timeout",
            Self::TlsError => "tls_error",
            Self::Http4xx => "http_4xx",
            Self::Http5xx => "http_5xx",
            Self::ChallengeFailed => "challenge_failed",
        }
    }
}

/// An answer that came: its status, and its body when it was asked for.
#[derive(Debug)]
pub struct Reply {
    pub status: StatusCode,
    /// `None` when it was too long, or broke off.
    pub body: Option<Bytes>,
}

impl Reply {
    /// The failure its status is.
    pub fn failure(&self) -> Option<Failure> {
        match self.status {
            status if status.is_success() => None,
            status if status.is_server_error() => Some(Failure::Http5xx),
            _ => Some(Failure::Http4xx),
        }
    }
}

/// Sends the requests.
#[derive(Clone)]
pub struct Post {
    tls: TlsConnector,
    pub reach: Reach,
    names: Names,
}

/// Who tells the addresses of a name.
#[derive(Clone)]
enum Names {
    System,
    #[cfg(test)]
    Of(Arc<Lookup>),
}

#[cfg(test)]
type Lookup = dyn Fn(&str) -> Vec<IpAddr> + Send + Sync;

impl Post {
    /// Trusts the certificate authorities this machine trusts.
    pub fn new(reach: Reach) -> Self {
        let mut roots = RootCertStore::empty();
        roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
        if roots.is_empty() {
            super::tell(
                "this machine has no certificate authorities, so no webhook can be sent: \
                 install its `ca-certificates`, or name a file of them in `SSL_CERT_FILE`",
            );
        }
        Self::trusting(roots, reach)
    }

    fn trusting(roots: RootCertStore, reach: Reach) -> Self {
        // The provider is named, so the one an app may have installed is left alone.
        let config = ClientConfig::builder_with_provider(Arc::new(default_provider()))
            .with_safe_default_protocol_versions()
            .expect("the provider has the cipher suites of TLS 1.2 and 1.3")
            .with_root_certificates(roots)
            .with_no_client_auth();
        Self {
            tls: TlsConnector::from(Arc::new(config)),
            reach,
            names: Names::System,
        }
    }

    /// Posts `body` to `target`. The body of the answer is read when `reads` says so.
    pub async fn send(
        &self,
        target: &Target,
        headers: Vec<(HeaderName, HeaderValue)>,
        body: Bytes,
        reads: bool,
    ) -> Result<Reply, Failure> {
        let mut request = Request::new(Body::from(body));
        *request.method_mut() = Method::POST;
        *request.uri_mut() = target.path.clone();
        let own = [
            (header::HOST, target.authority.clone()),
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/json"),
            ),
            (
                header::USER_AGENT,
                HeaderValue::from_static(concat!("vespera/", env!("CARGO_PKG_VERSION"))),
            ),
        ];
        request.headers_mut().extend(own);
        request.headers_mut().extend(headers);
        let exchange = async {
            let stream = self.connect(target).await?;
            match &target.tls {
                None => exchange(stream, request, reads).await,
                Some(name) => {
                    let stream = self.tls.connect(name.clone(), stream).await;
                    let stream = stream.map_err(|_| Failure::TlsError)?;
                    exchange(stream, request, reads).await
                }
            }
        };
        let answer = timeout(PATIENCE, exchange).await;
        answer.unwrap_or(Err(Failure::Timeout))
    }

    /// A connection to an address of `target`, once every address it has is one webhooks
    /// may go to: a name with a private one among them is not trusted with the others.
    async fn connect(&self, target: &Target) -> Result<TcpStream, Failure> {
        let addresses = self.addresses(target).await;
        if addresses.is_empty() || !addresses.iter().all(|found| self.reach.allows(found.ip())) {
            return Err(Failure::ConnectionRefused);
        }
        let mut failure = Failure::ConnectionRefused;
        for address in addresses {
            match timeout(CONNECT, TcpStream::connect(address)).await {
                Ok(Ok(stream)) => return Ok(stream),
                Ok(Err(_)) => {}
                Err(_) => failure = Failure::Timeout,
            }
        }
        Err(failure)
    }

    async fn addresses(&self, target: &Target) -> Vec<SocketAddr> {
        let (host, port) = (target.host.as_str(), target.port);
        match &self.names {
            Names::System => lookup_host((host, port))
                .await
                .map(Iterator::collect)
                .unwrap_or_default(),
            #[cfg(test)]
            Names::Of(names) => {
                let found = names(host).into_iter();
                found.map(|ip| SocketAddr::new(ip, port)).collect()
            }
        }
    }
}

async fn exchange(
    stream: impl AsyncRead + AsyncWrite + Send + Unpin + 'static,
    request: Request<Body>,
    reads: bool,
) -> Result<Reply, Failure> {
    let refused = |_| Failure::ConnectionRefused;
    let mut connections = http1::Builder::new();
    connections.max_buf_size(64 * 1024);
    let (mut sender, connection) = connections
        .handshake(TokioIo::new(stream))
        .await
        .map_err(refused)?;
    // Ends with this call, whatever ends it: a set that is dropped stops its tasks.
    let mut driver = JoinSet::new();
    driver.spawn(connection);
    let (parts, body) = sender
        .send_request(request)
        .await
        .map_err(refused)?
        .into_parts();
    let body = if reads {
        to_bytes(Body::new(body), ANSWER).await.ok()
    } else {
        None
    };
    Ok(Reply {
        status: parts.status,
        body,
    })
}

#[cfg(test)]
mod tests;

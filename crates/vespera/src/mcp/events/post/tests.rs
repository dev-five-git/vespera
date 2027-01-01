use std::sync::atomic::{AtomicUsize, Ordering};

use rstest::rstest;
use tokio::{
    io::{AsyncReadExt as _, AsyncWriteExt as _},
    net::TcpListener,
    sync::mpsc,
};
use tokio_rustls::{
    TlsAcceptor,
    rustls::{ServerConfig, pki_types::PrivateKeyDer},
};

use super::*;

/// A receiver on this machine: its port, and the requests it got as they came.
struct Receiver {
    port: u16,
    got: mpsc::UnboundedReceiver<String>,
}

impl Receiver {
    /// Answers every request with `answer`; with `tls`, in the way it says.
    async fn start(answer: String, tls: Option<TlsAcceptor>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (tell, got) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                match &tls {
                    None => serve(stream, &answer, "", &tell).await,
                    Some(tls) => {
                        if let Ok(stream) = tls.accept(stream).await {
                            let name = stream.get_ref().1.server_name();
                            let name = name.unwrap_or_default().to_owned();
                            serve(stream, &answer, &name, &tell).await;
                        } else {
                            tell.send("no TLS".to_owned()).unwrap();
                        }
                    }
                }
            }
        });
        Self { port, got }
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    /// The requests so far.
    fn got(&mut self) -> Vec<String> {
        std::iter::from_fn(|| self.got.try_recv().ok()).collect()
    }
}

async fn serve(
    mut stream: impl AsyncRead + AsyncWrite + Unpin,
    answer: &str,
    name: &str,
    tell: &mpsc::UnboundedSender<String>,
) {
    let mut request = String::new();
    while !request.ends_with('}') {
        let mut buffer = [0; 4096];
        match stream.read(&mut buffer).await {
            Ok(0) | Err(_) => break,
            Ok(length) => request.push_str(&String::from_utf8_lossy(&buffer[..length])),
        }
    }
    tell.send(format!("{name}{request}")).unwrap();
    let _ = stream.write_all(answer.as_bytes()).await;
    let _ = stream.shutdown().await;
}

fn answer(status: &str, headers: &str, body: &str) -> String {
    let length = body.len();
    format!("HTTP/1.1 {status}\r\ncontent-length: {length}\r\n{headers}\r\n{body}")
}

/// A sender for which every name is at `addresses`.
fn named(addresses: &[&str], reach: Reach) -> Post {
    let addresses: Vec<IpAddr> = addresses.iter().map(|ip| ip.parse().unwrap()).collect();
    Post {
        names: Names::Of(Arc::new(move |_| addresses.clone())),
        ..Post::trusting(RootCertStore::empty(), reach)
    }
}

fn local() -> Post {
    Post::trusting(RootCertStore::empty(), Reach::Loopback)
}

async fn send(post: &Post, url: &str) -> Result<Reply, Failure> {
    let target = Target::read(url, post.reach).unwrap();
    let headers = vec![(
        HeaderName::from_static("webhook-id"),
        HeaderValue::from_static("msg_1"),
    )];
    let body = Bytes::from_static(br#"{"a":1}"#);
    post.send(&target, headers, body, true).await
}

#[tokio::test]
async fn a_webhook_is_one_plain_request() {
    let mut receiver = Receiver::start(answer("200 OK", "", "{}"), None).await;
    let reply = send(&local(), &receiver.url("/hook?a=b")).await.unwrap();
    assert_eq!((reply.status, reply.failure()), (StatusCode::OK, None));
    assert_eq!(reply.body.unwrap(), "{}");
    let request = receiver.got().concat();
    let request = request
        .replace(&receiver.port.to_string(), "PORT")
        .replace(env!("CARGO_PKG_VERSION"), "VERSION")
        .replace("\r\n", "\n");
    insta::assert_snapshot!(request, @r#"
    POST /hook?a=b HTTP/1.1
    host: 127.0.0.1:PORT
    content-type: application/json
    user-agent: vespera/VERSION
    webhook-id: msg_1
    content-length: 7

    {"a":1}
    "#);
}

#[rstest]
#[case("204 No Content", None)]
#[case("400 Bad Request", Some(Failure::Http4xx))]
#[case("410 Gone", Some(Failure::Http4xx))]
#[case("500 Internal Server Error", Some(Failure::Http5xx))]
#[tokio::test]
async fn an_answer_is_told_by_its_class(#[case] status: &str, #[case] failure: Option<Failure>) {
    let receiver = Receiver::start(answer(status, "", ""), None).await;
    let reply = send(&local(), &receiver.url("/")).await.unwrap();
    assert_eq!(reply.failure(), failure);
}

/// A redirect is an answer, and what it names is never asked.
#[tokio::test]
async fn no_redirect_is_followed() {
    let mut inside = Receiver::start(answer("200 OK", "", "{}"), None).await;
    let location = format!("location: {}\r\n", inside.url("/secret"));
    let mut receiver = Receiver::start(answer("307 Temporary Redirect", &location, ""), None).await;
    let reply = send(&local(), &receiver.url("/")).await.unwrap();
    assert_eq!(reply.failure(), Some(Failure::Http4xx));
    assert_eq!(receiver.got().len(), 1);
    assert_eq!(inside.got(), [""; 0]);
}

/// Nobody is connected to, whatever a name is said to be, when one address of it is
/// inside.
#[rstest]
#[case::private_alone(&["127.0.0.1"])]
#[case::private_among_public(&["8.8.8.8", "127.0.0.1"])]
#[case::mapped(&["::ffff:127.0.0.1"])]
#[case::no_address(&[])]
#[tokio::test]
async fn a_name_of_a_private_address_is_refused(#[case] addresses: &[&str]) {
    let mut receiver = Receiver::start(answer("200 OK", "", "{}"), None).await;
    let url = format!("https://hooks.example.com:{}/", receiver.port);
    let sent = send(&named(addresses, Reach::Public), &url).await;
    assert_eq!(sent.unwrap_err(), Failure::ConnectionRefused);
    assert_eq!(receiver.got(), [""; 0]);
}

/// DNS rebinding: a name that was public once is looked up and checked for each request.
#[tokio::test]
async fn a_name_is_checked_at_each_connection() {
    let (mut receiver, mut post) = certified("hooks.example.com").await;
    let asked = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&asked);
    post.names = Names::Of(Arc::new(move |_| {
        let first = count.fetch_add(1, Ordering::Relaxed) == 0;
        let address = if first {
            "127.0.0.1"
        } else {
            "169.254.169.254"
        };
        vec![address.parse().unwrap()]
    }));
    let url = format!("https://hooks.example.com:{}/", receiver.port);
    assert_eq!(send(&post, &url).await.unwrap().failure(), None);
    let moved = send(&post, &url).await;
    assert_eq!(moved.unwrap_err(), Failure::ConnectionRefused);
    assert_eq!(asked.load(Ordering::Relaxed), 2);
    assert_eq!(receiver.got().len(), 1);
}

#[tokio::test]
async fn a_closed_port_refuses() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    drop(listener);
    assert_eq!(
        send(&local(), &url).await.unwrap_err(),
        Failure::ConnectionRefused
    );
}

/// The paused clock jumps to the end of the wait once nothing else happens.
#[tokio::test(start_paused = true)]
async fn a_silent_receiver_is_given_up() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    assert_eq!(send(&local(), &url).await.unwrap_err(), Failure::Timeout);
}

#[tokio::test]
async fn a_long_answer_is_not_read() {
    let long = "x".repeat(ANSWER + 1);
    let receiver = Receiver::start(answer("200 OK", "", &long), None).await;
    let reply = send(&local(), &receiver.url("/")).await.unwrap();
    assert_eq!((reply.failure(), reply.body), (None, None));
}

/// A receiver whose certificate is for `name`, and the sender that trusts it.
async fn certified(name: &str) -> (Receiver, Post) {
    let made = rcgen::generate_simple_self_signed([name.to_owned()]).unwrap();
    let certificate = made.cert.der().clone();
    let key = PrivateKeyDer::try_from(made.signing_key.serialize_der()).unwrap();
    let server = ServerConfig::builder_with_provider(Arc::new(default_provider()))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![certificate.clone()], key)
        .unwrap();
    let mut roots = RootCertStore::empty();
    roots.add(certificate).unwrap();
    let tls = TlsAcceptor::from(Arc::new(server));
    let receiver = Receiver::start(answer("200 OK", "", "{}"), Some(tls)).await;
    let post = Post {
        names: Names::Of(Arc::new(|_| vec!["127.0.0.1".parse().unwrap()])),
        ..Post::trusting(roots, Reach::Loopback)
    };
    (receiver, post)
}

/// The connection is to the address that was checked, and the name is still the one the
/// receiver is asked for and has to prove.
#[tokio::test]
async fn a_receiver_proves_its_name() {
    let (mut receiver, post) = certified("hooks.example.com").await;
    let host = format!("hooks.example.com:{}", receiver.port);
    let url = format!("https://{host}/hook");
    assert_eq!(send(&post, &url).await.unwrap().failure(), None);
    let request = receiver.got().concat();
    assert!(
        request.starts_with("hooks.example.comPOST /hook HTTP/1.1\r\n"),
        "{request}"
    );
    assert!(request.contains(&format!("host: {host}\r\n")), "{request}");
}

#[rstest]
#[case::of_another_name("other.example.com", true)]
#[case::nobody_vouches_for("hooks.example.com", false)]
#[tokio::test]
async fn a_certificate_has_to_be_right(#[case] name: &str, #[case] trusted: bool) {
    let (mut receiver, mut post) = certified(name).await;
    if !trusted {
        post.tls = local().tls;
    }
    let url = format!("https://hooks.example.com:{}/", receiver.port);
    assert_eq!(send(&post, &url).await.unwrap_err(), Failure::TlsError);
    let got = receiver.got.recv().await.unwrap();
    assert!(!got.contains("POST"), "nothing was sent: {got}");
}

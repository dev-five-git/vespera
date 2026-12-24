//! What a dispatch that ran out of time leaves behind.
//!
//! Own test binary: the deadline is fixed at the first dispatch of a process.

use std::ops::ControlFlow;
use std::sync::Once;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use axum::{Router, routing::get};
use tokio::sync::{Mutex, MutexGuard};
use vespera_inprocess::{
    RequestChunk, dispatch_bidirectional_streaming_with_header,
    dispatch_streaming_with_header_async, register_app, set_dispatch_timeout,
};

/// The future of a `/waits` handler is alive.
static HELD: AtomicBool = AtomicBool::new(false);

struct Held;

impl Held {
    fn new() -> Self {
        HELD.store(true, Ordering::SeqCst);
        Self
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        HELD.store(false, Ordering::SeqCst);
    }
}

/// Every test of this binary holds the lock it returns for its whole body: one
/// that first reaches the callsite of the dispatch span while no subscriber of
/// its own thread listens turns it off for the subscriber of another.
async fn setup() -> MutexGuard<'static, ()> {
    static SERIAL: Mutex<()> = Mutex::const_new(());
    static ONCE: Once = Once::new();
    let guard = SERIAL.lock().await;
    ONCE.call_once(|| {
        assert!(set_dispatch_timeout(Duration::from_millis(20)));
        register_app(|| {
            Router::new()
                .route(
                    "/waits",
                    get(|| async {
                        let _held = Held::new();
                        std::future::pending::<()>().await;
                    }),
                )
                .route(
                    "/stalls",
                    get(|| async {
                        axum::body::Body::from_stream(futures_util::stream::pending::<
                            std::io::Result<bytes::Bytes>,
                        >())
                    }),
                )
        });
    });
    guard
}

fn get_wire(path: &str) -> Vec<u8> {
    let header = format!(r#"{{"v":1,"method":"GET","path":"{path}"}}"#);
    let mut wire = u32::try_from(header.len()).unwrap().to_be_bytes().to_vec();
    wire.extend_from_slice(header.as_bytes());
    wire
}

/// Whatever the handler holds (a connection, a permit) is free while a client
/// that may be slow takes the `504`.
#[tokio::test(flavor = "multi_thread")]
async fn a_timed_out_handler_is_gone_when_its_504_is_delivered() {
    let _serial = setup().await;
    let mut seen = Vec::new();
    let mut on_header = |mode: &'static str, header: &[u8]| {
        assert!(String::from_utf8_lossy(header).contains(r#""status":504"#));
        seen.push((mode, HELD.load(Ordering::SeqCst)));
    };
    let _ = dispatch_streaming_with_header_async(
        get_wire("/waits"),
        |header| on_header("streaming", header),
        |_| ControlFlow::Continue(()),
    )
    .await;
    let _ = dispatch_bidirectional_streaming_with_header(
        get_wire("/waits"),
        || RequestChunk::End,
        |_| ControlFlow::Continue(()),
        |header| on_header("bidirectional", header),
    )
    .await;
    assert_eq!(seen, [("streaming", false), ("bidirectional", false)]);
}

/// The `504` of a response that is written into a larger buffer is recorded on
/// the span of the dispatch that produced it.
#[cfg(feature = "tracing")]
#[tokio::test]
async fn the_504_of_a_continued_write_is_recorded_on_its_dispatch_span() {
    use std::fmt::Debug;
    use std::sync::Arc;

    use tracing::field::{Field, Visit};
    use tracing::span::{Id, Record};
    use tracing_subscriber::layer::{Context, Layer, SubscriberExt};
    use vespera_inprocess::{ResumableDirectWrite, dispatch_into_async_borrowed_resumable};

    /// Every `status` recorded onto a span.
    #[derive(Clone, Default)]
    struct Statuses(Arc<std::sync::Mutex<Vec<String>>>);

    impl Visit for Statuses {
        fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
            if field.name() == "status" {
                self.0.lock().unwrap().push(format!("{value:?}"));
            }
        }
    }

    impl<S: tracing::Subscriber> Layer<S> for Statuses {
        fn on_record(&self, _: &Id, values: &Record<'_>, _: Context<'_, S>) {
            values.record(&mut self.clone());
        }
    }

    let _serial = setup().await;
    let statuses = Statuses::default();
    let subscriber = tracing_subscriber::registry().with(statuses.clone());
    let _subscriber = tracing::subscriber::set_default(subscriber);
    tracing::callsite::rebuild_interest_cache();
    let first = dispatch_into_async_borrowed_resumable(&get_wire("/stalls"), &mut [0; 8]).await;
    let ResumableDirectWrite::Overflow(pending) = first else {
        panic!("the response does not fit an 8-byte buffer");
    };
    let mut out = [0; 1024];
    let written = pending.write_into(&mut out).await;
    assert!(matches!(written, ResumableDirectWrite::Complete(_)));
    assert!(String::from_utf8_lossy(&out).contains(r#""status":504"#));
    assert_eq!(*statuses.0.lock().unwrap(), ["200", "504"]);
}

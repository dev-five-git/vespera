//! Unit-test subscriber for the `tracing` diagnostics (tracing builds only).
//!
//! The `cron` `capture` seam records a message just before the `tracing`
//! event is emitted, so reading only that seam passes even if the event line
//! is deleted or retargeted; `multipart` has no capture seam at all.  This
//! installs a process-wide subscriber that records the events a real
//! subscriber receives (level, target, message), so the `cron` and
//! `multipart` tests assert the event itself.

use std::{
    fmt::Debug,
    sync::{Mutex, Once, PoisonError},
};

use tracing::{
    Event, Level, Subscriber,
    field::{Field, Visit},
};
use tracing_subscriber::{
    Layer,
    layer::{Context, SubscriberExt},
};

/// One event as a subscriber sees it: `(level, target, message)`.
pub type Recorded = (Level, String, String);

static EVENTS: Mutex<Vec<Recorded>> = Mutex::new(Vec::new());
static INSTALL: Once = Once::new();

/// Keeps the `message` field of an event.
#[derive(Default)]
struct Message(String);

impl Visit for Message {
    fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
        if field.name() == "message" {
            self.0 = format!("{value:?}");
        }
    }
}

struct Recorder;

impl<S: Subscriber> Layer<S> for Recorder {
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        let mut message = Message::default();
        event.record(&mut message);
        let meta = event.metadata();
        EVENTS.lock().unwrap_or_else(PoisonError::into_inner).push((
            *meta.level(),
            meta.target().to_owned(),
            message.0,
        ));
    }
}

/// Makes the recorder the process-wide subscriber, once per test binary, so
/// events emitted on runtime worker threads are recorded too.  If another
/// subscriber was installed first, nothing is recorded and the assertions
/// that use [`events`] fail.
pub fn install() {
    INSTALL.call_once(|| {
        let subscriber = tracing_subscriber::registry().with(Recorder);
        let _ = tracing::subscriber::set_global_default(subscriber);
    });
}

/// Every event recorded so far.
pub fn events() -> Vec<Recorded> {
    EVENTS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

//! How many webhooks are under way, how often one is tried again, and how often a host may
//! be asked to confirm a URL.

use std::{
    collections::HashMap,
    hash::{BuildHasher as _, RandomState},
    sync::{Arc, Mutex, PoisonError, Weak},
    time::Duration,
};

use tokio::{
    sync::{OwnedSemaphorePermit, Semaphore},
    time::{Instant, sleep},
};

/// How long a webhook waits after each failed attempt. With the ten seconds an attempt
/// may take and the spread, the fifth and last one ends within 15 minutes.
const WAITS: [Duration; 4] = [
    Duration::from_secs(5),
    Duration::from_secs(30),
    Duration::from_secs(120),
    Duration::from_secs(600),
];

/// What became of an attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Attempt {
    /// It arrived, or nobody wants it any more.
    Over,
    Again,
}

/// Runs `attempt` until it is over, five times at most. `false` when none was.
pub async fn retry(mut attempt: impl AsyncFnMut() -> Attempt) -> bool {
    for wait in WAITS.map(Some).into_iter().chain([None]) {
        if attempt().await == Attempt::Over {
            return true;
        }
        if let Some(wait) = wait {
            sleep(wait + spread(wait)).await;
        }
    }
    false
}

/// Up to a twentieth of `wait`, so that what failed together does not come back together.
fn spread(wait: Duration) -> Duration {
    let chance = RandomState::new().hash_one(()) % 1000;
    wait / 20 * u32::try_from(chance).unwrap_or_default() / 1000
}

/// The requests that may be under way at once, in all and to one host: a slow receiver
/// holds up its own webhooks and nobody else's.
#[derive(Debug)]
pub struct Lanes {
    all: Arc<Semaphore>,
    hosts: Mutex<HashMap<String, Weak<Semaphore>>>,
}

impl Lanes {
    const ALL: usize = 64;
    const HOST: usize = 8;

    /// Waits for a place. It is given up when what this returns is dropped.
    pub async fn enter(&self, host: &str) -> impl Send + use<> {
        let own = self.host(host);
        let place = place(&own).await;
        // Last, so that nobody waits for a host while holding a place all could use.
        (place, self::place(&self.all).await, own)
    }

    fn host(&self, host: &str) -> Arc<Semaphore> {
        let mut hosts = self.hosts.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(own) = hosts.get(host).and_then(Weak::upgrade) {
            return own;
        }
        hosts.retain(|_, own| own.strong_count() > 0);
        let own = Arc::new(Semaphore::new(Self::HOST));
        hosts.insert(host.to_owned(), Arc::downgrade(&own));
        drop(hosts);
        own
    }
}

impl Default for Lanes {
    fn default() -> Self {
        Self {
            all: Arc::new(Semaphore::new(Self::ALL)),
            hosts: Mutex::default(),
        }
    }
}

async fn place(lane: &Arc<Semaphore>) -> OwnedSemaphorePermit {
    let place = Arc::clone(lane).acquire_owned().await;
    place.expect("no lane is ever closed")
}

/// Counts what each name did in the last minute.
#[derive(Debug, Default)]
pub struct Quota(Mutex<HashMap<String, (Instant, u32)>>);

impl Quota {
    const MINUTE: Duration = Duration::from_secs(60);

    /// Whether `name` may do it once more, `limit` times a minute at most.
    pub fn take(&self, name: &str, limit: u32) -> bool {
        let now = Instant::now();
        let mut counts = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        counts.retain(|_, (since, _)| now.duration_since(*since) < Self::MINUTE);
        let (_, count) = counts.entry(name.to_owned()).or_insert((now, 0));
        *count += 1;
        *count <= limit
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A paused clock moves on by what the attempts wait.
    #[tokio::test(start_paused = true)]
    async fn a_webhook_is_tried_five_times_within_15_minutes() {
        let start = Instant::now();
        let mut at = Vec::new();
        let arrived = retry(async || {
            at.push(start.elapsed().as_secs());
            sleep(Duration::from_secs(10)).await;
            Attempt::Again
        })
        .await;
        assert!(!arrived);
        assert_eq!(at.len(), 5, "{at:?}");
        assert!(start.elapsed() < Duration::from_secs(15 * 60), "{at:?}");
        for (at, least) in at.iter().zip([0, 15, 55, 185, 795]) {
            assert!((least..least + 45).contains(at), "{at} after {least}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn nothing_is_tried_again_once_it_is_over() {
        let mut attempts = 0;
        let arrived = retry(async || {
            attempts += 1;
            if attempts == 3 {
                Attempt::Over
            } else {
                Attempt::Again
            }
        })
        .await;
        assert!(arrived);
        assert_eq!(attempts, 3);
    }

    /// The ninth request to a slow host waits; one to another host does not.
    #[tokio::test(start_paused = true)]
    async fn a_slow_host_holds_up_itself_alone() {
        let lanes = Lanes::default();
        let mut slow = Vec::new();
        for _ in 0..Lanes::HOST {
            slow.push(lanes.enter("slow.example").await);
        }
        let soon = Duration::from_secs(1);
        let ninth = tokio::time::timeout(soon, lanes.enter("slow.example")).await;
        assert!(ninth.is_err());
        let other = tokio::time::timeout(soon, lanes.enter("other.example")).await;
        assert!(other.is_ok());
        drop(slow.pop());
        let ninth = tokio::time::timeout(soon, lanes.enter("slow.example")).await;
        assert!(ninth.is_ok());
    }

    /// Hosts nobody sends to any more are forgotten.
    #[tokio::test]
    async fn a_lane_ends_with_its_last_request() {
        let lanes = Lanes::default();
        for host in ["a.example", "b.example", "c.example"] {
            drop(lanes.enter(host).await);
        }
        assert_eq!(lanes.hosts.lock().unwrap().len(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_quota_is_for_a_minute_and_a_name() {
        let quota = Quota::default();
        assert!(quota.take("a", 2) && quota.take("a", 2));
        assert!(!quota.take("a", 2));
        assert!(quota.take("b", 2));
        tokio::time::advance(Quota::MINUTE).await;
        assert!(quota.take("a", 2));
        assert_eq!(quota.0.lock().unwrap().len(), 1);
    }
}

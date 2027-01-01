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
pub const WAITS: [Duration; 4] = [
    Duration::from_secs(5),
    Duration::from_secs(30),
    Duration::from_secs(120),
    Duration::from_secs(600),
];

/// The attempts a webhook has left.
pub struct Attempts(std::array::IntoIter<Duration, 4>);

impl Attempts {
    pub fn new(waits: [Duration; 4]) -> Self {
        Self(waits.into_iter())
    }

    /// Waits for the next one; `false` when there is none.
    pub async fn again(&mut self) -> bool {
        let Some(wait) = self.0.next() else {
            return false;
        };
        sleep(wait + spread(wait)).await;
        true
    }
}

/// Up to a twentieth of `wait`, so that what failed together does not come back together.
fn spread(wait: Duration) -> Duration {
    let chance = RandomState::new().hash_one(()) % 1000;
    wait / 20 * u32::try_from(chance).unwrap_or_default() / 1000
}

/// Who may go on, and who has to wait for others.
#[derive(Debug)]
pub struct Lanes {
    /// The requests under way.
    all: Arc<Semaphore>,
    /// Those to one host: a slow receiver holds up its own webhooks and nobody else's.
    sending: Named,
    /// The webhooks of one host in memory, those that wait for their next attempt too.
    waiting: Named,
    /// The changes to the subscriptions of one principal.
    turns: Named,
}

impl Lanes {
    /// Waits until a request to `host` may be sent. Its place is given up when what this
    /// returns is dropped.
    pub async fn enter(&self, host: &str) -> impl Send + use<> {
        let own = place(self.sending.get(host)).await;
        // Last, so that nobody waits for a host while holding a place all could use.
        (own, place(Arc::clone(&self.all)).await)
    }

    /// A place in memory for a webhook to `host`; `None` when it has too many there.
    pub fn join(&self, host: &str) -> Option<OwnedSemaphorePermit> {
        self.waiting.get(host).try_acquire_owned().ok()
    }

    /// Waits until nobody else changes the subscriptions of `principal`.
    pub async fn turn(&self, principal: &str) -> OwnedSemaphorePermit {
        place(self.turns.get(principal)).await
    }
}

impl Default for Lanes {
    fn default() -> Self {
        Self {
            all: Arc::new(Semaphore::new(64)),
            sending: Named::new(8),
            waiting: Named::new(1000),
            turns: Named::new(1),
        }
    }
}

/// So many places for each name, which is forgotten when nobody has one.
#[derive(Debug)]
struct Named {
    places: usize,
    lanes: Mutex<HashMap<String, Weak<Semaphore>>>,
}

impl Named {
    fn new(places: usize) -> Self {
        Self {
            places,
            lanes: Mutex::default(),
        }
    }

    fn get(&self, name: &str) -> Arc<Semaphore> {
        let mut lanes = self.lanes.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(lane) = lanes.get(name).and_then(Weak::upgrade) {
            return lane;
        }
        lanes.retain(|_, lane| lane.strong_count() > 0);
        let lane = Arc::new(Semaphore::new(self.places));
        lanes.insert(name.to_owned(), Arc::downgrade(&lane));
        drop(lanes);
        lane
    }
}

async fn place(lane: Arc<Semaphore>) -> OwnedSemaphorePermit {
    let place = lane.acquire_owned().await;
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
        let mut attempts = Attempts::new(WAITS);
        loop {
            at.push(start.elapsed().as_secs());
            sleep(Duration::from_secs(10)).await;
            if !attempts.again().await {
                break;
            }
        }
        assert_eq!(at.len(), 5, "{at:?}");
        assert!(start.elapsed() < Duration::from_secs(15 * 60), "{at:?}");
        for (at, least) in at.iter().zip([0, 15, 55, 185, 795]) {
            assert!((least..least + 45).contains(at), "{at} after {least}");
        }
    }

    /// The ninth request to a slow host waits; one to another host does not.
    #[tokio::test(start_paused = true)]
    async fn a_slow_host_holds_up_itself_alone() {
        let lanes = Lanes::default();
        let mut slow = Vec::new();
        for _ in 0..8 {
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

    #[tokio::test]
    async fn a_host_has_so_many_webhooks_in_memory() {
        let lanes = Lanes::default();
        let mut waiting: Vec<_> = (0..1000).map(|_| lanes.join("down.example")).collect();
        assert!(waiting.iter().all(Option::is_some));
        assert!(lanes.join("down.example").is_none());
        assert!(lanes.join("other.example").is_some());
        drop(waiting.pop());
        assert!(lanes.join("down.example").is_some());
    }

    /// Names nobody uses any more are forgotten.
    #[tokio::test]
    async fn a_lane_ends_with_its_last_place() {
        let lanes = Lanes::default();
        for name in ["a", "b", "c"] {
            drop(lanes.turn(name).await);
        }
        assert_eq!(lanes.turns.lanes.lock().unwrap().len(), 1);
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

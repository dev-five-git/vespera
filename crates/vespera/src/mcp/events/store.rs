//! The subscriptions, and where an app keeps them.

use std::{
    collections::HashMap,
    convert::Infallible,
    fmt::{self, Display},
    future::ready,
    pin::Pin,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::sign::Secret;

/// How long webhooks are signed with the secret a client has replaced as well: one that
/// is under way, or that a receiver reads before it knows the new secret, is still good.
const GRACE: Duration = Duration::from_secs(5 * 60);

/// What one client asked to be told of, and where.
///
/// Store it whole: its JSON is made to be read back by later versions. That JSON has the
/// **signing secret** in it, so keep it like a password you have to be able to read (its
/// `Debug` does not show the secret).
#[derive(Clone, Debug, Deserialize, Serialize)]
#[non_exhaustive]
pub struct Subscription {
    /// The same for the same principal, URL, event and arguments.
    pub id: String,
    /// Whose it is, see [`Principal`](super::Principal).
    pub principal: String,
    /// The [`Event::NAME`](super::Event::NAME).
    pub event: String,
    /// The [`Event::Arguments`](super::Event::Arguments), as the client wrote them.
    pub arguments: Map<String, Value>,
    pub url: String,
    /// Nothing is sent from then on, unless the client renews it.
    pub expires_at: DateTime<Utc>,
    pub(super) secret: Secret,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) previous: Option<Previous>,
}

/// A secret the client has replaced.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Previous {
    secret: Secret,
    until: DateTime<Utc>,
}

impl Subscription {
    pub(super) fn is_live(&self, now: DateTime<Utc>) -> bool {
        self.expires_at > now
    }

    /// What its webhooks are signed with.
    pub(super) fn secrets(&self, now: DateTime<Utc>) -> impl Iterator<Item = &Secret> {
        let previous = self.previous.as_ref();
        let previous = previous.filter(|previous| previous.until > now);
        std::iter::once(&self.secret).chain(previous.map(|previous| &previous.secret))
    }

    /// Takes the place of `old`, the same subscription until now.
    pub(super) fn renew(&mut self, old: &Self, now: DateTime<Utc>) {
        self.previous = if old.secret == self.secret {
            old.previous.clone()
        } else {
            Some(Previous {
                secret: old.secret.clone(),
                until: now + GRACE,
            })
        };
    }
}

/// Where an app keeps its subscriptions: a table with the columns `id` (the key),
/// `principal`, `expires_at` and `subscription` (the JSON of the [`Subscription`]) is
/// enough.
///
/// The methods may be written as `async fn`. With several servers they have to share the
/// store: each sends what happened in its own requests to the subscriptions of all.
pub trait Store: Send + Sync + 'static {
    /// Why it cannot be read or written. Written to the log, and not shown to a client.
    type Error: Display + Send;

    /// Adds `subscription`, or replaces the one of its `id`.
    fn put(
        &self,
        subscription: Subscription,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;

    /// Removes the subscription `id` of `principal`; `false` when there is none.
    fn remove(
        &self,
        principal: &str,
        id: &str,
    ) -> impl Future<Output = Result<bool, Self::Error>> + Send;

    /// All subscriptions of `principal`. An expired one may be among them or not. Leave out
    /// those of a principal that may no longer be told anything, and nothing is sent.
    fn of(
        &self,
        principal: &str,
    ) -> impl Future<Output = Result<Vec<Subscription>, Self::Error>> + Send;
}

/// Keeps the subscriptions in memory, for tests and for an app that runs once and may
/// forget them: after a restart nothing is sent until the clients renew (an hour, unless
/// they ask for another time).
#[derive(Clone, Debug, Default)]
pub struct MemoryStore(Arc<Mutex<HashMap<String, Vec<Subscription>>>>);

impl MemoryStore {
    fn all(&self) -> MutexGuard<'_, HashMap<String, Vec<Subscription>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Store for MemoryStore {
    type Error = Infallible;

    fn put(
        &self,
        subscription: Subscription,
    ) -> impl Future<Output = Result<(), Infallible>> + Send {
        let mut all = self.all();
        let own = all.entry(subscription.principal.clone()).or_default();
        own.retain(|other| other.id != subscription.id);
        own.push(subscription);
        drop(all);
        ready(Ok(()))
    }

    fn remove(
        &self,
        principal: &str,
        id: &str,
    ) -> impl Future<Output = Result<bool, Infallible>> + Send {
        let mut all = self.all();
        let own = all.entry(principal.to_owned()).or_default();
        let before = own.len();
        own.retain(|subscription| subscription.id != id);
        let removed = own.len() < before;
        if own.is_empty() {
            all.remove(principal);
        }
        drop(all);
        ready(Ok(removed))
    }

    fn of(
        &self,
        principal: &str,
    ) -> impl Future<Output = Result<Vec<Subscription>, Infallible>> + Send {
        ready(Ok(self.all().get(principal).cloned().unwrap_or_default()))
    }
}

/// What the [`Store`] of the app said when it failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoreError(String);

impl Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "the store of the subscriptions failed: {}", self.0)
    }
}

impl std::error::Error for StoreError {}

/// What a method of [`AnyStore`] returns.
type Answer<'a, T> = Pin<Box<dyn Future<Output = Result<T, StoreError>> + Send + 'a>>;

/// A [`Store`] whose type is forgotten.
pub trait AnyStore: Send + Sync {
    fn put(&self, subscription: Subscription) -> Answer<'_, ()>;
    fn remove<'a>(&'a self, principal: &'a str, id: &'a str) -> Answer<'a, bool>;
    fn of<'a>(&'a self, principal: &'a str) -> Answer<'a, Vec<Subscription>>;
}

impl<S: Store> AnyStore for S {
    fn put(&self, subscription: Subscription) -> Answer<'_, ()> {
        Box::pin(async move { told(Store::put(self, subscription).await) })
    }

    fn remove<'a>(&'a self, principal: &'a str, id: &'a str) -> Answer<'a, bool> {
        Box::pin(async move { told(Store::remove(self, principal, id).await) })
    }

    fn of<'a>(&'a self, principal: &'a str) -> Answer<'a, Vec<Subscription>> {
        Box::pin(async move { told(Store::of(self, principal).await) })
    }
}

fn told<T, E: Display>(result: Result<T, E>) -> Result<T, StoreError> {
    result.map_err(|error| StoreError(error.to_string()))
}

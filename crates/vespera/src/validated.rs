//! `Validated<T>` extractor — wraps any axum `FromRequest` extractor and
//! runs the inner type's [`garde::Validate`] impl before handing the
//! value to the handler.  See [`Validated`] for usage.

mod envelope;

use ::axum::{
    Json,
    extract::{FromRequest, FromRequestParts, Request},
    http::request::Parts,
    response::Response,
};
use ::garde::Validate;
use std::{
    marker::PhantomData,
    ops::{Deref, DerefMut},
    pin::Pin,
    task::{Context, Poll, ready},
};

pub use envelope::validation_error_body;
use envelope::{build_validation_response, rejection_response};

/// Extractor wrapper that validates the inner extractor's output via
/// [`garde::Validate`] before handing it to the handler.
///
/// `T` is `axum::Json<U>` / `axum::Form<U>` / `axum::extract::Query<U>` /
/// `axum::extract::Path<U>` where `U: serde::Deserialize +
/// garde::Validate<Context = ()>`.
///
/// # Declaring constraints with `#[schema(...)]` (recommended)
///
/// `#[derive(Schema)]` turns field-level `#[schema(...)]` constraints into
/// **both** OpenAPI keywords (`minLength`, `pattern`, `format`, `minimum`, …)
/// **and** a generated `garde::Validate` impl — no `garde` dependency is
/// needed in your own `Cargo.toml`:
///
/// ```no_run
/// use serde::Deserialize;
/// use vespera::{Schema, Validated, axum::Json};
///
/// #[derive(Deserialize, Schema)]
/// pub struct CreateUser {
///     #[schema(min_length = 3, max_length = 32, pattern = "^[a-z0-9_]+$")]
///     pub username: String,
///     #[schema(format = "email")]
///     pub email: String,
///     #[schema(minimum = 18, maximum = 120)]
///     pub age: u8,
/// }
///
/// pub async fn create(Validated(Json(req)): Validated<Json<CreateUser>>) -> &'static str {
///     // `req` has already passed validation.
///     let _ = req;
///     "ok"
/// }
/// ```
///
/// # Using `garde` directly
///
/// Alternatively derive `garde::Validate` yourself (add
/// `garde = { version = "0.23", features = ["derive"] }` plus any validator
/// features such as `email`).  Do **not** combine this with runtime
/// `#[schema(...)]` constraints on the same type — both would implement
/// `garde::Validate` (`E0119`):
///
/// ```no_run
/// use garde::Validate;
/// use serde::Deserialize;
/// use vespera::{Schema, Validated, axum::Json};
///
/// #[derive(Deserialize, Schema, Validate)]
/// pub struct CreateUser {
///     #[garde(length(min = 3, max = 32))]
///     pub username: String,
///     #[garde(email)]
///     pub email: String,
/// }
///
/// pub async fn create(Validated(Json(req)): Validated<Json<CreateUser>>) -> &'static str {
///     let _ = req;
///     "ok"
/// }
/// ```
///
/// # Rejections
///
/// A validation failure — and input that is well-formed but does not
/// deserialize into `U` (wrong type, missing field, unparsable path/query
/// value) — is rejected with `422 Unprocessable Entity` and the body
///
/// ```json
/// { "errors": [ { "message": "length is lower than 3", "path": "username" } ] }
/// ```
///
/// Other inner-extractor rejections (malformed JSON syntax `400`, missing or
/// wrong `Content-Type` `415`, body-limit errors, …) pass through unchanged.
///
/// # Non-finite floats
///
/// `Query` / `Form` / `Path` (and multipart text fields) parse an `f32` /
/// `f64` with [`str::parse`], which accepts `NaN`, `inf` and `-infinity`
/// (JSON has no such literals, so a `Json` body never spells them). A JSON
/// number beyond the range of the target type is not rejected by the default
/// build: an `f32` field given `1e39` deserializes to `f32::INFINITY` (serde
/// casts the `f64`), and the handler receives it. Only a
/// float field with a `#[schema(minimum = ..)]` / `#[schema(maximum = ..)]`
/// bound rejects a non-finite value (`"not a finite number"`, `422`); an
/// unbounded float field passes `NaN` / `±inf` to the handler although the
/// document says `type: number`. Give such a field a bound, or reject the
/// value yourself with `#[garde(custom(..))]` (e.g. a function returning an
/// error unless `value.is_finite()`).
#[derive(Debug, Clone, Copy)]
pub struct Validated<T>(pub T);

/// Helper trait that pulls the validatable payload out of common axum
/// extractors so `Validated<Json<U>>` can call `U::validate(&u, &())`.
pub trait ValidatePayload {
    /// The inner type that implements [`garde::Validate`].
    type Inner: Validate<Context = ()>;
    /// Borrow the inner value for validation.
    fn payload(&self) -> &Self::Inner;
}

/// Provide the context used by [`ValidatedWith`] from axum state.
///
/// The blanket `impl<C> ValidationContext<C> for C` covers the common case
/// where `Router::with_state(ctx)` stores the validation context directly. App
/// state structs can implement this trait to expose a borrowed context field
/// without cloning per request.
pub trait ValidationContext<C> {
    /// Borrow the context used by `garde::Validate::validate_with`.
    fn validation_context(&self) -> &C;
}

impl<C> ValidationContext<C> for C {
    fn validation_context(&self) -> &C {
        self
    }
}

/// Helper trait that pulls a context-aware validatable payload out of common
/// axum extractors.
pub trait ValidatePayloadWith<C> {
    /// The inner type that implements [`garde::Validate`] with context `C`.
    type Inner: Validate<Context = C>;
    /// Borrow the inner value for validation.
    fn payload(&self) -> &Self::Inner;
}

impl<U, C> ValidatePayloadWith<C> for Json<U>
where
    U: Validate<Context = C>,
{
    type Inner = U;
    fn payload(&self) -> &U {
        &self.0
    }
}

impl<U, C> ValidatePayloadWith<C> for ::axum::Form<U>
where
    U: Validate<Context = C>,
{
    type Inner = U;
    fn payload(&self) -> &U {
        &self.0
    }
}

impl<U, C> ValidatePayloadWith<C> for ::axum::extract::Query<U>
where
    U: Validate<Context = C>,
{
    type Inner = U;
    fn payload(&self) -> &U {
        &self.0
    }
}

impl<U, C> ValidatePayloadWith<C> for ::axum::extract::Path<U>
where
    U: Validate<Context = C>,
{
    type Inner = U;
    fn payload(&self) -> &U {
        &self.0
    }
}

#[cfg(feature = "multipart")]
impl<U, C> ValidatePayloadWith<C> for crate::multipart::TypedMultipart<U>
where
    U: Validate<Context = C>,
{
    type Inner = U;
    fn payload(&self) -> &U {
        &self.0
    }
}

#[cfg(feature = "multipart")]
impl<U, C, const MAX_TOTAL_BYTES: usize, const MAX_FIELDS: usize> ValidatePayloadWith<C>
    for crate::multipart::TypedMultipartWithLimits<U, MAX_TOTAL_BYTES, MAX_FIELDS>
where
    U: Validate<Context = C>,
{
    type Inner = U;
    fn payload(&self) -> &U {
        &self.0
    }
}

/// Context-aware validation extractor.
///
/// `Validated<T>` remains the zero-context fast path. Use
/// `ValidatedWith<C, T>` when the payload derives `garde::Validate` with
/// `#[garde(context(C))]`; the context is borrowed from axum state through
/// [`ValidationContext`].
pub struct ValidatedWith<C, T>(pub T, PhantomData<fn() -> C>);

// Written by hand, not derived: a derive would also demand `C: Clone`,
// `C: Copy` and `C: Debug`, but `C` only appears in `PhantomData<fn() -> C>`
// (which is all three for every `C`). A context type that holds a pool and
// implements none of them must not stop the wrapped payload from cloning.
impl<C, T: Clone> Clone for ValidatedWith<C, T> {
    fn clone(&self) -> Self {
        Self::new(self.0.clone())
    }
}

impl<C, T: Copy> Copy for ValidatedWith<C, T> {}

impl<C, T: std::fmt::Debug> std::fmt::Debug for ValidatedWith<C, T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("ValidatedWith").field(&self.0).finish()
    }
}

impl<C, T> ValidatedWith<C, T> {
    /// Wrap an already-extracted value. Mostly useful in tests.
    #[must_use]
    pub const fn new(value: T) -> Self {
        Self(value, PhantomData)
    }

    /// Consume the wrapper and return the extracted value.
    #[must_use]
    pub fn into_inner(self) -> T {
        self.0
    }

    /// Borrow the extracted value.
    #[must_use]
    pub const fn get(&self) -> &T {
        &self.0
    }

    /// Mutably borrow the extracted value.
    #[must_use]
    pub const fn get_mut(&mut self) -> &mut T {
        &mut self.0
    }
}

impl<C, T> Deref for ValidatedWith<C, T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<C, T> DerefMut for ValidatedWith<C, T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl<T> ValidatePayload for T
where
    T: ValidatePayloadWith<()>,
{
    type Inner = <T as ValidatePayloadWith<()>>::Inner;

    fn payload(&self) -> &Self::Inner {
        <Self as ValidatePayloadWith<()>>::payload(self)
    }
}

pin_project_lite::pin_project! {
    /// An extraction, then `check` on its outcome.
    ///
    /// An `async fn` would keep the request twice, as its own argument and in
    /// the future it awaits, and compile to twice the code, in every handler.
    /// This adds nothing to the extraction but what `check` captures.
    struct Checked<F, C> {
        #[pin]
        extraction: F,
        check: C,
    }
}

impl<F, C, O> Future for Checked<F, C>
where
    F: Future,
    C: Fn(F::Output) -> O,
{
    type Output = O;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<O> {
        let this = self.project();
        let outcome = ready!(this.extraction.poll(cx));
        Poll::Ready((this.check)(outcome))
    }
}

impl<S, T> FromRequest<S> for Validated<T>
where
    S: Send + Sync,
    T: FromRequest<S> + ValidatePayload + Send,
    T::Rejection: 'static,
{
    type Rejection = Response;

    fn from_request(
        req: Request,
        state: &S,
    ) -> impl Future<Output = Result<Self, Self::Rejection>> + Send {
        Checked {
            extraction: T::from_request(req, state),
            check: |outcome: Result<T, T::Rejection>| match outcome {
                Ok(value) => match value.payload().validate() {
                    Ok(()) => Ok(Self(value)),
                    Err(report) => Err(build_validation_response(&report)),
                },
                Err(rejection) => Err(rejection_response(rejection)),
            },
        }
    }
}

impl<S, T> FromRequestParts<S> for Validated<T>
where
    S: Send + Sync,
    T: FromRequestParts<S> + ValidatePayload + Send,
    T::Rejection: 'static,
{
    type Rejection = Response;

    fn from_request_parts(
        parts: &mut Parts,
        state: &S,
    ) -> impl Future<Output = Result<Self, Self::Rejection>> + Send {
        Checked {
            extraction: T::from_request_parts(parts, state),
            check: |outcome: Result<T, T::Rejection>| match outcome {
                Ok(value) => match value.payload().validate() {
                    Ok(()) => Ok(Self(value)),
                    Err(report) => Err(build_validation_response(&report)),
                },
                Err(rejection) => Err(rejection_response(rejection)),
            },
        }
    }
}

impl<S, C, T> FromRequest<S> for ValidatedWith<C, T>
where
    S: Send + Sync + ValidationContext<C>,
    C: Send + Sync + 'static,
    T: FromRequest<S> + ValidatePayloadWith<C> + Send,
    T::Rejection: 'static,
{
    type Rejection = Response;

    fn from_request(
        req: Request,
        state: &S,
    ) -> impl Future<Output = Result<Self, Self::Rejection>> + Send {
        Checked {
            extraction: T::from_request(req, state),
            check: |outcome: Result<T, T::Rejection>| match outcome {
                Ok(value) => match value.payload().validate_with(state.validation_context()) {
                    Ok(()) => Ok(Self::new(value)),
                    Err(report) => Err(build_validation_response(&report)),
                },
                Err(rejection) => Err(rejection_response(rejection)),
            },
        }
    }
}

impl<S, C, T> FromRequestParts<S> for ValidatedWith<C, T>
where
    S: Send + Sync + ValidationContext<C>,
    C: Send + Sync + 'static,
    T: FromRequestParts<S> + ValidatePayloadWith<C> + Send,
    T::Rejection: 'static,
{
    type Rejection = Response;

    fn from_request_parts(
        parts: &mut Parts,
        state: &S,
    ) -> impl Future<Output = Result<Self, Self::Rejection>> + Send {
        Checked {
            extraction: T::from_request_parts(parts, state),
            check: |outcome: Result<T, T::Rejection>| match outcome {
                Ok(value) => match value.payload().validate_with(state.validation_context()) {
                    Ok(()) => Ok(Self::new(value)),
                    Err(report) => Err(build_validation_response(&report)),
                },
                Err(rejection) => Err(rejection_response(rejection)),
            },
        }
    }
}

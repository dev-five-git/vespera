//! Runtime half of the router `vespera!` builds (private: only generated code
//! names it).
//!
//! `vespera!` expands to one [`Routes`](crate::__router::Routes) chain with a
//! call per route. What axum puts around a handler (`MethodRouter`, the
//! boxed service, its futures) is generic over the handler's type, so the
//! user's crate compiles all of it again for every route: some twenty
//! functions.
//!
//! A handler is therefore mounted behind a `dyn Fn` (`Erased`): axum's part
//! is compiled once per state type, and only the call of the handler per
//! route. A request takes the allocations it takes without that: axum clones
//! the boxed service of a route for each one, and the state is in it. The
//! exception is a router without state. There axum's service of a function
//! has no size and its clone no allocation, but a pointer to an erased handler
//! has one, so an optimised build mounts the function as it is:
//! `router.route(path, axum::routing::get(handler))`.

use std::pin::Pin;

use axum::{
    Router,
    extract::Request,
    handler::Handler,
    response::Response,
    routing::{MethodFilter, MethodRouter, on},
};

/// The routes of one `vespera!`, added a call at a time.
pub struct Routes<S>(Router<S>);

/// A [`Routes`] without a route.
#[must_use]
pub fn routes<S>() -> Routes<S>
where
    S: Clone + Send + Sync + 'static,
{
    Routes(Router::new())
}

/// One method of [`Routes`] per HTTP method `#[route]` accepts.
macro_rules! route_methods {
    ($($name:ident = $filter:ident),* $(,)?) => {
        impl<S> Routes<S>
        where
            S: Clone + Send + Sync + 'static,
        {
            $(
                #[doc = concat!("`router.route(path, axum::routing::", stringify!($name), "(handler))`.")]
                #[must_use]
                #[inline]
                #[track_caller]
                pub fn $name<H, T>(self, path: &str, handler: H) -> Self
                where
                    H: Handler<T, S, Future = Reply>,
                    T: 'static,
                {
                    Self(self.0.route(path, mounted(MethodFilter::$filter, handler)))
                }
            )*

            /// The router with every route added.
            #[must_use]
            pub fn into_router(self) -> Router<S> {
                self.0
            }
        }
    };
}

route_methods!(
    get = GET,
    post = POST,
    put = PUT,
    patch = PATCH,
    delete = DELETE,
    head = HEAD,
    options = OPTIONS,
    trace = TRACE,
);

#[cfg(feature = "mcp")]
impl<S> Routes<S>
where
    S: Clone + Send + Sync + 'static,
{
    /// Has the MCP tools of `tables` at hand for [`mcp`](fn@crate::mcp): those of the
    /// app and of each app merged into it.
    #[must_use]
    pub fn mcp(self, tables: &[&str]) -> Self {
        match crate::mcp::tools_route(tables) {
            Some(tools) => Self(self.0.route(crate::mcp::TOOLS_PATH, tools)),
            None => self,
        }
    }
}

/// What axum makes of a handler that is a function: its boxed future.
type Reply = Pin<Box<dyn Future<Output = Response> + Send>>;

/// `axum::routing::on(filter, handler)`, with as little of axum compiled for this one
/// handler as costs no request anything.
fn mounted<H, T, S>(filter: MethodFilter, handler: H) -> MethodRouter<S>
where
    H: Handler<T, S, Future = Reply>,
    T: 'static,
    S: Clone + Send + Sync + 'static,
{
    // The condition is a constant, so what is not taken is not compiled either.
    if const { cfg!(debug_assertions) || size_of::<S>() != 0 } {
        on(filter, Erased::new(handler))
    } else {
        on(filter, handler)
    }
}

/// A handler whose type is gone: one type for every route of a state.
#[derive(Clone)]
struct Erased<S: 'static>(&'static (dyn Fn(Request, S) -> Reply + Send + Sync));

impl<S: 'static> Erased<S> {
    /// The box is leaked, but it holds nothing: a function named by its path and a
    /// closure without captures (all that `vespera!` emits) have no size, and `Box`
    /// allocates only for a value that has one.
    fn new<H, T>(handler: H) -> Self
    where
        H: Handler<T, S, Future = Reply>,
        T: 'static,
    {
        Self(Box::leak(Box::new(move |request, state| {
            handler.clone().call(request, state)
        })))
    }
}

impl<S> Handler<(), S> for Erased<S>
where
    S: Clone + Send + Sync + 'static,
{
    type Future = Reply;

    fn call(self, request: Request, state: S) -> Reply {
        (self.0)(request, state)
    }
}

#[cfg(test)]
mod tests {
    use axum::{
        body::{Body, to_bytes},
        extract::{Path, State},
        http::{Method, StatusCode},
    };
    use rstest::rstest;
    use tower::ServiceExt;

    use super::*;

    async fn hello() -> &'static str {
        "hello"
    }

    async fn sum(State(base): State<u32>, Path(id): Path<u32>, body: String) -> String {
        format!("{} {body}", base + id)
    }

    async fn answer(app: Router, method: Method, uri: &str) -> (StatusCode, String) {
        let request = Request::builder()
            .method(method)
            .uri(uri)
            .body(Body::from("body"))
            .unwrap();
        let response = app.oneshot(request).await.unwrap();
        let status = response.status();
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (status, String::from_utf8(body.to_vec()).unwrap())
    }

    /// Each method of the builder serves its own HTTP method and no other
    /// (`GET` also answers `HEAD`, as `axum::routing::get` does).
    #[rstest]
    #[case::get(Method::GET, |routes: Routes<()>| routes.get("/x", hello))]
    #[case::post(Method::POST, |routes: Routes<()>| routes.post("/x", hello))]
    #[case::put(Method::PUT, |routes: Routes<()>| routes.put("/x", hello))]
    #[case::patch(Method::PATCH, |routes: Routes<()>| routes.patch("/x", hello))]
    #[case::delete(Method::DELETE, |routes: Routes<()>| routes.delete("/x", hello))]
    #[case::head(Method::HEAD, |routes: Routes<()>| routes.head("/x", hello))]
    #[case::options(Method::OPTIONS, |routes: Routes<()>| routes.options("/x", hello))]
    #[case::trace(Method::TRACE, |routes: Routes<()>| routes.trace("/x", hello))]
    #[tokio::test]
    async fn a_method_mounts_its_own_method(
        #[case] method: Method,
        #[case] mount: fn(Routes<()>) -> Routes<()>,
    ) {
        let app = mount(routes()).into_router();
        for tried in [
            Method::GET,
            Method::POST,
            Method::PUT,
            Method::PATCH,
            Method::DELETE,
            Method::HEAD,
            Method::OPTIONS,
            Method::TRACE,
        ] {
            let (status, body) = answer(app.clone(), tried.clone(), "/x").await;
            if tried == method {
                assert_eq!(status, StatusCode::OK, "{tried}");
                // axum answers `HEAD` without the body.
                let expected = if tried == Method::HEAD { "" } else { "hello" };
                assert_eq!(body, expected, "{tried}");
            } else if (&tried, &method) == (&Method::HEAD, &Method::GET) {
                assert_eq!((status, &*body), (StatusCode::OK, ""));
            } else {
                assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED, "{tried}");
            }
        }
    }

    /// The state type comes from the router's use, the extractors see the
    /// request, and two methods of one path share it.
    #[tokio::test]
    async fn handlers_get_the_state_and_the_request() {
        let app = routes()
            .post("/sum/{id}", sum)
            .get("/sum/{id}", |State(base): State<u32>| async move {
                base.to_string()
            })
            .into_router()
            .with_state(40);
        let posted = answer(app.clone(), Method::POST, "/sum/2").await;
        assert_eq!(posted, (StatusCode::OK, "42 body".to_owned()));
        let got = answer(app, Method::GET, "/sum/2").await;
        assert_eq!(got, (StatusCode::OK, "40".to_owned()));
    }
}

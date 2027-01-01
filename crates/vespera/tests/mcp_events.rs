//! `mcp_events!` in an app: the schemas of its list are those of the types, what is sent
//! has them, and the types are checked.
#![cfg(feature = "mcp-events")]

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use vespera::{
    Schema,
    mcp_events::{Event, EventTypes},
};

mod tasks {
    use super::{Deserialize, Schema, Serialize};

    #[derive(Clone, Copy, Deserialize, PartialEq, Eq, Schema, Serialize)]
    #[serde(rename_all = "snake_case")]
    pub enum State {
        InProgress,
        Done,
    }

    /// Somebody moved a task of yours.
    ///
    /// Ask `get_task` for the rest.
    #[derive(Schema, Serialize)]
    #[serde(rename_all = "camelCase")]
    pub struct TaskMoved {
        /// Such as `LAN-1`.
        pub key: String,
        pub state: State,
        pub due_on: Option<vespera::chrono::NaiveDate>,
    }

    #[derive(Deserialize, Schema)]
    #[serde(rename_all = "camelCase")]
    pub struct MovedTo {
        /// Only the tasks that are now in this state.
        pub new_state: Option<State>,
    }

    #[derive(Schema, Serialize)]
    pub struct Cleared {
        pub count: u32,
    }
}

use tasks::{Cleared, MovedTo, TaskMoved};

impl Event for TaskMoved {
    const NAME: &'static str = "task.moved";
    type Arguments = MovedTo;

    fn matches(&self, arguments: &MovedTo) -> bool {
        arguments.new_state.is_none_or(|state| state == self.state)
    }
}

impl Event for Cleared {
    const NAME: &'static str = "cleared";
    type Arguments = ();

    fn matches(&self, (): &()) -> bool {
        true
    }
}

fn types() -> EventTypes {
    vespera::mcp_events![TaskMoved(MovedTo), tasks::Cleared]
}

/// Debug builds alone can send to this machine, where the receiver is.
#[cfg(debug_assertions)]
#[tokio::test]
async fn an_app_tells_its_clients() {
    use tokio::sync::mpsc;
    use tower::ServiceExt as _;
    use vespera::{
        McpConfig,
        axum::{
            Json, Router,
            body::{Body, to_bytes},
            http::Request,
            routing::post,
        },
        mcp_events::{Events, MemoryStore, Occurrence, Principal, subscriber},
    };

    let (tell, mut got) = mpsc::unbounded_channel();
    let receive = async move |Json(body): Json<Value>| {
        tell.send(body.clone()).unwrap();
        Json(json!({ "challenge": body["challenge"] }))
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let receiver = Router::new().route("/", post(receive));
    tokio::spawn(async { vespera::axum::serve(listener, receiver).await });

    let tools = json!({
        "name": "Tasks", "version": "1", "instructions": null,
        "tools": [{
            "method": "GET", "path": "/", "query": [], "body": null,
            "tool": { "name": "home", "inputSchema": { "type": "object" } },
        }],
    });
    let app = vespera::__router::routes::<()>()
        .mcp(&[&tools.to_string()])
        .into_router()
        .merge(subscriber(async || Principal::new(7)));
    let events = Events::new(types(), MemoryStore::default()).allow_loopback();
    let app = vespera::mcp(app, McpConfig::new("/mcp").events(events.clone()));
    let ask = async |method: &str, params: Value| -> Value {
        let body = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
        let request = Request::post("/mcp")
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        serde_json::from_slice(&body).unwrap()
    };

    let list = ask("events/list", json!({})).await;
    insta::assert_snapshot!("events_list", format!("{:#}", list["result"]));

    let params = json!({
        "name": "task.moved",
        "arguments": { "newState": "done" },
        "delivery": {
            "mode": "webhook", "url": url, "secret": "whsec_MfKQ9r8GKYqrTwjUPD8ILPZIo2LaLaSw",
        },
    });
    let granted = ask("events/subscribe", params).await;
    assert!(granted["result"]["id"].is_string(), "{granted}");
    assert_eq!(got.recv().await.unwrap()["type"], "verification");
    for (id, state) in [("1", tasks::State::InProgress), ("2", tasks::State::Done)] {
        let event = TaskMoved {
            key: "LAN-1".to_owned(),
            state,
            due_on: None,
        };
        let at = vespera::chrono::DateTime::from_timestamp(0, 0).unwrap();
        events.emit(
            [7],
            Occurrence {
                id: id.to_owned(),
                at,
                event,
            },
        );
    }
    assert_eq!(
        got.recv().await.unwrap(),
        json!({
            "eventId": "2", "name": "task.moved", "timestamp": "1970-01-01T00:00:00.000Z",
            "data": { "key": "LAN-1", "state": "done", "dueOn": null }, "cursor": null,
        })
    );
}

#[test]
fn a_list_shows_its_names() {
    assert_eq!(
        format!("{:?}", types()),
        "EventTypes([task.moved, cleared])"
    );
}

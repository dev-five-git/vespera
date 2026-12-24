use vespera::axum::Json;

use crate::models::queue::Model;
use crate::models::worker::Model as Worker;

#[vespera::route(get)]
pub async fn queue() -> Json<Model> {
    Json(Model { waiting: 0 })
}

#[vespera::route(get, path = "/worker")]
pub async fn worker() -> Json<Worker> {
    Json(Worker { busy: false })
}

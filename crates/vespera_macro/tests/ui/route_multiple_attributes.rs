use vespera_macro::route;

#[route(get, path = "/first")]
#[route(post, path = "/second")]
pub async fn two_routes() {}

fn main() {}

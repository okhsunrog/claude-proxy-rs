//! Serves the spike pages on their own, with synthetic data and no database.
//!
//! ```sh
//! cargo run -p ui-next-bundle
//! cargo run -p ui-next --example demo
//! ```

use std::{env, sync::Arc};

use ui_next::data::DemoUsage;

#[tokio::main]
async fn main() {
    let port: u16 = env::var("PORT")
        .ok()
        .and_then(|port| port.parse().ok())
        .unwrap_or(4010);

    let app = ui_next::pages(Arc::new(DemoUsage::default())).merge(ui_next::assets());
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
        .await
        .expect("demo port must be free");

    println!("Listening on http://127.0.0.1:{port}/admin/next/usage");
    axum::serve(listener, app).await.expect("server must run");
}

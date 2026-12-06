//! Checks that pages rendered by Topcoat only link to files memory-serve serves.
//!
//! These tests need the asset bundle: run `cargo run -p ui-next-bundle` first.

use std::{collections::BTreeSet, sync::Arc};

use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode, header},
};
use http_body_util::BodyExt;
use tower::ServiceExt;
use ui_next::{ASSETS_PATH, data::DemoUsage};

const USAGE_PAGE: &str = "/admin/next/usage";

fn app() -> Router {
    ui_next::pages(Arc::new(DemoUsage::default())).merge(ui_next::assets())
}

struct Fetched {
    status: StatusCode,
    content_type: String,
    cache_control: String,
    body: Vec<u8>,
}

impl Fetched {
    fn text(&self) -> &str {
        std::str::from_utf8(&self.body).expect("response body must be UTF-8")
    }
}

async fn get(app: &Router, path: &str) -> Fetched {
    let response = app
        .clone()
        .oneshot(Request::get(path).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let header = |name| {
        response
            .headers()
            .get(name)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_owned()
    };
    Fetched {
        status: response.status(),
        content_type: header(header::CONTENT_TYPE),
        cache_control: header(header::CACHE_CONTROL),
        body: response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    }
}

/// Finds the site-relative URLs under `prefix` in HTML or CSS.
fn urls_under(text: &str, prefix: &str) -> BTreeSet<String> {
    text.match_indices(prefix)
        .map(|(start, _)| {
            let rest = &text[start..];
            let end = rest.find(['"', '\'', ')', ' ', '>']).unwrap_or(rest.len());
            rest[..end].to_owned()
        })
        .collect()
}

#[tokio::test]
async fn every_linked_file_is_served() {
    let app = app();
    let page = get(&app, USAGE_PAGE).await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(
        page.content_type.starts_with("text/html"),
        "{}",
        page.content_type
    );

    // The font stylesheet is a Topcoat route; it links the font files in turn.
    let mut assets = urls_under(page.text(), ASSETS_PATH);
    let font_stylesheets = urls_under(page.text(), "/_topcoat/fonts");
    assert_eq!(font_stylesheets.len(), 1, "{font_stylesheets:?}");
    for url in &font_stylesheets {
        let stylesheet = get(&app, url).await;
        assert_eq!(stylesheet.status, StatusCode::OK, "{url}");
        assert!(stylesheet.content_type.starts_with("text/css"), "{url}");
        assets.extend(urls_under(stylesheet.text(), ASSETS_PATH));
    }

    // The stylesheet, the Topcoat runtime, Chart.js, the chart element, and three font weights.
    assert_eq!(assets.len(), 7, "{assets:?}");
    for url in &assets {
        let file = get(&app, url).await;
        assert_eq!(file.status, StatusCode::OK, "{url}");
        assert!(!file.body.is_empty(), "{url}");
        let expected = match url.rsplit('.').next() {
            Some("css") => "text/css",
            Some("js") => "text/javascript",
            Some("woff2") => "font/woff2",
            other => panic!("unexpected file type {other:?} for {url}"),
        };
        assert!(
            file.content_type.starts_with(expected),
            "{url}: {}",
            file.content_type
        );
        assert!(
            file.cache_control.contains("immutable"),
            "{url}: {}",
            file.cache_control
        );
    }
}

#[tokio::test]
async fn page_carries_both_chart_variants() {
    let page = get(&app(), USAGE_PAGE).await;
    let html = page.text();

    // Rendered on the server: curves, and a time the browser can localize.
    assert!(html.contains("<path d=\"M0.0,"), "no SVG chart in the page");
    assert!(
        html.contains(
            "<local-time datetime=\"1796558400000\" format=\"time\">12:00 UTC</local-time>"
        )
    );
    // Drawn in the browser: the data travels as an attribute.
    assert!(
        html.contains("<usage-chart"),
        "no Chart.js element in the page"
    );
    assert!(html.contains("points=\"[{&quot;timestamp&quot;:1796472000000,"));
}

#[tokio::test]
async fn pages_coexist_with_the_nested_admin_router() {
    // The proxy nests its admin API and the current SPA, with its catch-all
    // fallback, under `/admin`.
    let admin = Router::new().fallback(|| async { "current admin UI" });
    let app = Router::new().nest("/admin", admin).merge(app());

    let spa = get(&app, "/admin/keys").await;
    assert_eq!(spa.text(), "current admin UI");

    let page = get(&app, USAGE_PAGE).await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(page.text().contains("Usage history"));

    let missing = get(&app, "/admin/next/nowhere").await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
    assert_ne!(missing.text(), "current admin UI");
}

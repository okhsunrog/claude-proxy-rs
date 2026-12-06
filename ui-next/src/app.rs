//! The Topcoat application: its router, document layout, and pages.

use std::sync::Arc;

use topcoat::{
    Result,
    asset::{Asset, AssetConfig, Manifest, RouterBuilderAssetExt, asset},
    context::{Cx, context},
    font::{Font, RouterBuilderFontExt, fontsource::fontsource_font},
    router::{Router, Slot, layout, page},
    runtime::{Event, RuntimeLayer, signal},
    view::{View, attributes, component, view},
};

use crate::{
    chart::{Series, TimeFormat, line_chart},
    components::{
        alert::{AlertVariant, alert, alert_description, alert_title},
        badge::{BadgeVariant, badge},
        button::{ButtonSize, ButtonVariant, button},
        card::{card, card_content, card_description, card_header, card_title},
    },
    data::{Period, UsagePoint, UsageSource},
    format,
};

/// URL prefix of the bundled files. Topcoat only writes these URLs; the files
/// themselves are served by [`crate::assets`].
pub const ASSETS_PATH: &str = "/admin/next/_assets";

/// The bundle manifest, mapping each asset declaration to its file name.
const MANIFEST: &str = include_str!(env!("UI_NEXT_MANIFEST"));

const STYLESHEET: Asset = asset!("generated/tailwind.css");
const CHART_JS: Asset = asset!(
    "https://cdn.jsdelivr.net/npm/chart.js@4.6.1/dist/chart.umd.min.js",
    rename: "chart",
    checksum: "sha256:87364cc2b2a76a6684929e7d6b80b18a897794db38400caff1fcf1791c6925d2",
);
const USAGE_CHART_JS: Asset = asset!("assets/usage-chart.js");
const GEIST: Font = fontsource_font!(GEIST, weight: [400, 500, 600], style: Normal, host: Asset);

// The series colors of the current admin UI.
const GREEN: &str = "#22c55e";
const BLUE: &str = "#3b82f6";
const AMBER: &str = "#f59e0b";
const VIOLET: &str = "#8b5cf6";

/// The usage source, as stored in the router's context.
struct Usage(Arc<dyn UsageSource>);

/// Builds the Topcoat router for the pages under `/admin/next`.
///
/// Handlers are registered by name rather than discovered at link time, so a
/// binary that links this crate always contains all of them.
///
/// # Panics
///
/// Panics if the manifest embedded at build time is not a valid bundle manifest.
pub fn router(source: Arc<dyn UsageSource>) -> Router {
    let manifest = Manifest::parse(MANIFEST).expect("embedded asset manifest must be valid");
    Router::builder()
        .layout(document)
        .page(usage)
        .font(GEIST)
        .with(Usage(source))
        .assets(AssetConfig::hosted_at(ASSETS_PATH, manifest))
        .layer(RuntimeLayer::new())
        .build()
}

#[layout("/admin/next")]
async fn document(cx: &Cx, slot: Slot<'_>) -> Result<impl View> {
    // Lives in the browser only: toggling it does not ask the server for anything.
    let dark = signal(cx, || false);

    Ok(view! {
        <!DOCTYPE html>
        <html lang="en" :class=$(if dark.get() { "dark" } else { "" })>
            <head>
                <meta charset="utf-8">
                <meta name="viewport" content="width=device-width, initial-scale=1">
                <title>"Claude Proxy"</title>
                topcoat::font::link(font: GEIST)
                <link rel="stylesheet" href=(STYLESHEET)>
                topcoat::runtime::script()
                <script src=(CHART_JS) defer=""></script>
                <script src=(USAGE_CHART_JS) defer=""></script>
            </head>
            <body>
                <header class="border-b border-border">
                    <div class="mx-auto flex max-w-6xl items-center gap-3 px-6 py-3">
                        <span class="font-semibold">"Claude Proxy"</span>
                        badge(variant: BadgeVariant::Outline, "Topcoat spike")
                        button(
                            variant: ButtonVariant::Ghost,
                            size: ButtonSize::Sm,
                            attrs: attributes! {
                                class="ml-auto"
                                type="button"
                                @click=$(|_e: Event| dark.toggle())
                            },
                            $(if dark.get() { "Light theme" } else { "Dark theme" })
                        )
                    </div>
                </header>
                <main class="mx-auto max-w-6xl px-6 py-6">(slot)</main>
            </body>
        </html>
    })
}

#[page("/admin/next/usage")]
async fn usage(cx: &Cx) -> Result<impl View> {
    let period_label = signal(cx, || Period::Day.label().to_owned());
    // Reading the signal here makes the server render the page again whenever
    // the browser changes it. The value comes from the browser, so it is parsed
    // rather than trusted.
    let period = Period::parse(&period_label.get());
    let loaded = context::<Usage>(cx).0.timeseries(period).await;

    Ok(view! {
        <div class="flex flex-col gap-6">
            <div class="flex items-center gap-2">
                <h1 class="text-xl font-semibold tracking-tight">"Usage history"</h1>
                <div class="ml-auto flex gap-1">
                    #[key(option.label())]
                    for option in Period::ALL {
                        let label = option.label();
                        button(
                            variant: if option == period {
                                ButtonVariant::Primary
                            } else {
                                ButtonVariant::Outline
                            },
                            size: ButtonSize::Sm,
                            attrs: attributes! {
                                type="button"
                                @click=$(|_e: Event| period_label.set(label.to_owned()))
                            },
                            (label)
                        )
                    }
                </div>
            </div>
            match loaded {
                Ok(points) => usage_charts(points: points, period: period),
                Err(message) => alert(
                    variant: AlertVariant::Destructive,
                    alert_title("Usage history is unavailable")
                    alert_description((message))
                ),
            }
        </div>
    })
}

/// The same data drawn twice: on the server as SVG, and by Chart.js in the browser.
#[component]
async fn usage_charts(cx: &Cx, points: Vec<UsagePoint>, period: Period) -> Result<impl View> {
    let column = |value: fn(&UsagePoint) -> u64| -> Vec<f64> {
        points.iter().map(|point| value(point) as f64).collect()
    };
    let timestamps: Vec<u64> = points.iter().map(|point| point.timestamp).collect();
    let cost = [Series {
        label: "Cost",
        color: GREEN,
        values: points
            .iter()
            .map(|point| point.cost_microdollars as f64 / 1_000_000.0)
            .collect(),
    }];
    let tokens = [
        Series {
            label: "Input",
            color: BLUE,
            values: column(|point| point.input_tokens),
        },
        Series {
            label: "Output",
            color: GREEN,
            values: column(|point| point.output_tokens),
        },
        Series {
            label: "Cache Read",
            color: AMBER,
            values: column(|point| point.cache_read_tokens),
        },
        Series {
            label: "Cache Write",
            color: VIOLET,
            values: column(|point| point.cache_write_tokens),
        },
    ];

    let total_cost: u64 = points.iter().map(|point| point.cost_microdollars).sum();
    let total_tokens: u64 = points
        .iter()
        .map(|point| {
            point.input_tokens
                + point.output_tokens
                + point.cache_read_tokens
                + point.cache_write_tokens
        })
        .sum();

    let time_format = match period {
        Period::Day => TimeFormat::Time,
        Period::Week | Period::Month => TimeFormat::Date,
    };
    // Serializing plain numbers cannot fail; an empty list keeps the page up if it ever does.
    let points_json = serde_json::to_string(&points).unwrap_or_else(|_| "[]".to_owned());

    Ok(view! {
        <div class="grid gap-4 sm:grid-cols-2">
            card(
                card_header(
                    card_description("Total cost")
                    card_title((format!("${:.2}", total_cost as f64 / 1_000_000.0)))
                )
            )
            card(
                card_header(
                    card_description("Total tokens")
                    card_title((format::token_total(total_tokens)))
                )
            )
        </div>
        <div class="grid gap-6 lg:grid-cols-2">
            <section class="flex flex-col gap-4">
                <div>
                    <h2 class="font-medium">"Rendered on the server"</h2>
                    <p class="text-sm text-muted-foreground">
                        "SVG and CSS. No chart code runs in the browser."
                    </p>
                </div>
                card(
                    card_header(card_title("Cost over time"))
                    card_content(
                        line_chart(
                            timestamps: &timestamps,
                            series: &cost,
                            time_format: time_format,
                            format_value: format::dollars
                        )
                    )
                )
                card(
                    card_header(card_title("Tokens over time"))
                    card_content(
                        line_chart(
                            timestamps: &timestamps,
                            series: &tokens,
                            time_format: time_format,
                            format_value: format::token_count,
                            legend: true
                        )
                    )
                )
            </section>
            <section class="flex flex-col gap-4">
                <div>
                    <h2 class="font-medium">"Chart.js in a custom element"</h2>
                    <p class="text-sm text-muted-foreground">
                        "The server sends the data as an attribute; the browser draws it."
                    </p>
                </div>
                card(
                    card_header(card_title("Cost over time"))
                    card_content(
                        <usage-chart
                            class="block h-56"
                            kind="cost"
                            period=(period.label())
                            points=(&points_json)
                        ></usage-chart>
                    )
                )
                card(
                    card_header(card_title("Tokens over time"))
                    card_content(
                        <usage-chart
                            class="block h-64"
                            kind="tokens"
                            period=(period.label())
                            points=(&points_json)
                        ></usage-chart>
                    )
                )
            </section>
        </div>
    })
}

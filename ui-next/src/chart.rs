//! A line chart rendered on the server as SVG and HTML, with no client code.
//!
//! The plot is an SVG stretched to its container. Axis labels and tooltips are
//! HTML positioned over it, so text keeps its size at any width. Each bucket
//! has an invisible column whose tooltip is shown by CSS alone, on hover or,
//! on touch screens, on tap.

use std::fmt::Write as _;

use topcoat::{
    Result,
    context::Cx,
    view::{View, component, view},
};

use crate::format::utc_label;

/// One line of a chart. `values` has one entry per timestamp.
pub struct Series {
    pub label: &'static str,
    /// A CSS color, used for the line, its fill, and its legend marker.
    pub color: &'static str,
    pub values: Vec<f64>,
}

/// How a bucket's start is written on the time axis and in tooltips.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimeFormat {
    /// Hours and minutes, for buckets within a day.
    Time,
    /// Month and day.
    Date,
}

impl TimeFormat {
    /// The `format` attribute understood by the `<local-time>` element.
    pub fn attribute(self) -> &'static str {
        match self {
            TimeFormat::Time => "time",
            TimeFormat::Date => "date",
        }
    }
}

/// The plot's coordinate system. The SVG is stretched, so only the ratio
/// matters, and only for how round the curves look.
const WIDTH: f64 = 1000.0;
const HEIGHT: f64 = 300.0;
/// Curve smoothing, matching the `tension` of the Chart.js charts.
const TENSION: f64 = 0.3;
/// The most labels shown on the time axis.
const MAX_TIME_LABELS: usize = 6;

/// Draws `series` over `timestamps` as filled, smoothed lines.
///
/// Times are written in UTC and wrapped in `<local-time>`, which rewrites them
/// in the viewer's time zone once its script has loaded.
#[component]
pub async fn line_chart(
    cx: &Cx,
    timestamps: &[u64],
    series: &[Series],
    time_format: TimeFormat,
    format_value: fn(f64) -> String,
    #[default] legend: bool,
) -> Result<impl View> {
    let count = timestamps.len();
    let scale = Scale::new(
        series
            .iter()
            .flat_map(|series| series.values.iter().copied())
            .fold(0.0, f64::max),
    );
    // Horizontal position of bucket `index`, as a fraction of the plot width.
    let position = |index: usize| {
        if count > 1 {
            index as f64 / (count - 1) as f64
        } else {
            0.5
        }
    };

    let ticks: Vec<Tick> = scale
        .ticks()
        .map(|value| Tick {
            label: format_value(value),
            label_style: format!("bottom:{:.2}%", scale.fraction(value) * 100.0),
            y: format!("{:.1}", HEIGHT * (1.0 - scale.fraction(value))),
        })
        .collect();

    let lines: Vec<Line> = series
        .iter()
        .map(|series| {
            let points: Vec<(f64, f64)> = series
                .values
                .iter()
                .enumerate()
                .map(|(index, &value)| {
                    (
                        position(index) * WIDTH,
                        HEIGHT * (1.0 - scale.fraction(value)),
                    )
                })
                .collect();
            let stroke = smooth_path(&points);
            let area = match (points.first(), points.last()) {
                (Some(first), Some(last)) => {
                    format!(
                        "{stroke} L{:.1},{HEIGHT} L{:.1},{HEIGHT} Z",
                        last.0, first.0
                    )
                }
                _ => String::new(),
            };
            Line {
                color: series.color,
                stroke,
                area,
            }
        })
        .collect();

    let half_step = if count > 1 {
        0.5 / (count - 1) as f64
    } else {
        0.5
    };
    let columns: Vec<Column> = timestamps
        .iter()
        .enumerate()
        .map(|(index, &timestamp)| {
            let center = position(index);
            let left = (center - half_step).max(0.0);
            let width = (center + half_step).min(1.0) - left;
            // Where the bucket sits inside its own column. Edge columns are
            // cut in half, so it is not always the middle.
            let guide = (center - left) / width * 100.0;
            Column {
                style: format!("left:{:.3}%;width:{:.3}%", left * 100.0, width * 100.0),
                guide_style: format!("left:{guide:.2}%"),
                // Open towards the middle of the chart so the tooltip stays inside it.
                tooltip_style: if center < 0.5 {
                    format!("left:calc({guide:.2}% + 0.75rem)")
                } else {
                    format!("right:calc({:.2}% + 0.75rem)", 100.0 - guide)
                },
                timestamp: timestamp.to_string(),
                time: utc_label(timestamp, time_format),
                entries: series
                    .iter()
                    .map(|series| {
                        let value = series.values.get(index).copied().unwrap_or(0.0);
                        Entry {
                            label: series.label,
                            marker_style: format!("background:{}", series.color),
                            dot_style: format!(
                                "left:{guide:.2}%;bottom:{:.2}%;background:{}",
                                scale.fraction(value) * 100.0,
                                series.color
                            ),
                            value: format_value(value),
                        }
                    })
                    .collect(),
            }
        })
        .collect();

    let stride = count.saturating_sub(1).div_ceil(MAX_TIME_LABELS - 1).max(1);
    let time_labels: Vec<TimeLabel> = timestamps
        .iter()
        .enumerate()
        .step_by(stride)
        .map(|(index, &timestamp)| TimeLabel {
            style: format!("left:{:.2}%", position(index) * 100.0),
            timestamp: timestamp.to_string(),
            time: utc_label(timestamp, time_format),
        })
        .collect();

    let view_box = format!("0 0 {WIDTH} {HEIGHT}");
    let time_attribute = time_format.attribute();

    Ok(view! {
        <div class="flex flex-col gap-3">
            if legend {
                <div
                    class="flex flex-wrap justify-center gap-x-4 gap-y-1 text-xs text-muted-foreground"
                >
                    for series in series {
                        <span class="flex items-center gap-1.5">
                            <span
                                class="size-2 rounded-full"
                                style=(format!("background:{}", series.color))
                            ></span>
                            (series.label)
                        </span>
                    }
                </div>
            }
            <div class="grid grid-cols-[3rem_1fr] gap-x-2 gap-y-2">
                <div class="relative h-48 text-right text-xs text-muted-foreground">
                    for tick in &ticks {
                        <span
                            class="absolute right-0 translate-y-1/2"
                            style=(&tick.label_style)
                        >
                            (&tick.label)
                        </span>
                    }
                </div>
                <div class="relative h-48">
                    <svg
                        class="absolute inset-0 size-full overflow-visible"
                        viewBox=(&view_box)
                        preserveAspectRatio="none"
                        aria-hidden="true"
                    >
                        for tick in &ticks {
                            <line
                                class="text-border"
                                x1="0"
                                x2=(WIDTH.to_string())
                                y1=(&tick.y)
                                y2=(&tick.y)
                                stroke="currentColor"
                                vector-effect="non-scaling-stroke"
                            ></line>
                        }
                        for line in &lines {
                            <path d=(&line.area) fill=(line.color) fill-opacity="0.12"></path>
                            <path
                                d=(&line.stroke)
                                fill="none"
                                stroke=(line.color)
                                stroke-width="2"
                                stroke-linejoin="round"
                                vector-effect="non-scaling-stroke"
                            ></path>
                        }
                    </svg>
                    for column in columns {
                        // Focusable by pointer but not by Tab: a tap shows the
                        // tooltip on touch screens, where `:hover` never matches.
                        <div
                            class="group absolute inset-y-0 outline-none"
                            tabindex="-1"
                            style=(column.style)
                        >
                            <div
                                class="absolute inset-y-0 w-px bg-muted-foreground/40 opacity-0 group-hover:opacity-100 group-focus:opacity-100"
                                style=(column.guide_style)
                            ></div>
                            for entry in &column.entries {
                                <span
                                    class="absolute size-2 -translate-x-1/2 translate-y-1/2 rounded-full opacity-0 group-hover:opacity-100 group-focus:opacity-100"
                                    style=(&entry.dot_style)
                                ></span>
                            }
                            <div
                                class="pointer-events-none absolute top-2 z-10 hidden w-max rounded-md border border-border bg-popover px-2.5 py-1.5 text-xs text-popover-foreground shadow-sm group-hover:block group-focus:block"
                                style=(column.tooltip_style)
                            >
                                <div class="mb-1 font-medium">
                                    <local-time
                                        datetime=(column.timestamp)
                                        format=(time_attribute)
                                    >
                                        (column.time)
                                    </local-time>
                                </div>
                                for entry in &column.entries {
                                    <div class="flex items-center gap-1.5">
                                        <span
                                            class="size-2 rounded-full"
                                            style=(&entry.marker_style)
                                        ></span>
                                        <span class="text-muted-foreground">(entry.label)</span>
                                        <span class="ml-auto pl-3 font-medium tabular-nums">
                                            (&entry.value)
                                        </span>
                                    </div>
                                }
                            </div>
                        </div>
                    }
                </div>
                <div></div>
                <div class="relative h-4 text-xs text-muted-foreground">
                    for label in time_labels {
                        <span
                            class="absolute -translate-x-1/2 whitespace-nowrap"
                            style=(label.style)
                        >
                            <local-time
                                datetime=(label.timestamp)
                                format=(time_attribute)
                            >
                                (label.time)
                            </local-time>
                        </span>
                    }
                </div>
            </div>
        </div>
    })
}

struct Tick {
    label: String,
    label_style: String,
    y: String,
}

struct Line {
    color: &'static str,
    stroke: String,
    area: String,
}

struct Column {
    style: String,
    guide_style: String,
    tooltip_style: String,
    timestamp: String,
    time: String,
    entries: Vec<Entry>,
}

struct Entry {
    label: &'static str,
    marker_style: String,
    dot_style: String,
    value: String,
}

struct TimeLabel {
    style: String,
    timestamp: String,
    time: String,
}

/// A value axis from zero to a round number at or above the data's maximum.
#[derive(Debug, PartialEq)]
struct Scale {
    top: f64,
    step: f64,
}

impl Scale {
    /// The most intervals between ticks.
    const MAX_INTERVALS: f64 = 4.0;

    fn new(max: f64) -> Self {
        if max.is_nan() || max <= 0.0 {
            return Self {
                top: 1.0,
                step: 1.0,
            };
        }
        let rough = max / Self::MAX_INTERVALS;
        let magnitude = 10f64.powf(rough.log10().floor());
        let step = [1.0, 2.0, 2.5, 5.0, 10.0]
            .into_iter()
            .map(|multiple| multiple * magnitude)
            .find(|step| *step >= rough)
            .unwrap_or(10.0 * magnitude);
        Self {
            top: (max / step).ceil() * step,
            step,
        }
    }

    fn ticks(&self) -> impl Iterator<Item = f64> {
        let intervals = (self.top / self.step).round() as usize;
        (0..=intervals).map(|index| index as f64 * self.step)
    }

    /// Height of `value` on the axis, from `0.0` at the bottom to `1.0` at the top.
    fn fraction(&self, value: f64) -> f64 {
        (value / self.top).clamp(0.0, 1.0)
    }
}

/// Builds an SVG path through `points` with the curve Chart.js draws for a
/// given line tension, so both chart variants have the same shape.
fn smooth_path(points: &[(f64, f64)]) -> String {
    let mut path = String::new();
    let Some(&(start_x, start_y)) = points.first() else {
        return path;
    };
    let _ = write!(path, "M{start_x:.1},{start_y:.1}");

    let last = points.len() - 1;
    let controls: Vec<(Point, Point)> = (0..points.len())
        .map(|index| {
            control_points(
                points[index.saturating_sub(1)],
                points[index],
                points[(index + 1).min(last)],
            )
        })
        .collect();

    for (index, &(x, y)) in points.iter().enumerate().skip(1) {
        let (_, leaving) = controls[index - 1];
        let (entering, _) = controls[index];
        // Keep the curve from dipping below the axis or above the plot.
        let _ = write!(
            path,
            " C{:.1},{:.1} {:.1},{:.1} {x:.1},{y:.1}",
            leaving.0,
            leaving.1.clamp(0.0, HEIGHT),
            entering.0,
            entering.1.clamp(0.0, HEIGHT),
        );
    }
    path
}

type Point = (f64, f64);

/// The Bézier control points before and after `current`.
fn control_points(previous: Point, current: Point, next: Point) -> (Point, Point) {
    let before = distance(previous, current);
    let after = distance(current, next);
    let total = before + after;
    let (weight_before, weight_after) = if total > 0.0 {
        (TENSION * before / total, TENSION * after / total)
    } else {
        (0.0, 0.0)
    };
    let (dx, dy) = (next.0 - previous.0, next.1 - previous.1);
    (
        (
            current.0 - weight_before * dx,
            current.1 - weight_before * dy,
        ),
        (current.0 + weight_after * dx, current.1 + weight_after * dy),
    )
}

fn distance(a: Point, b: Point) -> f64 {
    (b.0 - a.0).hypot(b.1 - a.1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scale_ends_on_a_round_number_above_the_maximum() {
        assert_eq!(
            Scale::new(0.37),
            Scale {
                top: 0.4,
                step: 0.1
            }
        );
        assert_eq!(
            Scale::new(1_840_000.0),
            Scale {
                top: 2_000_000.0,
                step: 500_000.0
            }
        );
        assert_eq!(Scale::new(100.0).ticks().count(), 5);
    }

    #[test]
    fn empty_data_still_gets_an_axis() {
        let scale = Scale::new(0.0);
        assert_eq!(scale.ticks().collect::<Vec<_>>(), [0.0, 1.0]);
        assert_eq!(scale.fraction(0.0), 0.0);
    }

    #[test]
    fn path_passes_through_every_point() {
        let path = smooth_path(&[(0.0, 300.0), (500.0, 100.0), (1000.0, 250.0)]);
        assert!(path.starts_with("M0.0,300.0 C"), "{path}");
        assert!(path.contains(" 500.0,100.0 C"), "{path}");
        assert!(path.ends_with(" 1000.0,250.0"), "{path}");
    }

    #[test]
    fn curve_stays_inside_the_plot() {
        // A spike next to the baseline would overshoot below zero without clamping.
        let path = smooth_path(&[(0.0, 300.0), (100.0, 300.0), (200.0, 0.0), (300.0, 300.0)]);
        let ys = path
            .split([' ', 'C', 'M'])
            .filter_map(|pair| pair.split_once(','))
            .map(|(_, y)| y.parse::<f64>().unwrap());
        assert!(ys.clone().count() > 4);
        assert!(
            ys.into_iter().all(|y| (0.0..=HEIGHT).contains(&y)),
            "{path}"
        );
    }

    #[test]
    fn single_point_has_no_curve() {
        assert_eq!(smooth_path(&[(500.0, 120.0)]), "M500.0,120.0");
        assert_eq!(smooth_path(&[]), "");
    }
}

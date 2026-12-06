// Browser half of the usage page. Loaded after Chart.js; both are deferred.
//
// Both elements keep what they render in a shadow root. When a page renders
// again on the server, Topcoat patches the document in place: attributes
// change, the shadow root is left alone, and `attributeChangedCallback`
// brings the element up to date.

const TIME = { hour: "2-digit", minute: "2-digit" };
const DATE = { month: "short", day: "numeric" };

function formatTime(timestamp, format) {
  const date = new Date(timestamp);
  return format === "time"
    ? date.toLocaleTimeString([], TIME)
    : date.toLocaleDateString([], DATE);
}

// The number formats repeat `src/format.rs`.
function dollars(value) {
  if (value >= 1) return `$${value.toFixed(1)}`;
  if (value >= 0.01) return `$${value.toFixed(2)}`;
  return `$${value.toFixed(3)}`;
}

function tokenCount(value) {
  if (value >= 1_000_000) return `${(value / 1_000_000).toFixed(1)}M`;
  if (value >= 1_000) return `${(value / 1_000).toFixed(0)}K`;
  return value.toFixed(0);
}

// <local-time datetime="1796558400000" format="time|date">12:00 UTC</local-time>
//
// The server writes times in UTC because it does not know the viewer's time
// zone. This replaces the text with the viewer's local time.
class LocalTime extends HTMLElement {
  static observedAttributes = ["datetime", "format"];

  connectedCallback() {
    this.render();
  }

  attributeChangedCallback() {
    this.render();
  }

  render() {
    const timestamp = Number(this.getAttribute("datetime"));
    if (!this.isConnected || !Number.isFinite(timestamp)) return;
    const root = this.shadowRoot ?? this.attachShadow({ mode: "open" });
    root.textContent = formatTime(timestamp, this.getAttribute("format"));
  }
}

const KINDS = {
  cost: {
    format: dollars,
    legend: false,
    fill: "26",
    series: [{ key: "costMicrodollars", label: "Cost", color: "#22c55e", scale: 1e-6 }],
  },
  tokens: {
    format: tokenCount,
    legend: true,
    fill: "1a",
    series: [
      { key: "inputTokens", label: "Input", color: "#3b82f6", scale: 1 },
      { key: "outputTokens", label: "Output", color: "#22c55e", scale: 1 },
      { key: "cacheReadTokens", label: "Cache Read", color: "#f59e0b", scale: 1 },
      { key: "cacheWriteTokens", label: "Cache Write", color: "#8b5cf6", scale: 1 },
    ],
  },
};

// <usage-chart kind="cost|tokens" period="24h|7d|30d" points="[...]"></usage-chart>
//
// `points` is the JSON form of the server's `UsagePoint` list.
class UsageChart extends HTMLElement {
  static observedAttributes = ["kind", "period", "points"];

  #chart;
  #scheduled = false;
  // The page switches themes by toggling `dark` on <html>.
  #theme = new MutationObserver(() => this.#schedule());

  connectedCallback() {
    if (!this.shadowRoot) {
      this.attachShadow({ mode: "open" }).innerHTML =
        "<style>div{position:relative;height:100%}</style><div><canvas></canvas></div>";
    }
    this.#theme.observe(document.documentElement, { attributeFilter: ["class"] });
    this.#schedule();
  }

  disconnectedCallback() {
    this.#theme.disconnect();
    this.#chart?.destroy();
    this.#chart = undefined;
  }

  attributeChangedCallback() {
    this.#schedule();
  }

  // A re-render changes several attributes at once; draw once for all of them.
  #schedule() {
    if (this.#scheduled) return;
    this.#scheduled = true;
    queueMicrotask(() => {
      this.#scheduled = false;
      this.#draw();
    });
  }

  #draw() {
    const canvas = this.isConnected && this.shadowRoot?.querySelector("canvas");
    if (!canvas) return;
    const { data, options } = this.#config();
    if (this.#chart) {
      this.#chart.data = data;
      this.#chart.options = options;
      this.#chart.update();
    } else {
      this.#chart = new Chart(canvas, { type: "line", data, options });
    }
  }

  #config() {
    const kind = KINDS[this.getAttribute("kind")] ?? KINDS.cost;
    const timeFormat = this.getAttribute("period") === "24h" ? "time" : "date";
    let points = [];
    try {
      points = JSON.parse(this.getAttribute("points") ?? "[]");
    } catch {
      // Leave the chart empty rather than failing the page.
    }

    const dark = document.documentElement.classList.contains("dark");
    const text = dark ? "#9ca3af" : "#6b7280";
    const grid = dark ? "rgba(108, 119, 140, 0.25)" : "rgba(200, 200, 210, 0.3)";

    return {
      data: {
        labels: points.map((point) => formatTime(point.timestamp, timeFormat)),
        datasets: kind.series.map((series) => ({
          label: series.label,
          data: points.map((point) => point[series.key] * series.scale),
          borderColor: series.color,
          backgroundColor: series.color + kind.fill,
          fill: true,
        })),
      },
      options: {
        responsive: true,
        maintainAspectRatio: false,
        interaction: { intersect: false, mode: "index" },
        plugins: {
          legend: {
            display: kind.legend,
            labels: { color: text, usePointStyle: true, pointStyle: "circle" },
          },
          tooltip: {
            callbacks: {
              label: (item) => `${item.dataset.label}: ${kind.format(item.parsed.y ?? 0)}`,
            },
          },
        },
        scales: {
          x: { grid: { color: grid }, ticks: { color: text, maxTicksLimit: 6 } },
          y: {
            grid: { color: grid },
            ticks: {
              color: text,
              maxTicksLimit: 4,
              callback: (value) => kind.format(Number(value)),
            },
          },
        },
        elements: { point: { radius: 0, hoverRadius: 4 }, line: { tension: 0.3 } },
      },
    };
  }
}

customElements.define("local-time", LocalTime);
customElements.define("usage-chart", UsageChart);

# abonman

Client-side public transit router for Istanbul. It compiles official IBB GTFS schedules, OpenStreetMap walking paths, and IBB hourly traffic speeds into a compact binary graph, then runs multi-profile RAPTOR routing inside WebAssembly with a zero-dependency JS/TS Web Worker SDK.

Versions are tracked in `sdk/package.json` and `crates/*/Cargo.toml`.

## Prerequisites

- Rust with the `wasm32-unknown-unknown` target (`rustup target add wasm32-unknown-unknown`)
- `wasm-pack` (`cargo install wasm-pack`)
- Node.js 20+

## Build and Usage

### 1. Prepare raw data

Place the input files under `data/raw/` (gitignored):

- `data/raw/iett/` — IETT GTFS CSVs (`agency.csv`, `calendar.csv`, `routes.csv`, `stops.csv`, `trips.csv`, and unzipped `stop_times.txt`) from [data.ibb.gov.tr](https://data.ibb.gov.tr/dataset/iett-gtfs-verisi).
- `data/raw/pt/` — Public Transport GTFS CSVs (`agency.csv`, `calendar.csv`, `frequencies.csv`, `routes.csv`, `shapes.csv`, `stop_times.csv`, `stops.csv`, `trips.csv`) from [data.ibb.gov.tr](https://data.ibb.gov.tr/dataset/public-transport-gtfs-data).
- `data/raw/Istanbul.osm.pbf` — Istanbul OSM extract (for example, from [BBBike](https://download.bbbike.org/osm/bbbike/Istanbul/)).
- `data/raw/traffic_density.csv` *(optional)* — IBB Hourly Traffic Density CSV to scale peak bus travel times.

### 2. Compile the transit graph

```bash
cargo run --release -p etl
```

This writes `dist-data/graph.bin`, `dist-data/meta.json`, and `dist-data/shapes.bin`, then runs built-in Istanbul sanity routes.

### 3. Build the WebAssembly bundle

```bash
wasm-pack build crates/raptor-wasm --target web --out-dir ../../sdk/pkg --release
```

### 4. Run tests

```bash
cargo test
node sdk/test.mjs
```

### 5. Use the JS/TS SDK

Host `dist-data/graph.bin`, `dist-data/meta.json`, and `dist-data/shapes.bin` on any static host or Cloudflare R2 bucket.

> [!NOTE]
> Enable CORS for `GET` requests and the `Range` header so `getRouteGeoJSON` can fetch individual route shapes from `shapes.bin`.

```js
import { createRouter } from "./sdk/index.js";

const router = await createRouter({
  dataUrl: "https://example.com/istanbul",
});

const routes = await router.route({
  from: [40.9903, 29.0235], // [lat, lon]
  to: [41.0052, 28.9519],
  time: "08:30",            // optional, defaults to current local time
  day: "mon",               // optional: mon..sun, defaults to today
});

const geojson = await router.getRouteGeoJSON(routes[0], {
  from: [40.9903, 29.0235],
  to: [41.0052, 28.9519],
});

router.destroy();
```

## Configuration

- **`data/overrides.json`** — Sets per-line routing weight percentages under `line_weights_pct` (`100` is neutral, lower favors a line, higher penalizes it).
- **`createRouter({ dataUrl, wasmUrl })`** — `dataUrl` points to the directory serving `graph.bin`, `meta.json`, and `shapes.bin`. Pass `wasmUrl` if your bundler serves `raptor_wasm_bg.wasm` from a custom path.
- **Live traffic hook** — `WasmRouter::apply_traffic_delta(weights)` accepts a `Uint8Array` of per-pattern weight percentages to override weights in WASM memory at runtime.

## Project Layout

- `crates/graph-format/` — Shared little-endian binary reader and writer for `graph.bin`.
- `crates/raptor-wasm/` — Zero-allocation multi-profile RAPTOR engine (`fastest`, `comfort`, `min_transfers`), 2D spatial grid, and `wasm-bindgen` exports.
- `crates/etl/` — Local Rust CLI that merges IBB GTFS feeds, builds OSM street footpaths (`src/osm.rs`), and applies IBB peak traffic multipliers (`src/traffic.rs`).
- `data/overrides.json` — Manual line weight overrides.
- `sdk/` — Headless ESM JS/TS client (`index.js`, `worker.js`, `index.d.ts`) and Node smoke test (`test.mjs`).

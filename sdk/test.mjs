import assert from "node:assert/strict";
import fs from "node:fs";
import initWasm, { WasmRouter } from "./pkg/raptor_wasm.js";

const wasmBytes = fs.readFileSync(new URL("./pkg/raptor_wasm_bg.wasm", import.meta.url));
const graphBytes = fs.readFileSync(new URL("../dist-data/graph.bin", import.meta.url));
const meta = JSON.parse(fs.readFileSync(new URL("../dist-data/meta.json", import.meta.url), "utf8"));
const shapesBuf = fs.readFileSync(new URL("../dist-data/shapes.bin", import.meta.url));

await initWasm({ module_or_path: wasmBytes });
const t0 = performance.now();
const router = new WasmRouter(new Uint8Array(graphBytes));
const initMs = performance.now() - t0;

const q0 = performance.now();
const routes = JSON.parse(router.route(40.9903, 29.0235, 41.0052, 28.9519, 8 * 3600 + 30 * 60, 1));
const queryMs = performance.now() - q0;

assert.ok(routes.length >= 1, "expected at least 1 route");
const firstTransit = routes[0].legs.find((l) => l.type === "transit");
assert.ok(firstTransit, "expected a transit leg");
assert.ok(firstTransit.shapeLen >= 16, "expected valid shape range");

// Verify Range slice decoding on shapes.bin
const slice = shapesBuf.subarray(firstTransit.shapeOff, firstTransit.shapeOff + firstTransit.shapeLen);
const f32 = new Float32Array(slice.buffer, slice.byteOffset, slice.byteLength / 4);
assert.ok(f32[0] > 28 && f32[0] < 30 && f32[1] > 40 && f32[1] < 42, "valid Istanbul lon/lat");

// Verify direct walk on short 350m hop in Kadikoy
const shortRoutes = JSON.parse(router.route(40.9903, 29.0235, 40.9920, 29.0265, 8 * 3600 + 30 * 60, 1));
assert.equal(shortRoutes[0].legs[0].type, "direct_walk", "short hop should prefer direct walk");

console.log(`WASM init: ${initMs.toFixed(1)} ms | Kadikoy->Yenikapi (3 profiles): ${queryMs.toFixed(1)} ms`);
console.log("Route 0:", routes[0].tags, `${Math.round(routes[0].durationSec / 60)} min`, routes[0].legs.map((l) => l.type === "transit" ? meta.patterns[l.patternId][0] : l.type));
console.log("ALL SDK/WASM CHECKS PASSED");

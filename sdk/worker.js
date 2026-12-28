import initWasm, { WasmRouter } from "./pkg/raptor_wasm.js";

const MODE_NAMES = ["bus", "metrobus", "metro", "tram", "funicular", "marmaray", "ferry"];

let router = null;
let meta = null;

function fmtTime(sec) {
  const m = Math.floor(sec / 60) % 1440;
  return `${String(Math.floor(m / 60)).padStart(2, "0")}:${String(m % 60).padStart(2, "0")}`;
}

function enrichRoutes(rawRoutes) {
  return rawRoutes.map((r) => ({
    tags: r.tags,
    departureSec: r.departureSec,
    arrivalSec: r.arrivalSec,
    durationSec: r.durationSec,
    durationMin: Math.round(r.durationSec / 60),
    departureTime: fmtTime(r.departureSec),
    arrivalTime: fmtTime(r.arrivalSec),
    legs: r.legs.map((leg) => {
      if (leg.type === "transit") {
        const [line, headsign, modeId] = meta.patterns[leg.patternId] || ["?", "", leg.mode];
        const [fromName] = meta.stops[leg.boardStop] || ["?"];
        const [toName] = meta.stops[leg.alightStop] || ["?"];
        return {
          type: "transit",
          mode: MODE_NAMES[modeId] || "bus",
          line,
          headsign,
          patternId: leg.patternId,
          from: { stopId: leg.boardStop, name: fromName, coords: Array.from(router.stop_coords(leg.boardStop)) },
          to: { stopId: leg.alightStop, name: toName, coords: Array.from(router.stop_coords(leg.alightStop)) },
          departureSec: leg.depSec,
          arrivalSec: leg.arrSec,
          departureTime: fmtTime(leg.depSec),
          arrivalTime: fmtTime(leg.arrSec),
          durationMin: Math.round((leg.arrSec - leg.depSec) / 60),
          shapeRef: { offset: leg.shapeOff, length: leg.shapeLen },
        };
      }
      if (leg.type === "transfer_walk") {
        return {
          type: "transfer_walk",
          durationSec: leg.durationSec,
          from: { stopId: leg.fromStop, name: meta.stops[leg.fromStop]?.[0] || "?", coords: Array.from(router.stop_coords(leg.fromStop)) },
          to: { stopId: leg.toStop, name: meta.stops[leg.toStop]?.[0] || "?", coords: Array.from(router.stop_coords(leg.toStop)) },
        };
      }
      if (leg.type === "access_walk") {
        return {
          type: "access_walk",
          durationSec: leg.durationSec,
          to: { stopId: leg.toStop, name: meta.stops[leg.toStop]?.[0] || "?", coords: Array.from(router.stop_coords(leg.toStop)) },
        };
      }
      if (leg.type === "egress_walk") {
        return {
          type: "egress_walk",
          durationSec: leg.durationSec,
          from: { stopId: leg.fromStop, name: meta.stops[leg.fromStop]?.[0] || "?", coords: Array.from(router.stop_coords(leg.fromStop)) },
        };
      }
      return leg;
    }),
  }));
}

self.onmessage = async ({ data }) => {
  const { id, type, payload } = data;
  try {
    if (type === "init") {
      const base = payload.dataUrl.replace(/\/$/, "");
      const [, graphBuf, metaJson] = await Promise.all([
        initWasm(payload.wasmUrl),
        fetch(`${base}/graph.bin`).then((r) => {
          if (!r.ok) throw new Error(`graph.bin HTTP ${r.status}`);
          return r.arrayBuffer();
        }),
        fetch(`${base}/meta.json`).then((r) => {
          if (!r.ok) throw new Error(`meta.json HTTP ${r.status}`);
          return r.json();
        }),
      ]);
      meta = metaJson;
      router = new WasmRouter(new Uint8Array(graphBuf));
      self.postMessage({ id, ok: true, result: { stops: meta.stops.length, patterns: meta.patterns.length } });
    } else if (type === "route") {
      if (!router) throw new Error("Router not initialized");
      const { from, to, depSec, dayBit } = payload;
      const raw = JSON.parse(router.route(from[0], from[1], to[0], to[1], depSec, dayBit));
      self.postMessage({ id, ok: true, result: enrichRoutes(raw) });
    }
  } catch (err) {
    self.postMessage({ id, ok: false, error: String(err?.message || err) });
  }
};

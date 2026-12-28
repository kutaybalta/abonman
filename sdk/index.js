const DAY_MAP = { mon: 1, tue: 2, wed: 4, thu: 8, fri: 16, sat: 32, sun: 64 };

function parseTimeSec(time) {
  if (typeof time === "number") return time;
  if (typeof time === "string") {
    const [h, m] = time.split(":").map(Number);
    return (h * 60 + (m || 0)) * 60;
  }
  const now = new Date();
  return (now.getHours() * 60 + now.getMinutes()) * 60;
}

function parseDayBit(day) {
  if (typeof day === "number") return day;
  if (typeof day === "string" && DAY_MAP[day.toLowerCase()]) {
    return DAY_MAP[day.toLowerCase()];
  }
  const jsDay = new Date().getDay(); // 0=Sun, 1=Mon..6=Sat
  return 1 << ((jsDay + 6) % 7);
}

function decodeShapeCoords(buf) {
  const f32 = new Float32Array(buf);
  const coords = [];
  for (let i = 0; i + 1 < f32.length; i += 2) {
    coords.push([f32[i], f32[i + 1]]); // [lon, lat] GeoJSON order
  }
  return coords;
}

export async function createRouter({ dataUrl, wasmUrl } = {}) {
  if (!dataUrl) throw new Error("createRouter requires dataUrl");
  const base = dataUrl.replace(/\/$/, "");
  const worker = new Worker(new URL("./worker.js", import.meta.url), { type: "module" });

  let nextId = 1;
  const pending = new Map();
  worker.onmessage = ({ data }) => {
    const p = pending.get(data.id);
    if (!p) return;
    pending.delete(data.id);
    data.ok ? p.resolve(data.result) : p.reject(new Error(data.error));
  };

  const call = (type, payload) =>
    new Promise((resolve, reject) => {
      const id = nextId++;
      pending.set(id, { resolve, reject });
      worker.postMessage({ id, type, payload });
    });

  const stats = await call("init", { dataUrl: base, wasmUrl });

  return {
    stats,
    route({ from, to, time, day }) {
      return call("route", {
        from,
        to,
        depSec: parseTimeSec(time),
        dayBit: parseDayBit(day),
      });
    },
    async getRouteGeoJSON(route, { from, to } = {}) {
      const features = [];
      const transitLegs = route.legs.filter((l) => l.type === "transit" && l.shapeRef?.length > 0);
      const buffers = await Promise.all(
        transitLegs.map((l) => {
          const { offset, length } = l.shapeRef;
          return fetch(`${base}/shapes.bin`, {
            headers: { Range: `bytes=${offset}-${offset + length - 1}` },
          }).then((r) => {
            if (!r.ok) throw new Error(`shapes.bin HTTP ${r.status}`);
            return r.arrayBuffer();
          });
        })
      );

      let ti = 0;
      for (const leg of route.legs) {
        if (leg.type === "transit") {
          const coords = leg.shapeRef?.length > 0 ? decodeShapeCoords(buffers[ti++]) : [];
          features.push({
            type: "Feature",
            properties: { type: "transit", mode: leg.mode, line: leg.line, headsign: leg.headsign },
            geometry: { type: "LineString", coordinates: coords },
          });
        } else if (leg.type === "transfer_walk") {
          features.push({
            type: "Feature",
            properties: { type: "walk", durationSec: leg.durationSec },
            geometry: {
              type: "LineString",
              coordinates: [
                [leg.from.coords[1], leg.from.coords[0]],
                [leg.to.coords[1], leg.to.coords[0]],
              ],
            },
          });
        } else if (leg.type === "access_walk" && from) {
          features.push({
            type: "Feature",
            properties: { type: "walk", durationSec: leg.durationSec },
            geometry: {
              type: "LineString",
              coordinates: [
                [from[1], from[0]],
                [leg.to.coords[1], leg.to.coords[0]],
              ],
            },
          });
        } else if (leg.type === "egress_walk" && to) {
          features.push({
            type: "Feature",
            properties: { type: "walk", durationSec: leg.durationSec },
            geometry: {
              type: "LineString",
              coordinates: [
                [leg.from.coords[1], leg.from.coords[0]],
                [to[1], to[0]],
              ],
            },
          });
        } else if (leg.type === "direct_walk" && from && to) {
          features.push({
            type: "Feature",
            properties: { type: "walk", durationSec: leg.durationSec },
            geometry: { type: "LineString", coordinates: [[from[1], from[0]], [to[1], to[0]]] },
          });
        }
      }
      return { type: "FeatureCollection", features };
    },
    destroy() {
      worker.terminate();
      pending.clear();
    },
  };
}

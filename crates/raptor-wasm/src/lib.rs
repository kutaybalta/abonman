//! Client-side RAPTOR routing engine over `graph-format::Graph`.

use graph_format::{Graph, Mode};

const INF: u32 = u32::MAX / 2;
const MAX_ROUNDS: usize = 4;
const WALK_SPEED_MPS: f32 = 1.2;
const MAX_ACCESS_M: f32 = 800.0;
const MAX_DIRECT_WALK_M: f32 = 1500.0;

// Uniform 2D spatial grid over Istanbul bbox
const LAT_MIN: f32 = 40.50;
const LAT_MAX: f32 = 41.70;
const LON_MIN: f32 = 27.80;
const LON_MAX: f32 = 30.20;
const CELL_DEG: f32 = 0.0025; // ~275m
const GRID_ROWS: usize = ((LAT_MAX - LAT_MIN) / CELL_DEG) as usize + 1;
const GRID_COLS: usize = ((LON_MAX - LON_MIN) / CELL_DEG) as usize + 1;

#[derive(Debug, Clone, Copy)]
pub struct Profile {
    pub name: &'static str,
    pub walk_mult: f32,
    pub transfer_penalty_sec: u32,
    pub mode_mult: [f32; 7],
}

pub const PROFILES: [Profile; 3] = [
    Profile {
        name: "fastest",
        walk_mult: 1.4,
        transfer_penalty_sec: 180,
        mode_mult: [1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0],
    },
    Profile {
        name: "comfort",
        walk_mult: 1.4,
        transfer_penalty_sec: 240,
        // Bus, Metrobus, Metro, Tram, Funicular, Marmaray, Ferry
        mode_mult: [1.35, 1.05, 0.85, 1.0, 0.9, 0.85, 0.85],
    },
    Profile {
        name: "min_transfers",
        walk_mult: 2.0,
        transfer_penalty_sec: 480,
        mode_mult: [1.1, 1.0, 0.9, 1.0, 0.95, 0.9, 0.9],
    },
];

fn boarding_buffer_sec(mode: u8) -> u32 {
    match Mode::from_u8(mode) {
        Mode::Bus => 120,
        Mode::Metrobus | Mode::Metro | Mode::Tram | Mode::Funicular => 180,
        Mode::Marmaray => 240,
        Mode::Ferry => 300,
    }
}

fn is_peak_sec(sec: u32) -> bool {
    let min = (sec / 60) % 1440;
    (420..600).contains(&min) || (990..1200).contains(&min)
}

pub fn haversine_m(lat1: f32, lon1: f32, lat2: f32, lon2: f32) -> f32 {
    let r = 6_371_000.0_f32;
    let dlat = (lat2 - lat1).to_radians();
    let dlon = (lon2 - lon1).to_radians();
    let a = (dlat / 2.0).sin().powi(2)
        + lat1.to_radians().cos() * lat2.to_radians().cos() * (dlon / 2.0).sin().powi(2);
    2.0 * r * a.sqrt().asin()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Leg {
    AccessWalk {
        to_stop: u16,
        duration_sec: u32,
    },
    EgressWalk {
        from_stop: u16,
        duration_sec: u32,
    },
    DirectWalk {
        duration_sec: u32,
    },
    TransferWalk {
        from_stop: u16,
        to_stop: u16,
        duration_sec: u32,
    },
    Transit {
        pattern_id: u16,
        mode: u8,
        board_stop: u16,
        alight_stop: u16,
        dep_sec: u32,
        arr_sec: u32,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Itinerary {
    pub tags: Vec<&'static str>,
    pub total_cost_sec: u32,
    pub departure_sec: u32,
    pub arrival_sec: u32,
    pub legs: Vec<Leg>,
}

impl Itinerary {
    fn signature(&self) -> Vec<(u8, u16, u16, u16)> {
        self.legs
            .iter()
            .filter_map(|l| match *l {
                Leg::Transit { pattern_id, board_stop, alight_stop, .. } => {
                    Some((1, pattern_id, board_stop, alight_stop))
                }
                Leg::DirectWalk { .. } => Some((0, 0, 0, 0)),
                _ => None,
            })
            .collect()
    }
}

#[derive(Debug, Clone, Copy)]
enum Label {
    None,
    Origin(u32), // access walk_sec
    Walk { from: u16, walk_sec: u32 },
    Transit { pattern_id: u16, board_stop: u16, dep_sec: u32, arr_sec: u32 },
}

/// Stateful, zero-allocation-per-query RAPTOR router with 2D spatial grid.
pub struct Router {
    pub graph: Graph,
    grid_heads: Vec<u32>,
    grid_stops: Vec<u16>,
    // Reusable scratch buffers
    best_cost: Vec<u32>,
    best_real: Vec<u32>,
    round_cost: Vec<Vec<u32>>,
    round_real: Vec<Vec<u32>>,
    parent: Vec<Vec<Label>>,
    marked: Vec<bool>,
    pat_earliest_seq: Vec<u16>,
    active_pats: Vec<usize>,
    newly_marked: Vec<usize>,
    fp_marked: Vec<usize>,
}

impl Router {
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, &'static str> {
        Ok(Self::new(Graph::from_bytes(bytes)?))
    }

    pub fn new(graph: Graph) -> Self {
        let n = graph.stops.len();
        let np = graph.patterns.len();

        // Build flat CSR 2D spatial grid over stops
        let cells = GRID_ROWS * GRID_COLS;
        let mut counts = vec![0u32; cells];
        let cell_of = |lat: f32, lon: f32| -> Option<usize> {
            if !(LAT_MIN..=LAT_MAX).contains(&lat) || !(LON_MIN..=LON_MAX).contains(&lon) {
                return None;
            }
            let r = ((lat - LAT_MIN) / CELL_DEG) as usize;
            let c = ((lon - LON_MIN) / CELL_DEG) as usize;
            Some(r.min(GRID_ROWS - 1) * GRID_COLS + c.min(GRID_COLS - 1))
        };
        for s in &graph.stops {
            if let Some(ci) = cell_of(s.lat, s.lon) {
                counts[ci] += 1;
            }
        }
        let mut grid_heads = vec![0u32; cells + 1];
        for i in 0..cells {
            grid_heads[i + 1] = grid_heads[i] + counts[i];
        }
        let mut grid_stops = vec![0u16; grid_heads[cells] as usize];
        let mut cursors = grid_heads[..cells].to_vec();
        for (sid, s) in graph.stops.iter().enumerate() {
            if let Some(ci) = cell_of(s.lat, s.lon) {
                let pos = cursors[ci] as usize;
                grid_stops[pos] = sid as u16;
                cursors[ci] += 1;
            }
        }

        Self {
            graph,
            grid_heads,
            grid_stops,
            best_cost: vec![INF; n],
            best_real: vec![INF; n],
            round_cost: vec![vec![INF; n]; MAX_ROUNDS + 1],
            round_real: vec![vec![INF; n]; MAX_ROUNDS + 1],
            parent: vec![vec![Label::None; n]; MAX_ROUNDS + 1],
            marked: vec![false; n],
            pat_earliest_seq: vec![u16::MAX; np],
            active_pats: Vec::with_capacity(512),
            newly_marked: Vec::with_capacity(1024),
            fp_marked: Vec::with_capacity(1024),
        }
    }

    pub fn nearby_stops(&self, lat: f32, lon: f32, max_m: f32, limit: usize) -> Vec<(u16, u32)> {
        let mut out = Vec::new();
        if !(LAT_MIN..=LAT_MAX).contains(&lat) || !(LON_MIN..=LON_MAX).contains(&lon) {
            return out;
        }
        let r0 = ((lat - LAT_MIN) / CELL_DEG) as isize;
        let c0 = ((lon - LON_MIN) / CELL_DEG) as isize;
        let rad = (max_m / 220.0).ceil() as isize;

        for dr in -rad..=rad {
            let r = r0 + dr;
            if r < 0 || r >= GRID_ROWS as isize {
                continue;
            }
            for dc in -rad..=rad {
                let c = c0 + dc;
                if c < 0 || c >= GRID_COLS as isize {
                    continue;
                }
                let ci = r as usize * GRID_COLS + c as usize;
                let a = self.grid_heads[ci] as usize;
                let b = self.grid_heads[ci + 1] as usize;
                for &sid in &self.grid_stops[a..b] {
                    let s = &self.graph.stops[sid as usize];
                    let d = haversine_m(lat, lon, s.lat, s.lon);
                    if d <= max_m {
                        let wsec = ((d * 1.3) / WALK_SPEED_MPS).round().max(15.0) as u32;
                        out.push((sid, wsec));
                    }
                }
            }
        }
        out.sort_unstable_by_key(|x| x.1);
        out.truncate(limit);
        out
    }

    pub fn route_profile_stops(
        &mut self,
        origins: &[(u16, u32)],
        destinations: &[(u16, u32)],
        direct_walk_sec: Option<u32>,
        dep_sec: u32,
        day_bit: u8,
        profile: Profile,
    ) -> Option<Itinerary> {
        let n = self.graph.stops.len();
        self.best_cost.fill(INF);
        self.best_real.fill(INF);
        for k in 0..=MAX_ROUNDS {
            self.round_cost[k].fill(INF);
            self.round_real[k].fill(INF);
            self.parent[k].fill(Label::None);
        }
        self.marked.fill(false);

        for &(sid, wsec) in origins {
            let s = sid as usize;
            let cost = (wsec as f32 * profile.walk_mult) as u32;
            let real = dep_sec + wsec;
            if cost < self.round_cost[0][s] {
                self.round_cost[0][s] = cost;
                self.round_real[0][s] = real;
                self.best_cost[s] = cost;
                self.best_real[s] = real;
                self.parent[0][s] = Label::Origin(wsec);
                self.marked[s] = true;
            }
        }

        for k in 1..=MAX_ROUNDS {
            self.active_pats.clear();
            for s in 0..n {
                if !self.marked[s] {
                    continue;
                }
                self.marked[s] = false;
                let st = &self.graph.stops[s];
                let a = st.pat_start as usize;
                let b = a + st.pat_len as usize;
                for sp in &self.graph.stop_patterns[a..b] {
                    let pid = sp.pattern_id as usize;
                    if self.pat_earliest_seq[pid] == u16::MAX {
                        self.active_pats.push(pid);
                    }
                    if sp.stop_seq < self.pat_earliest_seq[pid] {
                        self.pat_earliest_seq[pid] = sp.stop_seq;
                    }
                }
            }
            if self.active_pats.is_empty() {
                break;
            }

            self.newly_marked.clear();
            for i in 0..self.active_pats.len() {
                let pid = self.active_pats[i];
                let start_seq = self.pat_earliest_seq[pid] as usize;
                self.pat_earliest_seq[pid] = u16::MAX;

                let pat = &self.graph.patterns[pid];
                let s_base = pat.stop_start as usize;
                let s_len = pat.stop_len as usize;
                let d_base = pat.dep_start as usize;
                let d_len = pat.dep_len as usize;
                let deps = &self.graph.departures[d_base..d_base + d_len];

                let mode_idx = (pat.mode as usize).min(6);
                let mult = profile.mode_mult[mode_idx] * (pat.weight_pct.max(1) as f32 / 100.0);
                let buf = boarding_buffer_sec(pat.mode);
                let xfer_pen = if k > 1 { profile.transfer_penalty_sec } else { 0 };

                let mut cur_trip_dep0: Option<u32> = None;
                let mut cur_board_stop: u16 = 0;
                let mut cur_board_dep_sec: u32 = 0;
                let mut cur_board_cost: u32 = INF;
                let mut cur_board_cum: u32 = 0;

                for seq in start_seq..s_len {
                    let sid = self.graph.pattern_stops[s_base + seq] as usize;
                    let cum_entry = self.graph.cum_durs[s_base + seq];

                    if let Some(trip_dep0) = cur_trip_dep0 {
                        let cum_sec = if is_peak_sec(trip_dep0) {
                            cum_entry.peak_sec as u32
                        } else {
                            cum_entry.offpeak_sec as u32
                        };
                        let arr_real = trip_dep0 + cum_sec;
                        let ride_sec = cum_sec.saturating_sub(cur_board_cum);
                        let arr_cost = cur_board_cost + (ride_sec as f32 * mult) as u32;

                        if arr_cost < self.best_cost[sid] {
                            self.best_cost[sid] = arr_cost;
                            self.best_real[sid] = arr_real;
                            self.round_cost[k][sid] = arr_cost;
                            self.round_real[k][sid] = arr_real;
                            self.parent[k][sid] = Label::Transit {
                                pattern_id: pid as u16,
                                board_stop: cur_board_stop,
                                dep_sec: cur_board_dep_sec,
                                arr_sec: arr_real,
                            };
                            self.newly_marked.push(sid);
                        }
                    }

                    let prev_real = self.round_real[k - 1][sid];
                    let prev_cost = self.round_cost[k - 1][sid];
                    if prev_real < INF {
                        let ready_sec = prev_real + buf;
                        let cum_sec = if is_peak_sec(ready_sec) {
                            cum_entry.peak_sec as u32
                        } else {
                            cum_entry.offpeak_sec as u32
                        };
                        let min_dep0_sec = ready_sec.saturating_sub(cum_sec);
                        let min_dep0_min = ((min_dep0_sec + 59) / 60) as u16;

                        let idx = deps.partition_point(|d| d.dep_min < min_dep0_min);
                        if let Some(d) = deps[idx..].iter().find(|d| (d.service_mask & day_bit) != 0) {
                            let trip_dep0 = d.dep_min as u32 * 60;
                            let board_dep = trip_dep0 + cum_sec;
                            let wait_sec = board_dep.saturating_sub(prev_real);
                            let board_cost = prev_cost + wait_sec + xfer_pen;

                            if cur_trip_dep0.map_or(true, |cur| trip_dep0 < cur || board_cost < cur_board_cost) {
                                cur_trip_dep0 = Some(trip_dep0);
                                cur_board_stop = sid as u16;
                                cur_board_dep_sec = board_dep;
                                cur_board_cost = board_cost;
                                cur_board_cum = cum_sec;
                            }
                        }
                    }
                }
            }

            self.fp_marked.clear();
            for i in 0..self.newly_marked.len() {
                let s = self.newly_marked[i];
                self.marked[s] = true;
                let st = &self.graph.stops[s];
                let a = st.fp_start as usize;
                let b = a + st.fp_len as usize;
                let base_cost = self.round_cost[k][s];
                let base_real = self.round_real[k][s];
                for fp in &self.graph.footpaths[a..b] {
                    let t = fp.target_stop as usize;
                    let w = fp.walk_sec as u32;
                    let next_cost = base_cost + (w as f32 * profile.walk_mult) as u32;
                    let next_real = base_real + w;
                    if next_cost < self.best_cost[t] {
                        self.best_cost[t] = next_cost;
                        self.best_real[t] = next_real;
                        self.round_cost[k][t] = next_cost;
                        self.round_real[k][t] = next_real;
                        self.parent[k][t] = Label::Walk { from: s as u16, walk_sec: w };
                        self.fp_marked.push(t);
                    }
                }
            }
            for &s in &self.fp_marked {
                self.marked[s] = true;
            }
        }

        // Compare transit itineraries against optional direct walk
        let mut best_cost_overall = direct_walk_sec
            .map(|w| (w as f32 * profile.walk_mult) as u32)
            .unwrap_or(INF);
        let mut best_end: Option<(usize, u16, u32, u32, u32)> = None;

        for k in 1..=MAX_ROUNDS {
            for &(dsid, wsec) in destinations {
                let c = self.round_cost[k][dsid as usize];
                if c >= INF {
                    continue;
                }
                let total_cost = c + (wsec as f32 * profile.walk_mult) as u32;
                let arr_real = self.round_real[k][dsid as usize] + wsec;
                if total_cost < best_cost_overall {
                    best_cost_overall = total_cost;
                    best_end = Some((k, dsid, wsec, total_cost, arr_real));
                }
            }
        }

        if let Some((mut cur_k, mut cur_s, egress_w, total_cost_sec, arrival_sec)) = best_end {
            let mut legs = Vec::new();
            if egress_w > 0 {
                legs.push(Leg::EgressWalk { from_stop: cur_s, duration_sec: egress_w });
            }
            loop {
                match self.parent[cur_k][cur_s as usize] {
                    Label::Origin(access_w) => {
                        if access_w > 0 {
                            legs.push(Leg::AccessWalk { to_stop: cur_s, duration_sec: access_w });
                        }
                        break;
                    }
                    Label::None => break,
                    Label::Walk { from, walk_sec } => {
                        legs.push(Leg::TransferWalk {
                            from_stop: from,
                            to_stop: cur_s,
                            duration_sec: walk_sec,
                        });
                        cur_s = from;
                    }
                    Label::Transit { pattern_id, board_stop, dep_sec: bdep, arr_sec } => {
                        let mode = self.graph.patterns[pattern_id as usize].mode;
                        legs.push(Leg::Transit {
                            pattern_id,
                            mode,
                            board_stop,
                            alight_stop: cur_s,
                            dep_sec: bdep,
                            arr_sec,
                        });
                        cur_s = board_stop;
                        cur_k -= 1;
                    }
                }
            }
            legs.reverse();
            return Some(Itinerary {
                tags: vec![profile.name],
                total_cost_sec,
                departure_sec: dep_sec,
                arrival_sec,
                legs,
            });
        }

        direct_walk_sec.map(|w| Itinerary {
            tags: vec![profile.name],
            total_cost_sec: (w as f32 * profile.walk_mult) as u32,
            departure_sec: dep_sec,
            arrival_sec: dep_sec + w,
            legs: vec![Leg::DirectWalk { duration_sec: w }],
        })
    }

    /// Run all 3 profiles, deduplicate identical routes, and merge profile tags.
    pub fn route_all(
        &mut self,
        from_lat: f32,
        from_lon: f32,
        to_lat: f32,
        to_lon: f32,
        dep_sec: u32,
        day_bit: u8,
    ) -> Vec<Itinerary> {
        let origins = self.nearby_stops(from_lat, from_lon, MAX_ACCESS_M, 16);
        let dests = self.nearby_stops(to_lat, to_lon, MAX_ACCESS_M, 16);
        let direct_m = haversine_m(from_lat, from_lon, to_lat, to_lon);
        let direct_walk = (direct_m <= MAX_DIRECT_WALK_M)
            .then(|| ((direct_m * 1.3) / WALK_SPEED_MPS).round().max(30.0) as u32);

        let mut results: Vec<Itinerary> = Vec::new();
        let mut sigs: Vec<Vec<(u8, u16, u16, u16)>> = Vec::new();

        for prof in PROFILES {
            if let Some(it) = self.route_profile_stops(&origins, &dests, direct_walk, dep_sec, day_bit, prof) {
                let sig = it.signature();
                if let Some(pos) = sigs.iter().position(|s| *s == sig) {
                    results[pos].tags.push(prof.name);
                } else {
                    sigs.push(sig);
                    results.push(it);
                }
            }
        }
        results
    }

    pub fn route_all_json(
        &mut self,
        from_lat: f32,
        from_lon: f32,
        to_lat: f32,
        to_lon: f32,
        dep_sec: u32,
        day_bit: u8,
    ) -> String {
        let routes = self.route_all(from_lat, from_lon, to_lat, to_lon, dep_sec, day_bit);
        let mut out = String::from("[");
        for (i, it) in routes.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str("{\"tags\":[");
            for (ti, t) in it.tags.iter().enumerate() {
                if ti > 0 {
                    out.push(',');
                }
                out.push('"');
                out.push_str(t);
                out.push('"');
            }
            out.push_str(&format!(
                "],\"departureSec\":{},\"arrivalSec\":{},\"durationSec\":{},\"legs\":[",
                it.departure_sec,
                it.arrival_sec,
                it.arrival_sec.saturating_sub(it.departure_sec)
            ));
            for (li, leg) in it.legs.iter().enumerate() {
                if li > 0 {
                    out.push(',');
                }
                match *leg {
                    Leg::DirectWalk { duration_sec } => {
                        out.push_str(&format!("{{\"type\":\"direct_walk\",\"durationSec\":{duration_sec}}}"));
                    }
                    Leg::AccessWalk { to_stop, duration_sec } => {
                        out.push_str(&format!(
                            "{{\"type\":\"access_walk\",\"toStop\":{to_stop},\"durationSec\":{duration_sec}}}"
                        ));
                    }
                    Leg::EgressWalk { from_stop, duration_sec } => {
                        out.push_str(&format!(
                            "{{\"type\":\"egress_walk\",\"fromStop\":{from_stop},\"durationSec\":{duration_sec}}}"
                        ));
                    }
                    Leg::TransferWalk { from_stop, to_stop, duration_sec } => {
                        out.push_str(&format!(
                            "{{\"type\":\"transfer_walk\",\"fromStop\":{from_stop},\"toStop\":{to_stop},\"durationSec\":{duration_sec}}}"
                        ));
                    }
                    Leg::Transit { pattern_id, mode, board_stop, alight_stop, dep_sec, arr_sec } => {
                        let pat = &self.graph.patterns[pattern_id as usize];
                        out.push_str(&format!(
                            "{{\"type\":\"transit\",\"patternId\":{pattern_id},\"mode\":{mode},\"boardStop\":{board_stop},\"alightStop\":{alight_stop},\"depSec\":{dep_sec},\"arrSec\":{arr_sec},\"shapeOff\":{},\"shapeLen\":{}}}",
                            pat.shape_off, pat.shape_len
                        ));
                    }
                }
            }
            out.push_str("]}");
        }
        out.push(']');
        out
    }
}

#[cfg(target_arch = "wasm32")]
mod wasm_api {
    use super::*;
    use wasm_bindgen::prelude::*;

    #[wasm_bindgen]
    pub struct WasmRouter {
        inner: Router,
    }

    #[wasm_bindgen]
    impl WasmRouter {
        #[wasm_bindgen(constructor)]
        pub fn new(graph_bytes: &[u8]) -> Result<WasmRouter, JsValue> {
            let inner = Router::from_bytes(graph_bytes).map_err(|e| JsValue::from_str(e))?;
            Ok(WasmRouter { inner })
        }

        pub fn route(
            &mut self,
            from_lat: f32,
            from_lon: f32,
            to_lat: f32,
            to_lon: f32,
            dep_sec: u32,
            day_bit: u8,
        ) -> String {
            self.inner.route_all_json(from_lat, from_lon, to_lat, to_lon, dep_sec, day_bit)
        }

        pub fn stop_coords(&self, stop_id: u16) -> Vec<f32> {
            match self.inner.graph.stops.get(stop_id as usize) {
                Some(s) => vec![s.lat, s.lon],
                None => vec![],
            }
        }

        /// Override per-pattern `weight_pct` in-place from a live `traffic_delta.bin` patch.
        pub fn apply_traffic_delta(&mut self, weights: &[u8]) {
            for (pat, &w) in self.inner.graph.patterns.iter_mut().zip(weights.iter()) {
                if w > 0 {
                    pat.weight_pct = w;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use graph_format::{CumDur, Departure, Footpath, Pattern, Stop, StopPattern};

    #[test]
    fn route_all_deduplicates_and_handles_transfer() {
        let g = Graph {
            stops: vec![
                Stop { lat: 40.990, lon: 29.020, pat_start: 0, pat_len: 1, fp_start: 0, fp_len: 1 },
                Stop { lat: 41.000, lon: 29.030, pat_start: 1, pat_len: 1, fp_start: 1, fp_len: 1 },
                Stop { lat: 41.000, lon: 29.030, pat_start: 2, pat_len: 1, fp_start: 2, fp_len: 0 },
                Stop { lat: 41.005, lon: 28.952, pat_start: 3, pat_len: 1, fp_start: 2, fp_len: 0 },
            ],
            patterns: vec![
                Pattern { mode: Mode::Bus as u8, weight_pct: 100, stop_len: 2, stop_start: 0, dep_start: 0, dep_len: 1, shape_off: 0, shape_len: 0 },
                Pattern { mode: Mode::Marmaray as u8, weight_pct: 100, stop_len: 2, stop_start: 2, dep_start: 1, dep_len: 1, shape_off: 0, shape_len: 0 },
            ],
            pattern_stops: vec![0, 1, 2, 3],
            cum_durs: vec![
                CumDur { offpeak_sec: 0, peak_sec: 0 },
                CumDur { offpeak_sec: 120, peak_sec: 180 },
                CumDur { offpeak_sec: 0, peak_sec: 0 },
                CumDur { offpeak_sec: 480, peak_sec: 480 },
            ],
            departures: vec![
                Departure { dep_min: 488, service_mask: 0b111_1111 },
                Departure { dep_min: 498, service_mask: 0b111_1111 },
            ],
            stop_patterns: vec![
                StopPattern { pattern_id: 0, stop_seq: 0 },
                StopPattern { pattern_id: 0, stop_seq: 1 },
                StopPattern { pattern_id: 1, stop_seq: 0 },
                StopPattern { pattern_id: 1, stop_seq: 1 },
            ],
            footpaths: vec![
                Footpath { target_stop: 1, walk_sec: 300 },
                Footpath { target_stop: 2, walk_sec: 120 },
            ],
        };

        let mut router = Router::new(g);
        let routes = router.route_all(40.990, 29.020, 41.005, 28.952, 480 * 60, 1);
        assert_eq!(routes.len(), 1);
        assert_eq!(routes[0].tags, vec!["fastest", "comfort", "min_transfers"]);
        assert!(routes[0].legs.iter().any(|l| matches!(l, Leg::Transit { pattern_id: 1, .. })));
    }
}

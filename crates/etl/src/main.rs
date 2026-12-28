mod osm;
mod traffic;

use graph_format::{CumDur, Departure, Footpath, Graph, Mode, Pattern, Stop, StopPattern};
use raptor_wasm::{Leg, Router};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::time::Instant;

fn cp1254_to_utf8(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len());
    for &b in bytes {
        let ch = match b {
            0xD0 => 'Ğ',
            0xDD => 'İ',
            0xDE => 'Ş',
            0xF0 => 'ğ',
            0xFD => 'ı',
            0xFE => 'ş',
            _ => b as char,
        };
        s.push(ch);
    }
    s
}

fn fix_utf8_or_cp1254(bytes: &[u8], is_cp1254: bool) -> String {
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    if is_cp1254 {
        return cp1254_to_utf8(bytes);
    }
    let s = String::from_utf8_lossy(bytes).into_owned();
    // Fix common UTF-8-read-as-Latin1 mojibake in IETT routes.csv
    if s.contains('Ã') || s.contains('Ä') || s.contains('Å') {
        let raw: Vec<u8> = s.chars().filter_map(|c| u8::try_from(c as u32).ok()).collect();
        if let Ok(fixed) = String::from_utf8(raw) {
            return fixed;
        }
    }
    s
}

fn split_csv(line: &str, delim: char) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_q = false;
    for c in line.chars() {
        if c == '"' {
            in_q = !in_q;
        } else if c == delim && !in_q {
            out.push(cur.trim().to_string());
            cur.clear();
        } else {
            cur.push(c);
        }
    }
    out.push(cur.trim().to_string());
    out
}

fn read_csv_rows(path: &str, delim: char, is_cp1254: bool) -> (Vec<String>, Vec<Vec<String>>) {
    let f = File::open(path).unwrap_or_else(|e| panic!("open {path}: {e}"));
    let mut reader = BufReader::new(f);
    let mut buf = Vec::new();
    let mut hdr = Vec::new();
    let mut rows = Vec::new();
    let mut first = true;
    loop {
        buf.clear();
        let n = reader.read_until(b'\n', &mut buf).unwrap();
        if n == 0 {
            break;
        }
        while matches!(buf.last(), Some(b'\n' | b'\r')) {
            buf.pop();
        }
        if buf.is_empty() {
            continue;
        }
        let mut line = fix_utf8_or_cp1254(&buf, is_cp1254);
        // Handle single quoted-whole-line bug in pt/stops.csv
        if line.starts_with('"') && line.ends_with('"') && !line[1..line.len() - 1].contains('"') {
            line = line[1..line.len() - 1].to_string();
        }
        let cols = split_csv(&line, delim);
        if first {
            hdr = cols;
            first = false;
        } else {
            rows.push(cols);
        }
    }
    (hdr, rows)
}

fn col_idx(hdr: &[String], name: &str) -> Option<usize> {
    hdr.iter().position(|h| h == name)
}

fn parse_iett_coord(s: &str) -> Option<f32> {
    let clean: String = s.chars().filter(|c| *c != '.').collect();
    if clean.len() < 3 || !clean.chars().all(|c| c.is_ascii_digit()) {
        return s.parse::<f32>().ok();
    }
    let fixed = format!("{}.{}", &clean[..2], &clean[2..]);
    fixed.parse::<f32>().ok()
}

fn valid_ist_coord(lat: f32, lon: f32) -> bool {
    (40.5..=41.7).contains(&lat) && (27.8..=30.2).contains(&lon)
}

fn parse_time_sec(s: &str) -> Option<u32> {
    let mut it = s.trim().split(':');
    let h: u32 = it.next()?.parse().ok()?;
    let m: u32 = it.next()?.parse().ok()?;
    let sec: u32 = it.next()?.parse().ok()?;
    Some(h * 3600 + m * 60 + sec)
}

fn haversine_m(lat1: f32, lon1: f32, lat2: f32, lon2: f32) -> f32 {
    let r = 6_371_000.0_f32;
    let dlat = (lat2 - lat1).to_radians();
    let dlon = (lon2 - lon1).to_radians();
    let a = (dlat / 2.0).sin().powi(2)
        + lat1.to_radians().cos() * lat2.to_radians().cos() * (dlon / 2.0).sin().powi(2);
    2.0 * r * a.sqrt().asin()
}

fn is_peak_min(min: u16) -> bool {
    let m = min % 1440;
    (420..600).contains(&m) || (990..1200).contains(&m)
}

fn is_metrobus_name(short: &str) -> bool {
    if short == "34" {
        return true;
    }
    short.starts_with("34") && short.as_bytes().get(2).is_some_and(|b| b.is_ascii_alphabetic())
}

fn parse_line_weights(path: &str) -> HashMap<String, u8> {
    let mut map = HashMap::new();
    let Ok(text) = fs::read_to_string(path) else { return map; };
    // ponytail: tiny parser for flat "KEY": 85 pairs inside overrides.json (no serde dep needed).
    let Some(start) = text.find("\"line_weights_pct\"") else { return map; };
    let rest = &text[start..];
    let (Some(lb), Some(rb)) = (rest.find('{'), rest.find('}')) else { return map; };
    for entry in rest[lb + 1..rb].split(',') {
        let Some((k, v)) = entry.split_once(':') else { continue; };
        let key = k.trim().trim_matches('"').to_uppercase();
        if let Ok(val) = v.trim().parse::<u8>() {
            map.insert(key, val);
        }
    }
    map
}

struct RawStop {
    name: String,
    lat: f32,
    lon: f32,
}

struct RawRoute {
    short_name: String,
    mode: Mode,
    weight_pct: u8,
}

struct RawTrip {
    route_key: String,
    service_mask: u8,
    headsign: String,
    shape_id: String,
}

struct PatternAcc {
    short_name: String,
    headsign: String,
    mode: Mode,
    weight_pct: u8,
    shape_id: String,
    stop_ids: Vec<u16>,
    offpeak_samples: Vec<Vec<u16>>,
    peak_samples: Vec<Vec<u16>>,
    dep_masks: HashMap<u16, u8>,
}

fn load_calendar(path: &str, delim: char, is_cp1254: bool) -> HashMap<String, u8> {
    let (hdr, rows) = read_csv_rows(path, delim, is_cp1254);
    let sid_i = col_idx(&hdr, "service_id").unwrap();
    let days = ["monday", "tuesday", "wednesday", "thursday", "friday", "saturday", "sunday"];
    let day_i: Vec<usize> = days.iter().map(|d| col_idx(&hdr, d).unwrap()).collect();
    let mut map = HashMap::new();
    for r in rows {
        let Some(sid) = r.get(sid_i) else { continue; };
        let mut mask = 0u8;
        for (bit, &idx) in day_i.iter().enumerate() {
            if r.get(idx).is_some_and(|v| v == "1") {
                mask |= 1 << bit;
            }
        }
        if mask != 0 {
            map.insert(sid.clone(), mask);
        }
    }
    map
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' | '\r' | '\t' => out.push(' '),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

fn median_u16(v: &mut [u16]) -> u16 {
    if v.is_empty() {
        return 0;
    }
    v.sort_unstable();
    v[v.len() / 2]
}

fn main() {
    let t0 = Instant::now();
    let weights = parse_line_weights("data/overrides.json");
    let traffic_grid = traffic::TrafficGrid::from_csv("data/raw/traffic_density.csv");

    // 1. Load stops & routes & calendars & trips from both feeds
    let mut raw_stops: HashMap<String, RawStop> = HashMap::new();
    let mut raw_routes: HashMap<String, RawRoute> = HashMap::new();
    let mut raw_trips: HashMap<String, RawTrip> = HashMap::new();

    // --- IETT ---
    let iett_cal = load_calendar("data/raw/iett/calendar.csv", ';', false);
    {
        let (hdr, rows) = read_csv_rows("data/raw/iett/stops.csv", ';', false);
        let (id_i, name_i, lat_i, lon_i) = (
            col_idx(&hdr, "stop_id").unwrap(),
            col_idx(&hdr, "stop_name").unwrap(),
            col_idx(&hdr, "stop_lat").unwrap(),
            col_idx(&hdr, "stop_lon").unwrap(),
        );
        for r in rows {
            if r.len() <= lon_i {
                continue;
            }
            let (Some(lat), Some(lon)) = (parse_iett_coord(&r[lat_i]), parse_iett_coord(&r[lon_i])) else {
                continue;
            };
            if valid_ist_coord(lat, lon) {
                raw_stops.insert(format!("i:{}", r[id_i]), RawStop { name: r[name_i].clone(), lat, lon });
            }
        }
    }
    {
        let (hdr, rows) = read_csv_rows("data/raw/iett/routes.csv", ';', false);
        let (id_i, short_i) = (col_idx(&hdr, "route_id").unwrap(), col_idx(&hdr, "route_short_name").unwrap());
        for r in rows {
            if r.len() <= short_i || r[id_i].is_empty() || r[short_i].is_empty() {
                continue;
            }
            let short = r[short_i].clone();
            let mode = if is_metrobus_name(&short) { Mode::Metrobus } else { Mode::Bus };
            let weight_pct = *weights.get(&short.to_uppercase()).unwrap_or(&100);
            raw_routes.insert(format!("i:{}", r[id_i]), RawRoute { short_name: short, mode, weight_pct });
        }
    }
    {
        let (hdr, rows) = read_csv_rows("data/raw/iett/trips.csv", ';', false);
        let (tid_i, rid_i, sid_i, hs_i) = (
            col_idx(&hdr, "trip_id").unwrap(),
            col_idx(&hdr, "route_id").unwrap(),
            col_idx(&hdr, "service_id").unwrap(),
            col_idx(&hdr, "trip_headsign").unwrap(),
        );
        for r in rows {
            if r.len() <= hs_i {
                continue;
            }
            let rkey = format!("i:{}", r[rid_i]);
            let Some(&mask) = iett_cal.get(&r[sid_i]) else { continue; };
            if !raw_routes.contains_key(&rkey) {
                continue;
            }
            raw_trips.insert(
                format!("i:{}", r[tid_i]),
                RawTrip { route_key: rkey, service_mask: mask, headsign: r[hs_i].clone(), shape_id: String::new() },
            );
        }
    }

    // --- PT (Official agencies only: exclude Minibus=37, Taksi Dolmus=19) ---
    let pt_cal = load_calendar("data/raw/pt/calendar.csv", ',', true);
    {
        let (hdr, rows) = read_csv_rows("data/raw/pt/stops.csv", ',', true);
        let (id_i, name_i, lat_i, lon_i) = (
            col_idx(&hdr, "stop_id").unwrap(),
            col_idx(&hdr, "stop_name").unwrap(),
            col_idx(&hdr, "stop_lat").unwrap(),
            col_idx(&hdr, "stop_lon").unwrap(),
        );
        for r in rows {
            if r.len() <= lon_i {
                continue;
            }
            let (Ok(lat), Ok(lon)) = (r[lat_i].parse::<f32>(), r[lon_i].parse::<f32>()) else { continue; };
            if valid_ist_coord(lat, lon) {
                raw_stops.insert(format!("p:{}", r[id_i]), RawStop { name: r[name_i].clone(), lat, lon });
            }
        }
    }
    {
        let (hdr, rows) = read_csv_rows("data/raw/pt/routes.csv", ',', true);
        let (id_i, ag_i, short_i, type_i) = (
            col_idx(&hdr, "route_id").unwrap(),
            col_idx(&hdr, "agency_id").unwrap(),
            col_idx(&hdr, "route_short_name").unwrap(),
            col_idx(&hdr, "route_type").unwrap(),
        );
        for r in rows {
            if r.len() <= type_i || r[id_i].is_empty() {
                continue;
            }
            let ag = r[ag_i].as_str();
            if ag == "37" || ag == "19" || ag.is_empty() {
                continue; // skip Minibus & Taksi Dolmus
            }
            let mode = if ag == "4" {
                Mode::Marmaray
            } else {
                match r[type_i].as_str() {
                    "1" => Mode::Metro,
                    "0" => Mode::Tram,
                    "6" | "7" => Mode::Funicular,
                    "4" => Mode::Ferry,
                    _ => Mode::Bus,
                }
            };
            let short = r[short_i].clone();
            let weight_pct = *weights.get(&short.to_uppercase()).unwrap_or(&100);
            raw_routes.insert(format!("p:{}", r[id_i]), RawRoute { short_name: short, mode, weight_pct });
        }
    }
    {
        let (hdr, rows) = read_csv_rows("data/raw/pt/trips.csv", ',', true);
        let (tid_i, rid_i, sid_i, hs_i, sh_i) = (
            col_idx(&hdr, "trip_id").unwrap(),
            col_idx(&hdr, "route_id").unwrap(),
            col_idx(&hdr, "service_id").unwrap(),
            col_idx(&hdr, "trip_headsign").unwrap(),
            col_idx(&hdr, "shape_id").unwrap(),
        );
        for r in rows {
            if r.len() <= sh_i {
                continue;
            }
            let rkey = format!("p:{}", r[rid_i]);
            let Some(&mask) = pt_cal.get(&r[sid_i]) else { continue; };
            if !raw_routes.contains_key(&rkey) {
                continue;
            }
            raw_trips.insert(
                format!("p:{}", r[tid_i]),
                RawTrip {
                    route_key: rkey,
                    service_mask: mask,
                    headsign: r[hs_i].clone(),
                    shape_id: r[sh_i].clone(),
                },
            );
        }
    }

    // Load PT frequencies
    let mut pt_freqs: HashMap<String, Vec<(u32, u32, u32)>> = HashMap::new();
    {
        let (hdr, rows) = read_csv_rows("data/raw/pt/frequencies.csv", ',', true);
        let (tid_i, st_i, et_i, hw_i) = (
            col_idx(&hdr, "trip_id").unwrap(),
            col_idx(&hdr, "start_time").unwrap(),
            col_idx(&hdr, "end_time").unwrap(),
            col_idx(&hdr, "headway_secs").unwrap(),
        );
        for r in rows {
            if r.len() <= hw_i {
                continue;
            }
            let (Some(s), Some(mut e), Ok(hw)) = (
                parse_time_sec(&r[st_i]),
                parse_time_sec(&r[et_i]),
                r[hw_i].parse::<u32>(),
            ) else {
                continue;
            };
            if hw == 0 {
                continue;
            }
            if e < s {
                e += 86400; // midnight wrap (e.g., 23:50 -> 01:00)
            }
            pt_freqs.entry(format!("p:{}", r[tid_i])).or_default().push((s, e, hw));
        }
    }

    // 2. Dense stop assignment + pattern compilation
    let mut stop_key_to_id: HashMap<String, u16> = HashMap::new();
    let mut stops_meta: Vec<(String, f32, f32, u8)> = Vec::new();
    let mut pattern_key_to_id: HashMap<(String, Vec<u16>), usize> = HashMap::new();
    let mut patterns_acc: Vec<PatternAcc> = Vec::new();

    let mut process_trip = |tkey: &str, mut rows: Vec<(u32, String, Option<u32>)>| {
        let Some(trip) = raw_trips.get(tkey) else { return; };
        let Some(route) = raw_routes.get(&trip.route_key) else { return; };
        rows.sort_unstable_by_key(|x| x.0);

        // Filter to valid stops & resolve dense IDs
        let mut sids: Vec<u16> = Vec::with_capacity(rows.len());
        let mut coords: Vec<(f32, f32)> = Vec::with_capacity(rows.len());
        let mut times: Vec<Option<u32>> = Vec::with_capacity(rows.len());
        for (_, skey, t) in rows {
            let Some(rs) = raw_stops.get(&skey) else { continue; };
            let sid = *stop_key_to_id.entry(skey).or_insert_with(|| {
                let id = stops_meta.len() as u16;
                stops_meta.push((rs.name.clone(), rs.lat, rs.lon, 0));
                id
            });
            stops_meta[sid as usize].3 |= 1 << (route.mode as u8);
            sids.push(sid);
            coords.push((rs.lat, rs.lon));
            times.push(t);
        }
        if sids.len() < 2 {
            return;
        }

        // Interpolate missing intermediate timestamps by cumulative Haversine distance
        let known: Vec<usize> = times.iter().enumerate().filter_map(|(i, t)| t.map(|_| i)).collect();
        if known.len() < 2 {
            return;
        }
        let first_k = known[0];
        let last_k = *known.last().unwrap();
        if first_k > 0 || last_k < sids.len() - 1 {
            // Trim any leading/trailing stops outside known timepoints
            sids = sids[first_k..=last_k].to_vec();
            coords = coords[first_k..=last_k].to_vec();
            times = times[first_k..=last_k].to_vec();
            if sids.len() < 2 {
                return;
            }
        }
        let mut cum_dist = vec![0.0_f32; sids.len()];
        for i in 1..sids.len() {
            cum_dist[i] = cum_dist[i - 1]
                + haversine_m(coords[i - 1].0, coords[i - 1].1, coords[i].0, coords[i].1);
        }
        let mut resolved = vec![0u32; sids.len()];
        let known_idx: Vec<usize> = times.iter().enumerate().filter_map(|(i, t)| t.map(|_| i)).collect();
        for w in known_idx.windows(2) {
            let (a, b) = (w[0], w[1]);
            let ta = times[a].unwrap();
            let tb = times[b].unwrap().max(ta);
            resolved[a] = ta;
            resolved[b] = tb;
            let da = cum_dist[a];
            let dspan = cum_dist[b] - da;
            for i in (a + 1)..b {
                let frac = if dspan > 1.0 {
                    (cum_dist[i] - da) / dspan
                } else {
                    (i - a) as f32 / (b - a) as f32
                };
                resolved[i] = ta + ((tb - ta) as f32 * frac) as u32;
            }
        }
        for i in 1..resolved.len() {
            if resolved[i] < resolved[i - 1] {
                resolved[i] = resolved[i - 1];
            }
        }

        let dep0_sec = resolved[0];
        let cum_secs: Vec<u16> = resolved
            .iter()
            .map(|&t| (t - dep0_sec).min(u16::MAX as u32) as u16)
            .collect();

        let pkey = (trip.route_key.clone(), sids.clone());
        let pid = *pattern_key_to_id.entry(pkey).or_insert_with(|| {
            let id = patterns_acc.len();
            let n = sids.len();
            patterns_acc.push(PatternAcc {
                short_name: route.short_name.clone(),
                headsign: trip.headsign.clone(),
                mode: route.mode,
                weight_pct: route.weight_pct,
                shape_id: trip.shape_id.clone(),
                stop_ids: sids,
                offpeak_samples: vec![Vec::new(); n],
                peak_samples: vec![Vec::new(); n],
                dep_masks: HashMap::new(),
            });
            id
        });
        let acc = &mut patterns_acc[pid];

        // Emit departure(s)
        let mut emit_dep = |dmin: u16| {
            let e = acc.dep_masks.entry(dmin).or_insert(0);
            *e |= trip.service_mask;
            let samples = if is_peak_min(dmin) { &mut acc.peak_samples } else { &mut acc.offpeak_samples };
            for (i, &c) in cum_secs.iter().enumerate() {
                samples[i].push(c);
            }
        };

        if let Some(windows) = pt_freqs.get(tkey) {
            for &(s, e, hw) in windows {
                let mut t = s;
                while t <= e {
                    let dmin = (t / 60).min(u16::MAX as u32) as u16;
                    emit_dep(dmin);
                    t += hw;
                }
            }
        } else {
            let dmin = (dep0_sec / 60).min(u16::MAX as u32) as u16;
            emit_dep(dmin);
        }
    };

    // Stream IETT stop_times.txt (grouped by trip_id in file; flush on trip change or via HashMap)
    {
        let f = File::open("data/raw/iett/stop_times.txt").expect("open iett stop_times.txt");
        let mut reader = BufReader::with_capacity(1 << 20, f);
        let mut line = String::new();
        let _ = reader.read_line(&mut line); // header
        let mut cur_tid = String::new();
        let mut cur_rows: Vec<(u32, String, Option<u32>)> = Vec::new();
        loop {
            line.clear();
            if reader.read_line(&mut line).unwrap() == 0 {
                break;
            }
            let trimmed = line.trim_end();
            if trimmed.is_empty() {
                continue;
            }
            let mut cols = trimmed.split(',');
            let tid = cols.next().unwrap_or("");
            let sid = cols.next().unwrap_or("");
            let seq: u32 = cols.next().and_then(|v| v.parse().ok()).unwrap_or(0);
            let arr = cols.next().and_then(parse_time_sec);
            if tid != cur_tid {
                if !cur_tid.is_empty() {
                    process_trip(&format!("i:{cur_tid}"), std::mem::take(&mut cur_rows));
                }
                cur_tid.clear();
                cur_tid.push_str(tid);
            }
            cur_rows.push((seq, format!("i:{sid}"), arr));
        }
        if !cur_tid.is_empty() {
            process_trip(&format!("i:{cur_tid}"), cur_rows);
        }
    }

    // Group PT stop_times.csv by trip_id (199k rows, fits easily in memory)
    {
        let (hdr, rows) = read_csv_rows("data/raw/pt/stop_times.csv", ',', true);
        let (tid_i, arr_i, sid_i, seq_i) = (
            col_idx(&hdr, "trip_id").unwrap(),
            col_idx(&hdr, "arrival_time").unwrap(),
            col_idx(&hdr, "stop_id").unwrap(),
            col_idx(&hdr, "stop_sequence").unwrap(),
        );
        let mut by_trip: HashMap<String, Vec<(u32, String, Option<u32>)>> = HashMap::new();
        for r in rows {
            if r.len() <= seq_i {
                continue;
            }
            let seq: u32 = r[seq_i].parse().unwrap_or(0);
            let arr = parse_time_sec(&r[arr_i]);
            by_trip
                .entry(format!("p:{}", r[tid_i]))
                .or_default()
                .push((seq, format!("p:{}", r[sid_i]), arr));
        }
        for (tkey, trows) in by_trip {
            process_trip(&tkey, trows);
        }
    }

    // 3. Load PT shapes.csv
    let mut pt_shapes: HashMap<String, Vec<(u32, f32, f32)>> = HashMap::new();
    {
        let (hdr, rows) = read_csv_rows("data/raw/pt/shapes.csv", ',', true);
        let (id_i, lat_i, lon_i, seq_i) = (
            col_idx(&hdr, "shape_id").unwrap(),
            col_idx(&hdr, "shape_pt_lat").unwrap(),
            col_idx(&hdr, "shape_pt_lon").unwrap(),
            col_idx(&hdr, "shape_pt_sequence").unwrap(),
        );
        for r in rows {
            if r.len() <= seq_i {
                continue;
            }
            let (Ok(lat), Ok(lon), Ok(seq)) = (
                r[lat_i].parse::<f32>(),
                r[lon_i].parse::<f32>(),
                r[seq_i].parse::<u32>(),
            ) else {
                continue;
            };
            pt_shapes.entry(r[id_i].clone()).or_default().push((seq, lon, lat));
        }
        for pts in pt_shapes.values_mut() {
            pts.sort_unstable_by_key(|x| x.0);
        }
    }

    // 4. Build final CSR tables + shapes.bin
    let num_stops = stops_meta.len();
    let mut stop_pats_tmp: Vec<Vec<StopPattern>> = vec![Vec::new(); num_stops];
    let mut patterns: Vec<Pattern> = Vec::with_capacity(patterns_acc.len());
    let mut pmeta: Vec<(String, String, u8)> = Vec::with_capacity(patterns_acc.len());
    let mut pattern_stops: Vec<u16> = Vec::new();
    let mut cum_durs: Vec<CumDur> = Vec::new();
    let mut departures: Vec<Departure> = Vec::new();
    let mut shapes_bin: Vec<u8> = Vec::new();

    for (pid, mut acc) in patterns_acc.into_iter().enumerate() {
        let stop_start = pattern_stops.len() as u32;
        let stop_len = acc.stop_ids.len() as u16;
        for (seq, &sid) in acc.stop_ids.iter().enumerate() {
            pattern_stops.push(sid);
            stop_pats_tmp[sid as usize].push(StopPattern {
                pattern_id: pid as u16,
                stop_seq: seq as u16,
            });
            let off = median_u16(&mut acc.offpeak_samples[seq]);
            let pk = median_u16(&mut acc.peak_samples[seq]);
            let (off_final, pk_final) = match (acc.offpeak_samples[seq].is_empty(), acc.peak_samples[seq].is_empty()) {
                (false, false) => (off, pk),
                (false, true) => (off, off),
                (true, false) => (pk, pk),
                (true, true) => (0, 0),
            };
            cum_durs.push(CumDur { offpeak_sec: off_final, peak_sec: pk_final });
        }
        // Guarantee monotonic cumulative durations & apply real IBB peak traffic slowdown on buses
        let mut raw_off = vec![0u16; stop_len as usize];
        let mut raw_pk = vec![0u16; stop_len as usize];
        for i in 0..stop_len as usize {
            let idx = stop_start as usize + i;
            raw_off[i] = cum_durs[idx].offpeak_sec;
            raw_pk[i] = cum_durs[idx].peak_sec;
            if i > 0 {
                raw_off[i] = raw_off[i].max(raw_off[i - 1]);
                raw_pk[i] = raw_pk[i].max(raw_pk[i - 1]);
            }
        }
        if acc.mode == Mode::Bus {
            let mut adj_pk_vec = vec![0u16; stop_len as usize];
            let mut adj_pk = 0u32;
            for i in 1..stop_len as usize {
                let s1 = acc.stop_ids[i - 1] as usize;
                let s2 = acc.stop_ids[i] as usize;
                let mid_lat = (stops_meta[s1].1 + stops_meta[s2].1) * 0.5;
                let mid_lon = (stops_meta[s1].2 + stops_meta[s2].2) * 0.5;
                let mult = traffic_grid.peak_multiplier(mid_lat, mid_lon);
                let seg_off = (raw_off[i] - raw_off[i - 1]) as f32;
                let seg_pk_gtfs = (raw_pk[i] - raw_pk[i - 1]) as u32;
                let seg_pk = seg_pk_gtfs.max((seg_off * mult).round() as u32);
                adj_pk += seg_pk;
                adj_pk_vec[i] = adj_pk.min(u16::MAX as u32) as u16;
            }
            raw_pk = adj_pk_vec;
        }
        for i in 0..stop_len as usize {
            let idx = stop_start as usize + i;
            cum_durs[idx].offpeak_sec = raw_off[i];
            cum_durs[idx].peak_sec = raw_pk[i];
        }

        let dep_start = departures.len() as u32;
        let mut deps: Vec<(u16, u8)> = acc.dep_masks.into_iter().collect();
        deps.sort_unstable_by_key(|x| x.0);
        for (dep_min, service_mask) in deps {
            departures.push(Departure { dep_min, service_mask });
        }
        let dep_len = departures.len() as u32 - dep_start;

        // Pack polyline into shapes.bin
        let shape_off = shapes_bin.len() as u32;
        if let Some(pts) = pt_shapes.get(&acc.shape_id) {
            for &(_, lon, lat) in pts {
                shapes_bin.extend_from_slice(&lon.to_le_bytes());
                shapes_bin.extend_from_slice(&lat.to_le_bytes());
            }
        } else {
            for &sid in &acc.stop_ids {
                let (_, lat, lon, _) = stops_meta[sid as usize];
                shapes_bin.extend_from_slice(&lon.to_le_bytes());
                shapes_bin.extend_from_slice(&lat.to_le_bytes());
            }
        }
        let shape_len = shapes_bin.len() as u32 - shape_off;

        patterns.push(Pattern {
            mode: acc.mode as u8,
            weight_pct: acc.weight_pct,
            stop_len,
            stop_start,
            dep_start,
            dep_len,
            shape_off,
            shape_len,
        });

        pmeta.push((acc.short_name, acc.headsign, acc.mode as u8));
    }

    // 5. Footpaths via real OSM pedestrian graph
    let stop_coords: Vec<(f32, f32)> = stops_meta.iter().map(|s| (s.1, s.2)).collect();
    let osm_fps = osm::build_osm_footpaths("data/raw/Istanbul.osm.pbf", &stop_coords);
    let mut stops: Vec<Stop> = Vec::with_capacity(num_stops);
    let mut stop_patterns: Vec<StopPattern> = Vec::new();
    let mut footpaths: Vec<Footpath> = Vec::new();

    for (i, &(_, lat, lon, _)) in stops_meta.iter().enumerate() {
        let pat_start = stop_patterns.len() as u32;
        stop_patterns.extend_from_slice(&stop_pats_tmp[i]);
        let pat_len = stop_patterns.len() as u32 - pat_start;

        let fp_start = footpaths.len() as u32;
        footpaths.extend_from_slice(&osm_fps[i]);
        let fp_len = footpaths.len() as u32 - fp_start;

        stops.push(Stop {
            lat,
            lon,
            pat_start,
            pat_len: pat_len as u16,
            fp_start,
            fp_len: fp_len as u16,
        });
    }

    let graph = Graph {
        stops,
        patterns,
        pattern_stops,
        cum_durs,
        departures,
        stop_patterns,
        footpaths,
    };

    // 6. Write dist-data/
    fs::create_dir_all("dist-data").unwrap();
    let graph_bytes = graph.to_bytes();
    fs::write("dist-data/graph.bin", &graph_bytes).unwrap();
    fs::write("dist-data/shapes.bin", &shapes_bin).unwrap();

    let mut meta = String::from("{\"stops\":[");
    for (i, (name, _, _, mmask)) in stops_meta.iter().enumerate() {
        if i > 0 {
            meta.push(',');
        }
        meta.push_str(&format!("[\"{}\",{}]", json_escape(name), mmask));
    }
    meta.push_str("],\"patterns\":[");
    for (i, (short, head, mode)) in pmeta.iter().enumerate() {
        if i > 0 {
            meta.push(',');
        }
        meta.push_str(&format!("[\"{}\",\"{}\",{}]", json_escape(short), json_escape(head), mode));
    }
    meta.push_str("]}");
    fs::write("dist-data/meta.json", &meta).unwrap();

    println!(
        "Built in {:.2}s: stops={}, patterns={}, departures={}, footpaths={}",
        t0.elapsed().as_secs_f32(),
        graph.stops.len(),
        graph.patterns.len(),
        graph.departures.len(),
        graph.footpaths.len(),
    );
    println!(
        "Sizes: graph.bin={:.2} MB, meta.json={:.2} MB, shapes.bin={:.2} MB",
        graph_bytes.len() as f64 / 1e6,
        meta.len() as f64 / 1e6,
        shapes_bin.len() as f64 / 1e6,
    );

    // 7. Quick sanity test using optimized Router::route_all on real Istanbul trips (Mon 08:30)
    let mut router = Router::new(graph);
    let golden = [
        ("Kadikoy -> Yenikapi", 40.9903, 29.0235, 41.0052, 28.9519),
        ("Taksim -> Kadikoy", 41.0370, 28.9850, 40.9903, 29.0235),
        ("Besiktas -> Uskudar", 41.0422, 29.0078, 41.0268, 29.0152),
    ];
    for (label, la1, lo1, la2, lo2) in golden {
        let rt0 = Instant::now();
        let routes = router.route_all(la1, lo1, la2, lo2, 8 * 3600 + 30 * 60, 1);
        let ms = rt0.elapsed().as_secs_f64() * 1000.0;
        println!("\n=== {} ({:.2} ms, {} unique routes) ===", label, ms, routes.len());
        for it in routes {
            let mins = it.arrival_sec.saturating_sub(it.departure_sec) / 60;
            println!("  {:?}: {} min", it.tags, mins);
            for leg in &it.legs {
                match *leg {
                    Leg::DirectWalk { duration_sec } => println!("    Direct walk {}s", duration_sec),
                    Leg::AccessWalk { to_stop, duration_sec } => {
                        println!("    Walk {}s -> {}", duration_sec, stops_meta[to_stop as usize].0)
                    }
                    Leg::EgressWalk { from_stop, duration_sec } => {
                        println!("    Walk {}s from {}", duration_sec, stops_meta[from_stop as usize].0)
                    }
                    Leg::TransferWalk { from_stop, to_stop, duration_sec } => println!(
                        "    Transfer walk {}s: {} -> {}",
                        duration_sec, stops_meta[from_stop as usize].0, stops_meta[to_stop as usize].0
                    ),
                    Leg::Transit { pattern_id, board_stop, alight_stop, dep_sec, arr_sec, .. } => {
                        let (short, _, _) = &pmeta[pattern_id as usize];
                        println!(
                            "    [{}] {:02}:{:02} {} -> {:02}:{:02} {}",
                            short,
                            dep_sec / 3600,
                            (dep_sec % 3600) / 60,
                            stops_meta[board_stop as usize].0,
                            arr_sec / 3600,
                            (arr_sec % 3600) / 60,
                            stops_meta[alight_stop as usize].0,
                        );
                    }
                }
            }
        }
    }
}

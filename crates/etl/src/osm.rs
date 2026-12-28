use graph_format::Footpath;
use osmpbf::{Element, ElementReader};
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet};

const MAX_WALK_M: f32 = 600.0;
const WALK_SPEED_MPS: f32 = 1.2;
const SAME_HUB_M: f32 = 60.0;
const MAX_SNAP_M: f32 = 150.0;

fn haversine_m(lat1: f32, lon1: f32, lat2: f32, lon2: f32) -> f32 {
    let r = 6_371_000.0_f32;
    let dlat = (lat2 - lat1).to_radians();
    let dlon = (lon2 - lon1).to_radians();
    let a = (dlat / 2.0).sin().powi(2)
        + lat1.to_radians().cos() * lat2.to_radians().cos() * (dlon / 2.0).sin().powi(2);
    2.0 * r * a.sqrt().asin()
}

fn is_walkable_way<'a>(tags: impl Iterator<Item = (&'a str, &'a str)>) -> bool {
    let mut highway = "";
    let mut foot = "";
    let mut access = "";
    for (k, v) in tags {
        match k {
            "highway" => highway = v,
            "foot" => foot = v,
            "access" => access = v,
            _ => {}
        }
    }
    if highway.is_empty() || foot == "no" || foot == "private" || access == "private" {
        return false;
    }
    match highway {
        "footway" | "pedestrian" | "path" | "steps" | "living_street" | "residential"
        | "unclassified" | "tertiary" | "tertiary_link" | "secondary" | "secondary_link"
        | "primary" | "primary_link" | "service" | "track" | "road" | "corridor" => true,
        "cycleway" | "trunk" | "trunk_link" => foot == "yes" || foot == "designated",
        _ => false,
    }
}

/// Build real street/bridge pedestrian footpaths from an OSM PBF extract.
pub fn build_osm_footpaths(pbf_path: &str, stop_coords: &[(f32, f32)]) -> Vec<Vec<Footpath>> {
    // Pass 1: collect walkable ways & needed node IDs
    let mut ways: Vec<Vec<i64>> = Vec::new();
    let mut needed: HashSet<i64> = HashSet::new();
    let reader = ElementReader::from_path(pbf_path).expect("open OSM PBF");
    reader
        .for_each(|el| {
            if let Element::Way(way) = el {
                if is_walkable_way(way.tags()) {
                    let refs: Vec<i64> = way.refs().collect();
                    if refs.len() >= 2 {
                        for &r in &refs {
                            needed.insert(r);
                        }
                        ways.push(refs);
                    }
                }
            }
        })
        .expect("OSM pass 1");

    // Pass 2: load coordinates of referenced nodes
    let mut osm_to_idx: HashMap<i64, u32> = HashMap::with_capacity(needed.len());
    let mut node_coords: Vec<(f32, f32)> = Vec::with_capacity(needed.len());
    let reader = ElementReader::from_path(pbf_path).expect("open OSM PBF pass 2");
    reader
        .for_each(|el| match el {
            Element::DenseNode(n) => {
                if needed.contains(&n.id) {
                    let idx = node_coords.len() as u32;
                    osm_to_idx.insert(n.id, idx);
                    node_coords.push((n.lat() as f32, n.lon() as f32));
                }
            }
            Element::Node(n) => {
                if needed.contains(&n.id()) {
                    let idx = node_coords.len() as u32;
                    osm_to_idx.insert(n.id(), idx);
                    node_coords.push((n.lat() as f32, n.lon() as f32));
                }
            }
            _ => {}
        })
        .expect("OSM pass 2");
    drop(needed);

    // Build undirected adjacency list
    let num_nodes = node_coords.len();
    let mut adj: Vec<Vec<(u32, u16)>> = vec![Vec::new(); num_nodes];
    for w in &ways {
        for pair in w.windows(2) {
            let (Some(&u), Some(&v)) = (osm_to_idx.get(&pair[0]), osm_to_idx.get(&pair[1])) else {
                continue;
            };
            if u == v {
                continue;
            }
            let (la1, lo1) = node_coords[u as usize];
            let (la2, lo2) = node_coords[v as usize];
            let d = haversine_m(la1, lo1, la2, lo2).round().clamp(1.0, u16::MAX as f32) as u16;
            adj[u as usize].push((v, d));
            adj[v as usize].push((u, d));
        }
    }
    drop(ways);
    drop(osm_to_idx);

    // Spatial grid over OSM nodes to snap transit stops
    let cell = 0.002_f32; // ~220m
    let mut node_grid: HashMap<(i32, i32), Vec<u32>> = HashMap::new();
    for (idx, &(lat, lon)) in node_coords.iter().enumerate() {
        node_grid
            .entry(((lat / cell) as i32, (lon / cell) as i32))
            .or_default()
            .push(idx as u32);
    }

    let num_stops = stop_coords.len();
    let mut stop_snap: Vec<Option<(u32, f32)>> = vec![None; num_stops];
    let mut node_to_stops: Vec<Vec<(u16, f32)>> = vec![Vec::new(); num_nodes];
    let mut snapped_count = 0usize;

    for (sid, &(lat, lon)) in stop_coords.iter().enumerate() {
        let (gx, gy) = ((lat / cell) as i32, (lon / cell) as i32);
        let mut best: Option<(u32, f32)> = None;
        for dx in -1..=1 {
            for dy in -1..=1 {
                if let Some(bucket) = node_grid.get(&(gx + dx, gy + dy)) {
                    for &nid in bucket {
                        let (nlat, nlon) = node_coords[nid as usize];
                        let d = haversine_m(lat, lon, nlat, nlon);
                        if d <= MAX_SNAP_M && best.map_or(true, |b| d < b.1) {
                            best = Some((nid, d));
                        }
                    }
                }
            }
        }
        if let Some((nid, d)) = best {
            stop_snap[sid] = Some((nid, d));
            node_to_stops[nid as usize].push((sid as u16, d));
            snapped_count += 1;
        }
    }
    println!("OSM pedestrian graph: {} nodes, snapped {}/{} stops", num_nodes, snapped_count, num_stops);

    // Same-hub grid (<= 60m) for underground/concourse transfers
    let mut stop_grid: HashMap<(i32, i32), Vec<u16>> = HashMap::new();
    for (sid, &(lat, lon)) in stop_coords.iter().enumerate() {
        stop_grid
            .entry(((lat / cell) as i32, (lon / cell) as i32))
            .or_default()
            .push(sid as u16);
    }

    // Bounded Dijkstra per stop (reusing dist + touched vecs)
    let mut out: Vec<Vec<Footpath>> = vec![Vec::new(); num_stops];
    let mut dist = vec![u32::MAX; num_nodes];
    let mut touched: Vec<u32> = Vec::new();
    let mut heap: BinaryHeap<Reverse<(u32, u32)>> = BinaryHeap::new();
    let mut best_target: HashMap<u16, u16> = HashMap::new();

    for sid in 0..num_stops {
        best_target.clear();

        // 1) Direct same-hub transfer (<= 60m, safe from water crossings)
        let (lat, lon) = stop_coords[sid];
        let (gx, gy) = ((lat / cell) as i32, (lon / cell) as i32);
        for dx in -1..=1 {
            for dy in -1..=1 {
                if let Some(bucket) = stop_grid.get(&(gx + dx, gy + dy)) {
                    for &j in bucket {
                        if j as usize == sid {
                            continue;
                        }
                        let (lat2, lon2) = stop_coords[j as usize];
                        let d = haversine_m(lat, lon, lat2, lon2);
                        if d <= SAME_HUB_M {
                            let wsec = (d / WALK_SPEED_MPS).round().max(15.0) as u16;
                            best_target.insert(j, wsec);
                        }
                    }
                }
            }
        }

        // 2) OSM street Dijkstra up to MAX_WALK_M
        if let Some((start_node, snap_i)) = stop_snap[sid] {
            let max_street = (MAX_WALK_M - snap_i).max(0.0) as u32;
            dist[start_node as usize] = 0;
            touched.push(start_node);
            heap.push(Reverse((0, start_node)));

            while let Some(Reverse((d, u))) = heap.pop() {
                if d > dist[u as usize] || d > max_street {
                    continue;
                }
                for &(target_sid, snap_j) in &node_to_stops[u as usize] {
                    if target_sid as usize == sid {
                        continue;
                    }
                    let total_m = snap_i + d as f32 + snap_j;
                    if total_m <= MAX_WALK_M {
                        let wsec = (total_m / WALK_SPEED_MPS).round().max(15.0) as u16;
                        best_target
                            .entry(target_sid)
                            .and_modify(|cur| *cur = (*cur).min(wsec))
                            .or_insert(wsec);
                    }
                }
                for &(v, w) in &adj[u as usize] {
                    let nd = d + w as u32;
                    if nd <= max_street && nd < dist[v as usize] {
                        if dist[v as usize] == u32::MAX {
                            touched.push(v);
                        }
                        dist[v as usize] = nd;
                        heap.push(Reverse((nd, v)));
                    }
                }
            }
            for u in touched.drain(..) {
                dist[u as usize] = u32::MAX;
            }
        }

        let mut fps: Vec<Footpath> = best_target
            .iter()
            .map(|(&target_stop, &walk_sec)| Footpath { target_stop, walk_sec })
            .collect();
        fps.sort_unstable_by_key(|f| f.walk_sec);
        fps.truncate(24);
        out[sid] = fps;
    }

    out
}

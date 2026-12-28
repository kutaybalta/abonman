use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader};

const CELL_DEG: f32 = 0.01; // ~1.1 km, matches IBB 6-char geohash resolution

pub struct TrafficGrid {
    ratios: HashMap<(i32, i32), f32>,
}

impl TrafficGrid {
    /// Load IBB Hourly Traffic Density CSV and compute weekday rush-hour slowdown ratios per cell.
    pub fn from_csv(path: &str) -> Self {
        let Ok(f) = File::open(path) else {
            return Self { ratios: HashMap::new() };
        };
        let mut reader = BufReader::with_capacity(1 << 20, f);
        let mut line = String::new();
        let _ = reader.read_line(&mut line); // header

        // (offpeak_sum, offpeak_cnt, peak_sum, peak_cnt)
        let mut cells: HashMap<(i32, i32), (f64, u32, f64, u32)> = HashMap::new();

        loop {
            line.clear();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                break;
            }
            let s = line.trim_end();
            if s.is_empty() {
                continue;
            }
            let mut cols = s.split(',');
            let dt = cols.next().unwrap_or("").trim_matches('"');
            let lat_s = cols.next().unwrap_or("").trim_matches('"');
            let lon_s = cols.next().unwrap_or("").trim_matches('"');
            let _geohash = cols.next();
            let _min_spd = cols.next();
            let _max_spd = cols.next();
            let avg_s = cols.next().unwrap_or("").trim_matches('"');

            // Format: "YYYY-MM-DD HH:MM:SS"
            if dt.len() < 13 {
                continue;
            }
            let Ok(day) = dt[8..10].parse::<u32>() else { continue; };
            let Ok(hour) = dt[11..13].parse::<u32>() else { continue; };
            let Ok(lat) = lat_s.parse::<f32>() else { continue; };
            let Ok(lon) = lon_s.parse::<f32>() else { continue; };
            let Ok(avg) = avg_s.parse::<f64>() else { continue; };
            if avg <= 2.0 {
                continue;
            }

            // Jan 2025: 2025-01-01 is Wednesday (skip Jan 1 holiday & Sat/Sun)
            // weekday: 0=Mon..4=Fri, 5=Sat, 6=Sun
            let is_jan2025 = dt.starts_with("2025-01-");
            if is_jan2025 {
                if day == 1 {
                    continue;
                }
                let dow = (day + 1) % 7; // day 1 -> 2 (Wed), day 4 -> 5 (Sat), day 5 -> 6 (Sun)
                if dow >= 5 {
                    continue;
                }
            }

            let is_peak = (7..10).contains(&hour) || (17..20).contains(&hour);
            let is_offpeak = hour <= 6 || hour >= 22;
            if !is_peak && !is_offpeak {
                continue;
            }

            let key = ((lat / CELL_DEG) as i32, (lon / CELL_DEG) as i32);
            let e = cells.entry(key).or_insert((0.0, 0, 0.0, 0));
            if is_peak {
                e.2 += avg;
                e.3 += 1;
            } else {
                e.0 += avg;
                e.1 += 1;
            }
        }

        let mut ratios = HashMap::with_capacity(cells.len());
        let mut sum_r = 0.0_f64;
        for (k, (os, oc, ps, pc)) in cells {
            if oc >= 5 && pc >= 5 {
                let off_avg = os / oc as f64;
                let pk_avg = ps / pc as f64;
                let r = (off_avg / pk_avg).clamp(1.0, 2.8) as f32;
                ratios.insert(k, r);
                sum_r += r as f64;
            }
        }
        if !ratios.is_empty() {
            println!(
                "IBB traffic grid: {} cells loaded (avg peak slowdown {:.2}x)",
                ratios.len(),
                sum_r / ratios.len() as f64
            );
        }
        Self { ratios }
    }

    pub fn peak_multiplier(&self, lat: f32, lon: f32) -> f32 {
        if self.ratios.is_empty() {
            return 1.0;
        }
        let gx = (lat / CELL_DEG) as i32;
        let gy = (lon / CELL_DEG) as i32;
        if let Some(&r) = self.ratios.get(&(gx, gy)) {
            return r;
        }
        // Fallback: average of immediate neighbors
        let mut sum = 0.0_f32;
        let mut cnt = 0;
        for dx in -1..=1 {
            for dy in -1..=1 {
                if let Some(&r) = self.ratios.get(&(gx + dx, gy + dy)) {
                    sum += r;
                    cnt += 1;
                }
            }
        }
        if cnt > 0 { sum / cnt as f32 } else { 1.15 }
    }
}

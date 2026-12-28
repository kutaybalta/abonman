//! Shared binary format for `graph.bin` (little-endian, flat CSR arrays).

pub const MAGIC: [u8; 4] = *b"ISTR";
pub const VERSION: u16 = 1;
pub const HEADER_SIZE: usize = 64;

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Bus = 0,
    Metrobus = 1,
    Metro = 2,
    Tram = 3,
    Funicular = 4,
    Marmaray = 5,
    Ferry = 6,
}

impl Mode {
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Metrobus,
            2 => Self::Metro,
            3 => Self::Tram,
            4 => Self::Funicular,
            5 => Self::Marmaray,
            6 => Self::Ferry,
            _ => Self::Bus,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Stop {
    pub lat: f32,
    pub lon: f32,
    pub pat_start: u32,
    pub pat_len: u16,
    pub fp_start: u32,
    pub fp_len: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pattern {
    pub mode: u8,
    /// Per-pattern cost multiplier in percent (100 = 1.00x, 85 = 0.85x, 145 = 1.45x).
    pub weight_pct: u8,
    pub stop_len: u16,
    pub stop_start: u32,
    pub dep_start: u32,
    pub dep_len: u32,
    pub shape_off: u32,
    pub shape_len: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CumDur {
    pub offpeak_sec: u16,
    pub peak_sec: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Departure {
    /// Minutes since midnight (0..1800 to support post-midnight trips).
    pub dep_min: u16,
    /// Bit 0 = Mon .. Bit 6 = Sun.
    pub service_mask: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StopPattern {
    pub pattern_id: u16,
    pub stop_seq: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Footpath {
    pub target_stop: u16,
    pub walk_sec: u16,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Graph {
    pub stops: Vec<Stop>,
    pub patterns: Vec<Pattern>,
    pub pattern_stops: Vec<u16>,
    pub cum_durs: Vec<CumDur>,
    pub departures: Vec<Departure>,
    pub stop_patterns: Vec<StopPattern>,
    pub footpaths: Vec<Footpath>,
}

impl Graph {
    pub fn to_bytes(&self) -> Vec<u8> {
        debug_assert_eq!(self.pattern_stops.len(), self.cum_durs.len());

        let mut out = vec![0u8; HEADER_SIZE];
        let mut offsets = [0u32; 7];

        offsets[0] = out.len() as u32;
        for s in &self.stops {
            out.extend_from_slice(&s.lat.to_le_bytes());
            out.extend_from_slice(&s.lon.to_le_bytes());
            out.extend_from_slice(&s.pat_start.to_le_bytes());
            out.extend_from_slice(&s.pat_len.to_le_bytes());
            out.extend_from_slice(&s.fp_start.to_le_bytes());
            out.extend_from_slice(&s.fp_len.to_le_bytes());
        }

        offsets[1] = out.len() as u32;
        for p in &self.patterns {
            out.push(p.mode);
            out.push(p.weight_pct);
            out.extend_from_slice(&p.stop_len.to_le_bytes());
            out.extend_from_slice(&p.stop_start.to_le_bytes());
            out.extend_from_slice(&p.dep_start.to_le_bytes());
            out.extend_from_slice(&p.dep_len.to_le_bytes());
            out.extend_from_slice(&p.shape_off.to_le_bytes());
            out.extend_from_slice(&p.shape_len.to_le_bytes());
        }

        offsets[2] = out.len() as u32;
        for &sid in &self.pattern_stops {
            out.extend_from_slice(&sid.to_le_bytes());
        }

        offsets[3] = out.len() as u32;
        for d in &self.cum_durs {
            out.extend_from_slice(&d.offpeak_sec.to_le_bytes());
            out.extend_from_slice(&d.peak_sec.to_le_bytes());
        }

        offsets[4] = out.len() as u32;
        for dep in &self.departures {
            out.extend_from_slice(&dep.dep_min.to_le_bytes());
            out.push(dep.service_mask);
            out.push(0); // pad
        }

        offsets[5] = out.len() as u32;
        for sp in &self.stop_patterns {
            out.extend_from_slice(&sp.pattern_id.to_le_bytes());
            out.extend_from_slice(&sp.stop_seq.to_le_bytes());
        }

        offsets[6] = out.len() as u32;
        for fp in &self.footpaths {
            out.extend_from_slice(&fp.target_stop.to_le_bytes());
            out.extend_from_slice(&fp.walk_sec.to_le_bytes());
        }

        // Write 64-byte header: magic(4) + version(2) + pad(2) + 7 counts(28) + 7 offsets(28)
        let counts: [u32; 7] = [
            self.stops.len() as u32,
            self.patterns.len() as u32,
            self.pattern_stops.len() as u32,
            self.cum_durs.len() as u32,
            self.departures.len() as u32,
            self.stop_patterns.len() as u32,
            self.footpaths.len() as u32,
        ];
        out[0..4].copy_from_slice(&MAGIC);
        out[4..6].copy_from_slice(&VERSION.to_le_bytes());
        for (i, &c) in counts.iter().enumerate() {
            let pos = 8 + i * 4;
            out[pos..pos + 4].copy_from_slice(&c.to_le_bytes());
        }
        for (i, &o) in offsets.iter().enumerate() {
            let pos = 36 + i * 4;
            out[pos..pos + 4].copy_from_slice(&o.to_le_bytes());
        }

        out
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, &'static str> {
        if bytes.len() < HEADER_SIZE {
            return Err("file too small");
        }
        if bytes[0..4] != MAGIC {
            return Err("invalid magic");
        }
        let ver = u16::from_le_bytes([bytes[4], bytes[5]]);
        if ver != VERSION {
            return Err("unsupported version");
        }

        let read_u32 = |pos: usize| -> u32 {
            u32::from_le_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]])
        };
        let read_u16 = |pos: usize| -> u16 { u16::from_le_bytes([bytes[pos], bytes[pos + 1]]) };
        let read_f32 = |pos: usize| -> f32 {
            f32::from_le_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]])
        };

        let mut counts = [0usize; 7];
        let mut offsets = [0usize; 7];
        for i in 0..7 {
            counts[i] = read_u32(8 + i * 4) as usize;
            offsets[i] = read_u32(36 + i * 4) as usize;
        }

        let check = |off: usize, n: usize, elem: usize| -> Result<(), &'static str> {
            let end = off.checked_add(n.checked_mul(elem).ok_or("overflow")?).ok_or("overflow")?;
            if end > bytes.len() {
                return Err("truncated section");
            }
            Ok(())
        };

        check(offsets[0], counts[0], 20)?;
        check(offsets[1], counts[1], 24)?;
        check(offsets[2], counts[2], 2)?;
        check(offsets[3], counts[3], 4)?;
        check(offsets[4], counts[4], 4)?;
        check(offsets[5], counts[5], 4)?;
        check(offsets[6], counts[6], 4)?;

        let mut stops = Vec::with_capacity(counts[0]);
        for i in 0..counts[0] {
            let p = offsets[0] + i * 20;
            stops.push(Stop {
                lat: read_f32(p),
                lon: read_f32(p + 4),
                pat_start: read_u32(p + 8),
                pat_len: read_u16(p + 12),
                fp_start: read_u32(p + 14),
                fp_len: read_u16(p + 18),
            });
        }

        let mut patterns = Vec::with_capacity(counts[1]);
        for i in 0..counts[1] {
            let p = offsets[1] + i * 24;
            patterns.push(Pattern {
                mode: bytes[p],
                weight_pct: bytes[p + 1],
                stop_len: read_u16(p + 2),
                stop_start: read_u32(p + 4),
                dep_start: read_u32(p + 8),
                dep_len: read_u32(p + 12),
                shape_off: read_u32(p + 16),
                shape_len: read_u32(p + 20),
            });
        }

        let mut pattern_stops = Vec::with_capacity(counts[2]);
        for i in 0..counts[2] {
            pattern_stops.push(read_u16(offsets[2] + i * 2));
        }

        let mut cum_durs = Vec::with_capacity(counts[3]);
        for i in 0..counts[3] {
            let p = offsets[3] + i * 4;
            cum_durs.push(CumDur {
                offpeak_sec: read_u16(p),
                peak_sec: read_u16(p + 2),
            });
        }

        let mut departures = Vec::with_capacity(counts[4]);
        for i in 0..counts[4] {
            let p = offsets[4] + i * 4;
            departures.push(Departure {
                dep_min: read_u16(p),
                service_mask: bytes[p + 2],
            });
        }

        let mut stop_patterns = Vec::with_capacity(counts[5]);
        for i in 0..counts[5] {
            let p = offsets[5] + i * 4;
            stop_patterns.push(StopPattern {
                pattern_id: read_u16(p),
                stop_seq: read_u16(p + 2),
            });
        }

        let mut footpaths = Vec::with_capacity(counts[6]);
        for i in 0..counts[6] {
            let p = offsets[6] + i * 4;
            footpaths.push(Footpath {
                target_stop: read_u16(p),
                walk_sec: read_u16(p + 2),
            });
        }

        Ok(Self {
            stops,
            patterns,
            pattern_stops,
            cum_durs,
            departures,
            stop_patterns,
            footpaths,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_binary() {
        let g = Graph {
            stops: vec![Stop {
                lat: 40.9903,
                lon: 29.0291,
                pat_start: 0,
                pat_len: 1,
                fp_start: 0,
                fp_len: 0,
            }],
            patterns: vec![Pattern {
                mode: Mode::Metro as u8,
                weight_pct: 85,
                stop_len: 1,
                stop_start: 0,
                dep_start: 0,
                dep_len: 1,
                shape_off: 0,
                shape_len: 0,
            }],
            pattern_stops: vec![0],
            cum_durs: vec![CumDur { offpeak_sec: 0, peak_sec: 0 }],
            departures: vec![Departure { dep_min: 480, service_mask: 0b111_1111 }],
            stop_patterns: vec![StopPattern { pattern_id: 0, stop_seq: 0 }],
            footpaths: vec![],
        };

        let bytes = g.to_bytes();
        let decoded = Graph::from_bytes(&bytes).expect("decode failed");
        assert_eq!(g, decoded);
    }
}

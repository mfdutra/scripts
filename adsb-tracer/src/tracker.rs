//! Turns raw Mode S frames into position records with geometric altitude.
//!
//! Positions come from ADS-B airborne position messages (DF17, BDS 0,5),
//! decoded with rs1090's CPR logic. Geometric altitude is taken from:
//!
//! - GNSS position messages (TC 20–22), which carry GNSS height directly, or
//! - barometric position messages (TC 9–18) plus the latest GNSS–baro
//!   difference from that aircraft's velocity messages (BDS 0,9), the same
//!   way dump1090 derives `alt_geom`.
//!
//! Positions whose geometric altitude can't be worked out are dropped.

use crate::ring::Record;
use rs1090::decode::bds::bds05::Source;
use rs1090::decode::DF;
use rs1090::decode::cpr::{AircraftState, decode_position};
use rs1090::prelude::*;
use std::collections::{BTreeMap, HashMap};

const FT_TO_M: f64 = 0.3048;
/// A GNSS–baro difference older than this is not applied.
const DELTA_MAX_AGE_S: f64 = 60.0;
/// Aircraft not heard from for this long are forgotten.
const AIRCRAFT_TIMEOUT_S: f64 = 300.0;

#[derive(Default)]
pub struct Tracker {
    cpr: BTreeMap<ICAO, AircraftState>,
    /// Latest GNSS minus baro altitude in feet, and when it was received.
    geo_delta: HashMap<ICAO, (i16, f64)>,
    last_seen: HashMap<ICAO, f64>,
}

impl Tracker {
    /// Processes one 14-byte Mode S frame received at `now` (Unix seconds).
    /// Returns a record when the frame yields a position with geometric altitude.
    pub fn process(&mut self, frame: &[u8], now: f64) -> Option<Record> {
        // Only DF17 (ADS-B from a transponder); rs1090 checks the CRC.
        if frame.len() != 14 || frame[0] >> 3 != 17 {
            return None;
        }
        let (_, msg) = Message::from_bytes((frame, 0)).ok()?;
        let DF::ExtendedSquitterADSB(mut adsb) = msg.df else {
            return None;
        };
        let icao = adsb.icao24;
        self.last_seen.insert(icao, now);

        match adsb.message {
            ME::BDS09(ref velocity) => {
                if let Some(delta) = velocity.geo_minus_baro {
                    self.geo_delta.insert(icao, (delta, now));
                }
                None
            }
            ME::BDS05 { .. } => {
                decode_position(&mut adsb.message, now, &icao, &mut self.cpr, &mut None, &None);
                let ME::BDS05 { inner: pos, .. } = adsb.message else {
                    return None;
                };
                let alt_m = match pos.source {
                    Source::Gnss => gnss_height_m(frame)?,
                    Source::Barometric => {
                        let (delta, at) = *self.geo_delta.get(&icao)?;
                        if now - at > DELTA_MAX_AGE_S {
                            return None;
                        }
                        f64::from(pos.alt? + i32::from(delta)) * FT_TO_M
                    }
                };
                Some(Record {
                    time: now as u32,
                    lat: pos.latitude? as f32,
                    lon: pos.longitude? as f32,
                    alt_m: alt_m as f32,
                })
            }
            _ => None,
        }
    }

    /// Forgets aircraft not heard from recently, to bound memory use.
    pub fn prune(&mut self, now: f64) {
        self.last_seen.retain(|_, &mut seen| now - seen < AIRCRAFT_TIMEOUT_S);
        let alive = &self.last_seen;
        self.cpr.retain(|icao, _| alive.contains_key(icao));
        self.geo_delta.retain(|icao, _| alive.contains_key(icao));
    }

    pub fn aircraft_count(&self) -> usize {
        self.last_seen.len()
    }
}

/// GNSS height of a TC 20–22 message: ME bits 9–20, in metres. rs1090 runs
/// this field through the barometric altitude decoder, so read it directly.
fn gnss_height_m(frame: &[u8]) -> Option<f64> {
    let me = &frame[4..11];
    let raw = (u16::from(me[1]) << 4) | u16::from(me[2] >> 4);
    (raw != 0).then_some(f64::from(raw))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }

    // Even/odd airborne position pair for 40621D at 38000 ft baro
    // (from "The 1090 MHz Riddle"). Decoded with the odd frame last, it gives
    // 52.2658°N, 3.9389°E.
    const EVEN: &str = "8D40621D58C382D690C8AC2863A7";
    const ODD: &str = "8D40621D58C386435CC412692AD6";

    #[test]
    fn needs_geo_delta_for_baro_positions() {
        let mut t = Tracker::default();
        assert_eq!(t.process(&hex(EVEN), 100.0), None);
        assert_eq!(t.process(&hex(ODD), 101.0), None); // position known, no delta yet

        t.geo_delta.insert(ICAO(0x40621D), (-100, 101.5));
        // The even frame alone decodes ~1 km from the odd one, which rs1090's
        // speed check rejects for a 1 s gap (the sample pair is not real-time).
        t.process(&hex(EVEN), 102.0);
        let r = t.process(&hex(ODD), 103.0).expect("record");
        assert_eq!(r.time, 103);
        assert!((r.lat - 52.2658).abs() < 0.001, "{r:?}");
        assert!((r.lon - 3.9389).abs() < 0.001, "{r:?}");
        assert!((r.alt_m - (37_900.0 * 0.3048)).abs() < 0.01, "{r:?}");
    }

    #[test]
    fn stale_delta_is_ignored() {
        let mut t = Tracker::default();
        t.geo_delta.insert(ICAO(0x40621D), (500, 0.0));
        t.process(&hex(EVEN), 100.0);
        assert_eq!(t.process(&hex(ODD), 101.0), None);
    }

    #[test]
    fn velocity_message_sets_delta_and_prune_forgets() {
        let mut t = Tracker::default();
        assert_eq!(t.process(&hex("8D485020994409940838175B284F"), 10.0), None);
        assert_eq!(t.geo_delta.get(&ICAO(0x485020)), Some(&(550, 10.0)));
        t.prune(10.0 + AIRCRAFT_TIMEOUT_S);
        assert_eq!(t.aircraft_count(), 0);
        assert!(t.geo_delta.is_empty());
    }

    #[test]
    fn rejects_bad_crc() {
        let mut bad = hex(EVEN);
        bad[13] ^= 1;
        let mut t = Tracker::default();
        assert_eq!(t.process(&bad, 1.0), None);
        assert_eq!(t.aircraft_count(), 0);
    }
}

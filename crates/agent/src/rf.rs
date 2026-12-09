//! Turns MMDVM-Host's JSON (MQTT topic `host/json`) into RF calls.
//!
//! A call's `start` names the source (rf or network); its `end`/`lost` does
//! not, so the tracker remembers what is active on each mode and slot.

use std::collections::HashMap;

use dmrboot_core::wire::{Call, Rssi};
use serde_json::Value;

#[derive(Default)]
pub struct Tracker {
    boot: String,
    counter: u64,
    /// (mode, slot) -> (is_rf, call)
    active: HashMap<(String, u8), (bool, Call)>,
}

impl Tracker {
    pub fn new(boot: &str) -> Self {
        Tracker {
            boot: boot.to_string(),
            ..Default::default()
        }
    }

    fn key(&mut self) -> String {
        self.counter += 1;
        format!("{}-{}", self.boot, self.counter)
    }

    /// Feeds one JSON payload; returns calls to report (new or updated).
    pub fn feed(&mut self, payload: &[u8], now: u64) -> Vec<Call> {
        let Ok(v) = serde_json::from_slice::<Value>(payload) else {
            return Vec::new();
        };
        let Some(obj) = v.as_object() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for (mode, m) in obj {
            if mode != "DMR" && mode != "P25" {
                continue;
            }
            self.event(mode, m, now, &mut out);
        }
        out
    }

    fn event(&mut self, mode: &str, m: &Value, now: u64, out: &mut Vec<Call>) {
        let action = m["action"].as_str().unwrap_or("");
        let slot = m["slot"].as_u64().map(|s| s as u8);
        let slot_key = (mode.to_string(), slot.unwrap_or(0));
        let source = m["source"].as_str();
        match action {
            "start" | "late_entry" | "rejected" => {
                let is_rf = source == Some("rf");
                if action == "late_entry" {
                    if let Some((rf, _)) = self.active.get(&slot_key) {
                        if *rf == is_rf {
                            return; // already tracking this call
                        }
                    }
                }
                // A new start while one is open: the old one was cut off.
                if let Some((true, mut old)) = self.active.remove(&slot_key) {
                    old.outcome = "lost".into();
                    out.push(old);
                }
                if !is_rf && source.is_some() {
                    if action != "rejected" {
                        self.active
                            .insert(slot_key, (false, blank_call(mode, slot, now)));
                    }
                    return;
                }
                if !is_rf {
                    return;
                }
                let mut c = blank_call(mode, slot, now);
                c.key = self.key();
                c.src_id = m["src_id"].as_u64().unwrap_or(0) as u32;
                c.dst_id = m["dst_id"].as_u64().unwrap_or(0) as u32;
                c.group = m["group"].as_str() != Some("no");
                c.src_info = m["src_info"].as_str().unwrap_or("").trim().to_string();
                if action == "rejected" {
                    c.outcome = "rejected".into();
                    out.push(c);
                } else {
                    c.outcome = "active".into();
                    out.push(c.clone());
                    self.active.insert(slot_key, (true, c));
                }
            }
            "end" | "lost" => {
                let Some((is_rf, mut c)) = self.active.remove(&slot_key) else {
                    return;
                };
                if !is_rf {
                    return;
                }
                c.outcome = action.to_string();
                c.duration = m["duration"].as_f64().map(|v| v as f32);
                c.ber = m["ber"].as_f64().map(|v| v as f32);
                c.loss = m["loss"].as_f64().map(|v| v as f32);
                let r = &m["rssi"];
                if let (Some(min), Some(max), Some(ave)) =
                    (r["min"].as_i64(), r["max"].as_i64(), r["ave"].as_i64())
                {
                    c.rssi = Some(Rssi {
                        min: min as i32,
                        max: max as i32,
                        ave: ave as i32,
                    });
                }
                if c.duration.is_none() {
                    c.duration = Some(now.saturating_sub(c.started_at) as f32);
                }
                out.push(c);
            }
            _ => {}
        }
    }
}

fn blank_call(mode: &str, slot: Option<u8>, now: u64) -> Call {
    Call {
        key: String::new(),
        mode: mode.to_string(),
        started_at: now,
        slot,
        src_id: 0,
        src_info: String::new(),
        dst_id: 0,
        group: true,
        outcome: String::new(),
        duration: None,
        ber: None,
        loss: None,
        rssi: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rf_call_start_and_end() {
        let mut t = Tracker::new("b");
        let s = br#"{"DMR":{"timestamp":"x","source":"rf","action":"start","slot":2,"src_id":3100001,"dst_id":91,"group":"yes","src_info":"3100001"}}"#;
        let out = t.feed(s, 100);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].outcome, "active");
        assert_eq!(out[0].slot, Some(2));
        let e = br#"{"DMR":{"timestamp":"x","action":"end","slot":2,"duration":4.2,"ber":0.3,"rssi":{"min":-90,"max":-80,"ave":-85}}}"#;
        let out = t.feed(e, 105);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].key, "b-1");
        assert_eq!(out[0].outcome, "end");
        assert_eq!(out[0].rssi.unwrap().ave, -85);
        assert_eq!(out[0].ber, Some(0.3));
    }

    #[test]
    fn network_calls_are_ignored() {
        let mut t = Tracker::new("b");
        let s = br#"{"DMR":{"source":"network","action":"start","slot":1,"src_id":1,"dst_id":91,"group":"yes"}}"#;
        assert!(t.feed(s, 1).is_empty());
        let e = br#"{"DMR":{"action":"end","slot":1,"duration":2.0,"loss":1.0,"ber":0.0}}"#;
        assert!(t.feed(e, 3).is_empty());
    }

    #[test]
    fn p25_and_rejected() {
        let mut t = Tracker::new("b");
        let s = br#"{"P25":{"source":"rf","action":"start","src_id":1234567,"dst_id":10100,"group":"yes"}}"#;
        assert_eq!(t.feed(s, 1)[0].slot, None);
        let e = br#"{"P25":{"action":"lost","duration":1.5,"ber":12.0}}"#;
        assert_eq!(t.feed(e, 3)[0].outcome, "lost");
        let r = br#"{"DMR":{"source":"rf","action":"rejected","slot":2,"src_id":9,"dst_id":9,"group":"no"}}"#;
        let out = t.feed(r, 4);
        assert_eq!(out[0].outcome, "rejected");
        assert!(!out[0].group);
    }
}

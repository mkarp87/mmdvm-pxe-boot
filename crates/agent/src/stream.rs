//! Two small threads: one reads MMDVM-Host's JSON from the local MQTT broker
//! and turns it into RF calls; the other uploads calls and log lines to the
//! boot server every few seconds. Neither ever blocks the radio programs:
//! the upload queue is capped and drops the oldest lines when full.

use std::thread;
use std::time::Duration;

use dmrboot_core::wire::{ConfigSource, StreamBatch};

use crate::client::{ApiError, Client};
use crate::mqtt::Subscriber;
use crate::rf::Tracker;
use crate::state::Shared;
use crate::sys::{env, now};

/// MQTT topic MMDVM-Host publishes its JSON on (`[MQTT] Name=host`).
const JSON_TOPIC: &str = "host/json";

/// Prefix for call keys: unique per boot *and* per agent start, so a
/// restarted agent never reuses a key the server already has.
fn call_key_prefix() -> String {
    let boot: String = std::fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .ok()
        .map(|s| s.trim().chars().take(8).collect())
        .unwrap_or_default();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    format!("{boot}-{:x}{:x}", std::process::id(), nanos & 0xffff_ffff)
}

pub fn run_mqtt(shared: Shared) {
    let addr = env("DMRBOOT_MQTT", "127.0.0.1:1883");
    let mut tracker = Tracker::new(&call_key_prefix());
    let mut warned = false;
    loop {
        // Only MMDVM images run a broker.
        let mmdvm = shared
            .lock()
            .config
            .as_ref()
            .is_none_or(|c| c.role == dmrboot_core::DeviceRole::Mmdvm);
        if !mmdvm {
            thread::sleep(Duration::from_secs(30));
            continue;
        }
        match Subscriber::connect(&addr, "dmrboot-agent", &[JSON_TOPIC]) {
            Ok(mut sub) => {
                if warned {
                    shared.agent_log("connected to the local MQTT broker");
                    warned = false;
                }
                while let Ok((_topic, payload)) = sub.next() {
                    for c in tracker.feed(&payload, now()) {
                        shared.record_call(c);
                    }
                }
            }
            Err(e) => {
                if !warned {
                    shared.agent_log(format!("local MQTT broker {addr}: {e}; last heard paused"));
                    warned = true;
                }
            }
        }
        thread::sleep(Duration::from_secs(5));
    }
}

pub fn run_uploader(shared: Shared) {
    let url = shared.lock().server_url.clone();
    if url.is_empty() {
        return;
    }
    let client = Client::with_timeout(&url, Duration::from_secs(10));
    let mut backoff = 3u64;
    loop {
        thread::sleep(Duration::from_secs(backoff));
        let batch = {
            let g = shared.lock();
            // Only an approved Pi running server config can upload.
            if g.config_source != ConfigSource::Server
                || (g.outbox_calls.is_empty() && g.outbox_logs.is_empty())
            {
                continue;
            }
            StreamBatch {
                serial: g.id.serial.clone(),
                mac: g.id.mac.clone(),
                calls: g.outbox_calls.iter().cloned().collect(),
                logs: g.outbox_logs.iter().take(500).cloned().collect(),
                dropped_logs: g.dropped_logs,
            }
        };
        match client.stream(&batch) {
            Ok(()) => {
                let mut g = shared.lock();
                // Drop what was sent. New items were only added at the back;
                // the front can only have shrunk if the queue overflowed.
                for c in &batch.calls {
                    if let Some(pos) = g.outbox_calls.iter().position(|q| q == c) {
                        g.outbox_calls.remove(pos);
                    }
                }
                let n = batch.logs.len().min(g.outbox_logs.len());
                let same = g
                    .outbox_logs
                    .front()
                    .zip(batch.logs.first())
                    .is_some_and(|(a, b)| a == b);
                if same {
                    g.outbox_logs.drain(..n);
                }
                g.dropped_logs = g.dropped_logs.saturating_sub(batch.dropped_logs);
                backoff = if g.outbox_logs.is_empty() { 3 } else { 1 };
            }
            Err(ApiError::Refused(code, _)) if code == 403 || code == 404 => backoff = 30,
            Err(_) => backoff = (backoff * 2).min(30),
        }
    }
}

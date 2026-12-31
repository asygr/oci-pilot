//! Per-minute history of what agents report (CPU, memory, disk, network), kept 7 days and
//! saved to data/agent_history.json, so an instance's monitoring page works without the
//! Oracle Cloud Agent (which is gone after a DD reinstall).
use crate::agent::AgentMetrics;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const KEEP_MIN: usize = 7 * 24 * 60;
const SAVE_EVERY: Duration = Duration::from_secs(300);

/// One minute, averaged over the heartbeats in it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Sample {
    /// Unix seconds at the start of the minute.
    pub t: i64,
    pub cpu: f32,
    pub mem: f32,
    pub disk: f32,
    /// Bytes per second.
    pub rx: f64,
    pub tx: f64,
    #[serde(default = "one")]
    pub n: u32,
    /// Heartbeats in this minute that carried a network rate (the first after a start has none).
    #[serde(default)]
    pub nn: u32,
}
fn one() -> u32 {
    1
}

#[derive(Default)]
struct Series {
    samples: VecDeque<Sample>,
    /// Last network counters seen: (time, rx, tx).
    last_net: Option<(i64, u64, u64)>,
}

struct Store {
    agents: HashMap<String, Series>,
    path: PathBuf,
    saved: Instant,
    dirty: bool,
}

static STORE: OnceLock<Mutex<Store>> = OnceLock::new();

fn store() -> &'static Mutex<Store> {
    STORE.get_or_init(|| {
        let path = crate::crypto::data_dir().join("agent_history.json");
        let parsed: HashMap<String, VecDeque<Sample>> = match std::fs::read_to_string(&path) {
            Ok(s) => match serde_json::from_str(&s) {
                Ok(v) => v,
                Err(_) => {
                    crate::backup::preserve_corrupt(&path);
                    HashMap::new()
                }
            },
            Err(_) => HashMap::new(),
        };
        let agents = parsed.into_iter().map(|(id, samples)| (id, Series { samples, last_net: None })).collect();
        Mutex::new(Store { agents, path, saved: Instant::now(), dirty: false })
    })
}

fn pct(used: f64, total: f64) -> f32 {
    if total > 0.0 { ((used / total) * 100.0).clamp(0.0, 100.0) as f32 } else { 0.0 }
}

/// Fold one heartbeat (at unix time `now`) into the agent's history.
fn add(series: &mut Series, now: i64, m: &AgentMetrics) {
    // Counters only go up; a smaller value means the machine rebooted.
    let (rx, tx) = match series.last_net {
        Some((t0, rx0, tx0)) if now > t0 && m.net_rx_bytes >= rx0 && m.net_tx_bytes >= tx0 => {
            let dt = (now - t0) as f64;
            ((m.net_rx_bytes - rx0) as f64 / dt, (m.net_tx_bytes - tx0) as f64 / dt)
        }
        _ => (f64::NAN, f64::NAN),
    };
    series.last_net = Some((now, m.net_rx_bytes, m.net_tx_bytes));
    let s = Sample {
        t: now - now.rem_euclid(60),
        cpu: m.cpu_pct.clamp(0.0, 100.0),
        mem: pct(m.mem_used_mb as f64, m.mem_total_mb as f64),
        disk: pct(m.disk_used_gb as f64, m.disk_total_gb as f64),
        rx: if rx.is_nan() { 0.0 } else { rx },
        tx: if tx.is_nan() { 0.0 } else { tx },
        n: 1,
        nn: u32::from(!rx.is_nan()),
    };
    let has_net = !rx.is_nan();
    match series.samples.back_mut() {
        Some(last) if last.t == s.t => {
            let n = last.n as f32;
            last.cpu = (last.cpu * n + s.cpu) / (n + 1.0);
            last.mem = (last.mem * n + s.mem) / (n + 1.0);
            last.disk = s.disk;
            if has_net {
                let k = last.nn as f64;
                last.rx = (last.rx * k + s.rx) / (k + 1.0);
                last.tx = (last.tx * k + s.tx) / (k + 1.0);
                last.nn += 1;
            }
            last.n += 1;
        }
        Some(last) if last.t > s.t => {} // clock went backwards: drop
        _ => series.samples.push_back(s),
    }
    while series.samples.len() > KEEP_MIN {
        series.samples.pop_front();
    }
}

/// Record a heartbeat; saves to disk off the async worker thread at most every 5 minutes.
pub fn record(agent_id: &str, m: &AgentMetrics) {
    let now = chrono::Utc::now().timestamp();
    let snap = {
        let mut st = store().lock().unwrap_or_else(|e| e.into_inner());
        add(st.agents.entry(agent_id.to_string()).or_default(), now, m);
        st.dirty = true;
        if st.saved.elapsed() >= SAVE_EVERY { take_snapshot(&mut st) } else { None }
    };
    if let Some((path, data)) = snap {
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            rt.spawn_blocking(move || write_snapshot(&path, &data));
        } else {
            write_snapshot(&path, &data);
        }
    }
}

/// Immediately flush dirty history to disk (called on graceful shutdown).
pub fn flush_now() {
    let Some(cell) = STORE.get() else { return };
    let snap = {
        let mut st = cell.lock().unwrap_or_else(|e| e.into_inner());
        take_snapshot(&mut st)
    };
    if let Some((path, data)) = snap {
        write_snapshot(&path, &data);
    }
}

fn take_snapshot(st: &mut Store) -> Option<(PathBuf, HashMap<String, VecDeque<Sample>>)> {
    if !st.dirty {
        return None;
    }
    let data = st.agents.iter().map(|(k, v)| (k.clone(), v.samples.clone())).collect();
    st.saved = Instant::now();
    st.dirty = false;
    Some((st.path.clone(), data))
}

fn write_snapshot(path: &std::path::Path, data: &HashMap<String, VecDeque<Sample>>) {
    if let Ok(j) = serde_json::to_string(data) {
        let _ = crate::crypto::write_secret_file(path, &j);
    }
}

pub fn forget(agent_id: &str) {
    let snap = {
        let mut st = store().lock().unwrap_or_else(|e| e.into_inner());
        st.agents.remove(agent_id);
        st.dirty = true;
        take_snapshot(&mut st)
    };
    if let Some((path, data)) = snap {
        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            rt.spawn_blocking(move || write_snapshot(&path, &data));
        } else {
            write_snapshot(&path, &data);
        }
    }
}

/// Samples newer than `since` (unix seconds), averaged into buckets of `step` seconds.
pub fn query(agent_id: &str, since: i64, step: i64) -> Vec<Sample> {
    let st = store().lock().unwrap_or_else(|e| e.into_inner());
    let Some(series) = st.agents.get(agent_id) else { return vec![] };
    bucket(series.samples.iter().filter(|s| s.t >= since), step.max(60))
}

fn bucket<'a>(it: impl Iterator<Item = &'a Sample>, step: i64) -> Vec<Sample> {
    let mut out: Vec<Sample> = vec![];
    for s in it {
        let t = s.t - s.t.rem_euclid(step);
        match out.last_mut() {
            Some(b) if b.t == t => {
                let n = b.n as f32;
                b.cpu = (b.cpu * n + s.cpu) / (n + 1.0);
                b.mem = (b.mem * n + s.mem) / (n + 1.0);
                b.disk = s.disk;
                if s.nn > 0 {
                    let (k, w) = (b.nn as f64, s.nn as f64);
                    b.rx = (b.rx * k + s.rx * w) / (k + w);
                    b.tx = (b.tx * k + s.tx * w) / (k + w);
                    b.nn += s.nn;
                }
                b.n += 1;
            }
            _ => out.push(Sample { t, n: 1, ..s.clone() }),
        }
    }
    out
}

/// 95th percentile of the per-minute values, as Oracle's idle reclaim rule uses.
pub fn p95(values: &mut [f32]) -> Option<f32> {
    if values.is_empty() {
        return None;
    }
    values.sort_by(|a, b| a.total_cmp(b));
    let i = ((values.len() as f64) * 0.95).ceil() as usize;
    Some(values[i.saturating_sub(1).min(values.len() - 1)])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(cpu: f32, rx: u64) -> AgentMetrics {
        AgentMetrics {
            hostname: "h".into(),
            os: "linux".into(),
            arch: "aarch64".into(),
            public_ip: None,
            cpu_pct: cpu,
            mem_used_mb: 512,
            mem_total_mb: 1024,
            disk_used_gb: 10.0,
            disk_total_gb: 40.0,
            net_rx_bytes: rx,
            net_tx_bytes: 0,
            uptime_sec: 1,
            version: "x".into(),
            ..Default::default()
        }
    }

    #[test]
    fn heartbeats_fold_into_minutes() {
        let mut s = Series::default();
        add(&mut s, 600, &m(10.0, 1000));
        add(&mut s, 615, &m(30.0, 4000)); // 200 B/s
        add(&mut s, 630, &m(20.0, 7000)); // 200 B/s
        assert_eq!(s.samples.len(), 1);
        let a = &s.samples[0];
        assert_eq!((a.t, a.n), (600, 3));
        assert!((a.cpu - 20.0).abs() < 1e-4 && (a.mem - 50.0).abs() < 1e-4 && (a.disk - 25.0).abs() < 1e-4);
        assert!((a.rx - 200.0).abs() < 0.01, "{}", a.rx); // the first beat has no rate and does not count

        add(&mut s, 660, &m(50.0, 100)); // reboot: counter went down, no rate
        assert_eq!(s.samples.len(), 2);
        assert_eq!(s.samples[1].rx, 0.0);
        add(&mut s, 300, &m(1.0, 0)); // clock went back: ignored
        assert_eq!(s.samples.len(), 2);
    }

    #[test]
    fn buckets_and_percentile() {
        let samples: Vec<Sample> = (0..10).map(|i| Sample { t: i * 60, cpu: i as f32, mem: 0.0, disk: 0.0, rx: i as f64, tx: 0.0, n: 1, nn: u32::from(i != 0) }).collect();
        let b = bucket(samples.iter(), 300);
        assert_eq!(b.len(), 2);
        assert_eq!((b[0].t, b[0].cpu, b[1].cpu), (0, 2.0, 7.0));
        assert_eq!(b[0].rx, 2.5); // minutes 1..4; minute 0 had no rate
        let mut v: Vec<f32> = (1..=100).map(|x| x as f32).collect();
        assert_eq!(p95(&mut v), Some(95.0));
        assert_eq!(p95(&mut []), None);
    }

    #[test]
    fn history_is_capped() {
        let mut s = Series::default();
        for i in 0..(KEEP_MIN as i64 + 5) {
            add(&mut s, i * 60, &m(1.0, 0));
        }
        assert_eq!(s.samples.len(), KEEP_MIN);
        assert_eq!(s.samples.front().unwrap().t, 5 * 60);
    }
}

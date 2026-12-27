//! Watches accounts, machines and agents, and reports both ends of every incident (broke / recovered).
//! What it knows is kept in data/patrol.json, so a panel restart neither forgets an open incident
//! nor repeats an alert.
use crate::api::{AppState, instances_for_report};
use crate::automation::{Event, emit};
use crate::config::{AccountConfig, AppConfig, WatchConfig};
use crate::lifecycle;
use crate::notify::Msg;
use crate::oci::{OciClient, blockstore, compute, identity};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

/// Start attempts for a machine that stopped by itself, one per patrol.
const MAX_RESTARTS: u32 = 5;
/// A power action from the panel explains a stop seen this long afterwards (a soft stop takes up to 15 minutes).
const MANUAL_SECS: i64 = 30 * 60;
const AGENT_GRACE_SECS: i64 = 5 * 60;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct MachineRec {
    pub account_id: String,
    pub region: String,
    pub name: String,
    pub state: String,
    pub ip: Option<String>,
    /// Unix time of the last look.
    pub seen: i64,
    /// Unexpected stop in progress since.
    pub down_since: Option<String>,
    pub restarts: u32,
    /// Patrols in a row that did not find it any more.
    pub missing: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AccountRec {
    pub status: String,
    pub bad_count: u32,
    pub alerted: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentRec {
    pub seen: i64,
    pub alerted: bool,
}

/// A machine the egress guard switched off.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GuardStop {
    pub month: String,
    pub account_id: String,
    pub region: String,
    pub instance_id: String,
    pub name: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Memory {
    pub accounts: HashMap<String, AccountRec>,
    pub machines: HashMap<String, MachineRec>,
    pub agents: HashMap<String, AgentRec>,
    /// Instance -> time of the last power action from the panel.
    pub manual: HashMap<String, i64>,
    /// "2026-12:<account or instance>"
    pub egress_alerted: HashSet<String>,
    pub guard_stops: Vec<GuardStop>,
    /// Account -> day of the last trial reminder; rescue task -> day of the last reminder.
    pub reminded: HashMap<String, String>,
    /// DDNS record -> failures in a row.
    pub ddns_fails: HashMap<String, u32>,
    /// Machines the panel has tried to connect by itself. Once each.
    pub auto_onboarded: HashSet<String>,
    pub last_run: Option<String>,
}

static MEM: OnceLock<Mutex<(Memory, PathBuf)>> = OnceLock::new();

pub fn init(data: &Path) {
    let path = data.join("patrol.json");
    let m = std::fs::read_to_string(&path).ok().and_then(|r| serde_json::from_str(&r).ok()).unwrap_or_default();
    let _ = MEM.set(Mutex::new((m, path)));
}

fn cell() -> &'static Mutex<(Memory, PathBuf)> {
    MEM.get_or_init(|| Mutex::new((Memory::default(), PathBuf::new())))
}

/// Look something up.
pub fn read<R>(f: impl FnOnce(&Memory) -> R) -> R {
    f(&cell().lock().unwrap_or_else(|e| e.into_inner()).0)
}

/// Change something, and keep it.
pub fn update<R>(f: impl FnOnce(&mut Memory) -> R) -> R {
    let mut g = cell().lock().unwrap_or_else(|e| e.into_inner());
    let r = f(&mut g.0);
    if !g.1.as_os_str().is_empty()
        && let Ok(j) = serde_json::to_string(&g.0)
    {
        let tmp = g.1.with_extension("json.tmp");
        if std::fs::write(&tmp, j).is_ok() {
            let _ = std::fs::rename(&tmp, &g.1);
        }
    }
    r
}

/// The panel is about to stop, start or rebuild this machine: not an incident.
pub fn mark_manual(instance_id: &str) {
    let now = Utc::now().timestamp();
    update(|m| {
        m.manual.retain(|_, t| now - *t < 7 * 86400);
        m.manual.insert(instance_id.into(), now);
    });
}

pub fn machine(instance_id: &str) -> Option<MachineRec> {
    read(|m| m.machines.get(instance_id).cloned())
}

/// Machines met outside a patrol (instance list, onboarding). Known ones are left alone, so that
/// looking at the list cannot hide a stop from the next patrol.
pub fn observe<'a>(account_id: &str, list: impl Iterator<Item = &'a compute::InstanceInfo>) {
    let new: Vec<_> = read(|m| list.filter(|i| !m.machines.contains_key(&i.id)).map(|i| (i.id.clone(), rec_of(account_id, i))).collect());
    if !new.is_empty() {
        update(|m| m.machines.extend(new));
    }
}

fn rec_of(account_id: &str, i: &compute::InstanceInfo) -> MachineRec {
    MachineRec {
        account_id: account_id.into(),
        region: i.region.clone(),
        name: i.display_name.clone(),
        state: i.lifecycle_state.clone(),
        ip: i.public_ip.clone(),
        seen: Utc::now().timestamp(),
        ..Default::default()
    }
}

#[derive(Debug, PartialEq)]
enum Step {
    Nothing,
    /// Stopped by itself; `start` = switch it on again now.
    Down { start: bool },
    /// Still down: another try.
    Retry,
    GaveUp,
    Recovered,
}

/// One look at a machine. `expected` = the panel (or a running task) is behind whatever happened.
fn step(rec: &mut MachineRec, state: &str, expected: bool, auto_restart: bool) -> Step {
    let before = std::mem::replace(&mut rec.state, state.to_string());
    if expected {
        rec.down_since = None;
        rec.restarts = 0;
        return Step::Nothing;
    }
    match state {
        "RUNNING" => {
            rec.restarts = 0;
            if rec.down_since.take().is_some() { Step::Recovered } else { Step::Nothing }
        }
        "STOPPED" | "STOPPING" => {
            let start = auto_restart && state == "STOPPED";
            if rec.down_since.is_none() {
                if before != "RUNNING" {
                    return Step::Nothing; // it was already off when we first saw it
                }
                rec.down_since = Some(Utc::now().to_rfc3339());
                rec.restarts = u32::from(start);
                return Step::Down { start };
            }
            if !start || rec.restarts > MAX_RESTARTS {
                return Step::Nothing;
            }
            rec.restarts += 1;
            if rec.restarts > MAX_RESTARTS { Step::GaveUp } else { Step::Retry }
        }
        _ => Step::Nothing,
    }
}

/// Did the panel do something to it since we last looked (or so recently that it still counts)?
fn manual_since(mark: Option<i64>, last_seen: i64, now: i64) -> bool {
    mark.is_some_and(|t| t >= last_seen || now - t < MANUAL_SECS)
}

pub fn spawn(state: AppState) {
    let st = state.clone();
    tokio::spawn(async move {
        let mut elapsed: u64 = 0;
        let mut ticks: u64 = 0;
        loop {
            tokio::time::sleep(Duration::from_secs(60)).await;
            ticks += 1;
            crate::api::apply_pending_reset(&st).await;
            // Persist token last-used stamps every 10 minutes.
            if ticks.is_multiple_of(10) {
                let cfg = st.config.read().await;
                let _ = crate::api::save(&st, &cfg).await;
            }
            let every = st.config.read().await.monitor_interval_min;
            elapsed += 1;
            if every == 0 || elapsed < every {
                continue;
            }
            elapsed = 0;
            run(&st).await;
        }
    });
    let st = state.clone();
    tokio::spawn(async move {
        // Let agents call back first, so that these requests leave from the accounts' own machines.
        tokio::time::sleep(Duration::from_secs(60)).await;
        loop {
            crate::api::refresh_plans(&st).await;
            tokio::time::sleep(Duration::from_secs(6 * 3600)).await;
        }
    });
    tokio::spawn(async move {
        // Agents need a moment to call back after a panel restart.
        tokio::time::sleep(Duration::from_secs(180)).await;
        loop {
            check_agents(&state).await;
            remind_rescues(&state).await;
            tokio::time::sleep(Duration::from_secs(60)).await;
        }
    });
}

/// One full round over every account.
pub async fn run(st: &AppState) {
    // "Check now" while the timer's round is under way: one round is enough.
    static BUSY: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let Ok(_one) = BUSY.try_lock() else { return };
    let (accounts, watch) = {
        let c = st.config.read().await;
        (c.accounts.clone(), c.watch.clone())
    };
    let mut down = Vec::new();
    let mut up = Vec::new();
    for acc in accounts {
        remind_trial(&acc).await;
        // Space out accounts instead of probing them back to back.
        tokio::time::sleep(Duration::from_millis(rand::random_range(1000..3000))).await;
        let Ok(client) = OciClient::new(acc.clone()) else { continue };
        let report = identity::health_check(&client).await;
        st.health_history.record(&report).await;
        check_account(&acc, &report).await;
        if report.status == "ALIVE" {
            check_machines(st, &acc, &client, &watch, &mut down, &mut up).await;
        }
    }
    update(|m| m.last_run = Some(Utc::now().to_rfc3339()));
    if !down.is_empty() {
        Msg::bad("实例意外停止", down.join("\n")).link("/compute/instances").send().await;
    }
    if !up.is_empty() {
        Msg::good("实例已恢复运行", up.join("\n")).link("/compute/instances").send().await;
    }
}

async fn remind_trial(acc: &AccountConfig) {
    let today = Utc::now().format("%Y-%m-%d").to_string();
    let key = format!("trial:{}", acc.id);
    if let Some(left) = acc.trial_days_left()
        && left <= 3
        && read(|m| m.reminded.get(&key) != Some(&today))
    {
        update(|m| m.reminded.insert(key, today));
        Msg::warn(format!("{} 试用期剩余 {} 天", acc.label(), left), "到期前请清理非免费规格的实例和存储，否则可能被回收或计费。").link("/monitoring/billing").send().await;
    }
}

/// Alert when an account stops working and when it works again. A single network hiccup is not an outage.
fn account_step(rec: &mut AccountRec, status: &str) -> Option<bool> {
    rec.status = status.to_string();
    if status == "ALIVE" {
        rec.bad_count = 0;
        return std::mem::take(&mut rec.alerted).then_some(true);
    }
    rec.bad_count += 1;
    if !rec.alerted && (status == "AUTH_FAILED" || rec.bad_count >= 2) {
        rec.alerted = true;
        return Some(false);
    }
    None
}

async fn check_account(acc: &AccountConfig, r: &identity::HealthReport) {
    let link = format!("/identity/accounts/{}", acc.id);
    match update(|m| account_step(m.accounts.entry(acc.id.clone()).or_default(), &r.status)) {
        Some(true) => {
            Msg::good(format!("账号 {} 已恢复", acc.label()), "重新可以访问 OCI 接口了。").link(link).send().await;
        }
        Some(false) => {
            emit(Event::new("account_failed", acc, &acc.region).detail(format!("{} — {}", r.status, r.message)));
            let hint = if r.status == "AUTH_FAILED" { "\nAPI 密钥已失效：在账号的「编辑」里换一把新的即可，任务和绑定都会保留。" } else { "" };
            Msg::bad(format!("账号 {} 连不上", acc.label()), format!("{}（{}）：{}{}", acc.region, r.status, r.message, hint)).link(link).send().await;
        }
        None => {}
    }
}

async fn check_machines(st: &AppState, acc: &AccountConfig, client: &OciClient, watch: &WatchConfig, down: &mut Vec<String>, up: &mut Vec<String>) {
    let (list, errs) = instances_for_report(acc, &None).await;
    for i in &list {
        let busy = st.tasks.machine_task(&i.id).await.is_some();
        let now = Utc::now().timestamp();
        let what = update(|m| {
            let mark = m.manual.get(&i.id).copied();
            let rec = m.machines.entry(i.id.clone()).or_insert_with(|| rec_of(&acc.id, i));
            let expected = busy || manual_since(mark, rec.seen, now);
            let fresh = rec_of(&acc.id, i);
            let s = step(rec, &i.lifecycle_state, expected, watch.auto_restart);
            *rec = MachineRec { down_since: rec.down_since.clone(), restarts: rec.restarts, ..fresh };
            s
        });
        let who = format!("{} / {}（{}）", acc.label(), i.display_name, i.region);
        let start = matches!(what, Step::Down { start: true } | Step::Retry);
        let started = if start {
            Some(compute::instance_action(&client.with_region(&i.region), &i.id, "START").await)
        } else {
            None
        };
        match what {
            Step::Nothing => {}
            Step::Recovered => {
                if watch.alert_unexpected_stop || watch.auto_restart {
                    up.push(format!("• {}", who));
                }
            }
            Step::Down { .. } => {
                emit(Event::new("instance_stopped", acc, &i.region).instance(&i.id, &i.display_name).ip(i.public_ip.clone()).detail(format!("状态 {}", i.lifecycle_state)));
                let tail = match started {
                    Some(Ok(_)) => "，已自动开机，等它恢复".to_string(),
                    Some(Err(e)) => format!("，自动开机失败，下次巡检再试：{:#}", e),
                    None if watch.auto_restart => "，关机完成后会自动开机".into(),
                    None => String::new(),
                };
                if watch.alert_unexpected_stop || watch.auto_restart {
                    down.push(format!("• {}{}", who, tail));
                }
            }
            Step::Retry => {}
            Step::GaveUp => down.push(format!("• {} 连续 {} 次自动开机都没有成功，不再尝试，请手动处理", who, MAX_RESTARTS)),
        }
    }
    if watch.auto_onboard {
        connect_new(st, acc, &list).await;
    }
    if errs.is_empty() {
        find_gone(st, acc, client, &list).await;
    }
}

/// Running machines made outside the panel (Oracle console, or there before the import) are connected
/// when the panel holds the very key they were created with. Never by guessing keys.
async fn connect_new(st: &AppState, acc: &AccountConfig, list: &[compute::InstanceInfo]) {
    let (cfg, tried) = (st.config.read().await.clone(), read(|m| m.auto_onboarded.clone()));
    let Ok(server) = crate::agent::public_server_url(cfg.public_url.as_deref()) else { return };
    for i in connectable(&cfg, &tried, list) {
        if crate::agent::hub().online_for(&i.id, i.public_ip.as_deref().unwrap_or("")).await.is_some() || st.tasks.machine_task(&i.id).await.is_some() {
            continue;
        }
        match lifecycle::start_onboard(st, acc, &i.region, &i.id, &i.display_name, Some(server.clone())).await {
            Ok(_) => {
                update(|m| m.auto_onboarded.insert(i.id.clone()));
            }
            Err(e) => tracing::warn!("自动接入 {} 没有开始：{:#}", i.display_name, e),
        }
    }
}

fn connectable<'a>(cfg: &AppConfig, tried: &HashSet<String>, list: &'a [compute::InstanceInfo]) -> Vec<&'a compute::InstanceInfo> {
    list.iter()
        .filter(|i| i.lifecycle_state == "RUNNING" && i.public_ip.is_some() && !tried.contains(&i.id))
        .filter(|i| !cfg.instance_logins.iter().any(|l| l.instance_id == i.id) && !cfg.agents.iter().any(|a| a.instance_id.as_ref() == Some(&i.id)))
        .filter(|i| !crate::logins::launched_with(cfg, i).is_empty())
        .collect()
}

/// Machines the panel still has something for but that no longer exist (terminated in the Oracle
/// console, or reclaimed): clean up after them.
async fn find_gone(st: &AppState, acc: &AccountConfig, client: &OciClient, list: &[compute::InstanceInfo]) {
    let mut known = lifecycle::known_instances(&*st.config.read().await, &acc.id);
    known.extend(read(|m| m.machines.iter().filter(|(_, r)| r.account_id == acc.id).map(|(id, _)| id.clone()).collect::<Vec<_>>()));
    known.retain(|id| !list.iter().any(|i| &i.id == id));
    for id in known {
        let rec = machine(&id).unwrap_or_default();
        let Some(region) = Some(rec.region.clone()).filter(|r| !r.is_empty()).or_else(|| lifecycle::region_of(&id)) else { continue };
        let gone = match blockstore::get_instance(&client.with_region(&region), &id).await {
            Ok(v) => v.get("lifecycleState").and_then(|s| s.as_str()) == Some("TERMINATED"),
            // Oracle answers 404 for "gone" and for "not allowed" alike: believe it the second time.
            Err(e) if format!("{:#}", e).contains("HTTP 404") => update(|m| {
                let r = m.machines.entry(id.clone()).or_insert_with(|| MachineRec { account_id: acc.id.clone(), region: region.clone(), ..Default::default() });
                r.missing += 1;
                r.missing >= 2
            }),
            Err(_) => false,
        };
        if !gone {
            continue;
        }
        let name = if rec.name.is_empty() { format!("…{}", &id[id.len().saturating_sub(8)..]) } else { rec.name.clone() };
        let notes = lifecycle::forget_instance(st, &id, None, "实例已不存在").await;
        let mut body = format!("{}（{}）在面板之外被终止或回收了。", acc.label(), region);
        if !notes.is_empty() {
            body.push_str(&format!("\n已自动清理：\n{}", notes.join("\n")));
        }
        Msg::warn(format!("实例 {} 已不存在", name), body).link("/compute/instances").send().await;
    }
}

async fn check_agents(st: &AppState) {
    let (nodes, accounts, on) = {
        let c = st.config.read().await;
        (c.agents.clone(), c.accounts.clone(), c.watch.alert_agent_offline)
    };
    let now = Utc::now().timestamp();
    for n in &nodes {
        let link = "/compute/agents";
        if crate::agent::hub().is_online(&n.id).await {
            let was = update(|m| std::mem::replace(m.agents.entry(n.id.clone()).or_default(), AgentRec { seen: now, alerted: false }).alerted);
            if was {
                Msg::good(format!("Agent {} 已恢复在线", n.name), "监控和远程命令可以继续使用了。").link(link).send().await;
            }
            continue;
        }
        let rec = read(|m| m.agents.get(&n.id).cloned()).unwrap_or_default();
        if !on || rec.seen == 0 || rec.alerted || now - rec.seen < AGENT_GRACE_SECS {
            continue;
        }
        // A machine that is off, being rebuilt or just restarted from the panel explains it.
        if let Some(iid) = &n.instance_id {
            let off = machine(iid).is_some_and(|m| !m.state.is_empty() && m.state != "RUNNING");
            let manual = read(|m| m.manual.get(iid).is_some_and(|t| now - t < MANUAL_SECS));
            if off || manual || st.tasks.machine_task(iid).await.is_some() {
                continue;
            }
        }
        update(|m| m.agents.entry(n.id.clone()).or_default().alerted = true);
        let since = DateTime::from_timestamp(rec.seen, 0).unwrap_or_default().with_timezone(&crate::automation::bj()).format("%m-%d %H:%M");
        let detail = format!("最后一次上报是 {}（北京时间）。机器可能宕机、断网，或 Agent 被停掉了。", since);
        if let Some(acc) = accounts.iter().find(|a| Some(&a.id) == n.account_id.as_ref()) {
            let rec = n.instance_id.as_deref().and_then(machine).unwrap_or_default();
            let mut ev = Event::new("agent_offline", acc, if rec.region.is_empty() { &acc.region } else { &rec.region }).ip(rec.ip).detail(detail.clone());
            if let Some(iid) = &n.instance_id {
                ev = ev.instance(iid, if rec.name.is_empty() { &n.name } else { &rec.name });
            }
            emit(ev);
        }
        Msg::warn(format!("Agent {} 离线", n.name), detail).link(link).send().await;
    }
}

/// A machine in rescue mode stays off until someone ends it: remind once a day.
async fn remind_rescues(st: &AppState) {
    let today = Utc::now().format("%Y-%m-%d").to_string();
    for t in st.tasks.open_rescues().await {
        let old = t.finished_at.as_deref().and_then(|f| DateTime::parse_from_rfc3339(f).ok()).is_some_and(|f| Utc::now().signed_duration_since(f).num_hours() >= 24);
        let key = format!("rescue:{}", t.id);
        if !old || read(|m| m.reminded.get(&key) == Some(&today)) {
            continue;
        }
        update(|m| m.reminded.insert(key, today.clone()));
        let name = t.params.get("instance_name").and_then(|v| v.as_str()).unwrap_or("");
        Msg::warn(format!("{} 还在救援模式", name), "它的系统盘还挂在救援机上，机器处于关机状态。修好后请点「结束救援」。").link(format!("/compute/tasks?view={}", t.id)).send().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(state: &str) -> MachineRec {
        MachineRec { state: state.into(), ..Default::default() }
    }

    #[test]
    fn only_machines_made_with_our_key_are_connected() {
        let key = crate::sshkeys::generate("k").unwrap();
        let inst = |id: &str, state: &str, keys: &str| -> compute::InstanceInfo {
            serde_json::from_value(serde_json::json!({
                "id": id, "display_name": id, "lifecycle_state": state, "shape": "s", "ocpus": 1.0, "memory_in_gbs": 1.0,
                "availability_domain": "", "region": "r", "time_created": "", "public_ip": "192.0.2.1", "ssh_authorized_keys": keys
            }))
            .unwrap()
        };
        let list = [inst("mine", "RUNNING", &key.public_key), inst("off", "STOPPED", &key.public_key), inst("other", "RUNNING", "ssh-ed25519 AAAAother x"), inst("tried", "RUNNING", &key.public_key), inst("bound", "RUNNING", &key.public_key)];
        let login = serde_json::from_value(serde_json::json!({ "instance_id": "bound", "account_id": "a", "key_id": key.id, "user": "ubuntu", "port": 22, "verified_at": "" })).unwrap();
        let cfg = AppConfig { ssh_keys: vec![key], instance_logins: vec![login], ..Default::default() };
        let got: Vec<&str> = connectable(&cfg, &HashSet::from(["tried".to_string()]), &list).iter().map(|i| i.id.as_str()).collect();
        assert_eq!(got, ["mine"]);
    }

    #[test]
    fn a_stop_caught_halfway_is_still_restarted() {
        let mut r = rec("RUNNING");
        assert_eq!(step(&mut r, "STOPPING", false, true), Step::Down { start: false });
        assert_eq!(step(&mut r, "STOPPED", false, true), Step::Retry);
        assert_eq!(step(&mut r, "STARTING", false, true), Step::Nothing);
        assert_eq!(step(&mut r, "RUNNING", false, true), Step::Recovered);
        assert_eq!(step(&mut r, "RUNNING", false, true), Step::Nothing);
    }

    #[test]
    fn restarts_are_limited_and_reported_once() {
        let mut r = rec("RUNNING");
        assert_eq!(step(&mut r, "STOPPED", false, true), Step::Down { start: true });
        for _ in 1..MAX_RESTARTS {
            assert_eq!(step(&mut r, "STOPPED", false, true), Step::Retry);
        }
        assert_eq!(step(&mut r, "STOPPED", false, true), Step::GaveUp);
        assert_eq!(step(&mut r, "STOPPED", false, true), Step::Nothing);
        // without auto restart: one alert, then silence until it is back
        let mut r = rec("RUNNING");
        assert_eq!(step(&mut r, "STOPPED", false, false), Step::Down { start: false });
        assert_eq!(step(&mut r, "STOPPED", false, false), Step::Nothing);
        assert_eq!(step(&mut r, "RUNNING", false, false), Step::Recovered);
    }

    #[test]
    fn what_the_panel_did_is_no_incident() {
        let mut r = rec("RUNNING");
        assert_eq!(step(&mut r, "STOPPING", true, true), Step::Nothing);
        assert_eq!(step(&mut r, "STOPPED", false, true), Step::Nothing);
        assert_eq!(step(&mut rec(""), "STOPPED", false, true), Step::Nothing);
        // a stop ordered between two patrols that are hours apart
        assert!(manual_since(Some(1000), 900, 1000 + 3 * 3600));
        assert!(manual_since(Some(1000), 1100, 1500));
        assert!(!manual_since(Some(1000), 1100, 1000 + 3 * 3600));
        assert!(!manual_since(None, 0, 0));
    }

    #[test]
    fn accounts_alert_once_each_way() {
        let mut r = AccountRec::default();
        assert_eq!(account_step(&mut r, "ERROR"), None);
        assert_eq!(account_step(&mut r, "ERROR"), Some(false));
        assert_eq!(account_step(&mut r, "AUTH_FAILED"), None);
        assert_eq!(account_step(&mut r, "ALIVE"), Some(true));
        assert_eq!(account_step(&mut r, "ALIVE"), None);
        assert_eq!(account_step(&mut r, "AUTH_FAILED"), Some(false));
    }
}

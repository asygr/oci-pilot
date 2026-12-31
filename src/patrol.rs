//! What the panel remembers about accounts, machines and agents, kept in data/patrol.json.
//! Nothing in here calls Oracle: accounts and machines are noted when the user looks at them, agents
//! report by themselves.
use crate::api::AppState;
use crate::automation::{Event, emit};
use crate::config::AccountConfig;
use crate::notify::Msg;
use crate::oci::compute;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

/// A power action from the panel explains an agent's silence for this long (a soft stop takes up to 15 minutes).
const MANUAL_SECS: i64 = 30 * 60;
const AGENT_GRACE_SECS: i64 = 5 * 60;

/// A machine as it was when somebody last looked.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct MachineRec {
    pub account_id: String,
    pub region: String,
    pub name: String,
    pub state: String,
    pub ip: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentRec {
    pub seen: i64,
    pub alerted: bool,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Memory {
    /// Accounts whose key Oracle refused.
    pub refused: HashSet<String>,
    pub machines: HashMap<String, MachineRec>,
    pub agents: HashMap<String, AgentRec>,
    /// Instance -> time of the last power action from the panel.
    pub manual: HashMap<String, i64>,
    /// Account -> day of the last trial reminder; rescue task -> day of the last reminder.
    pub reminded: HashMap<String, String>,
}

static MEM: OnceLock<Mutex<(Memory, PathBuf)>> = OnceLock::new();

pub fn init(data: &Path) {
    let path = data.join("patrol.json");
    let m = match std::fs::read_to_string(&path) {
        Ok(r) => match serde_json::from_str(&r) {
            Ok(v) => v,
            Err(_) => {
                crate::backup::preserve_corrupt(&path);
                Memory::default()
            }
        },
        Err(_) => Memory::default(),
    };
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
        let _ = crate::crypto::write_secret_file(&g.1, &j);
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

/// Machines somebody just looked at. `all` = this is everything the account has.
pub fn observe(account_id: &str, list: &[compute::InstanceInfo], all: bool) {
    update(|m| {
        if all {
            m.machines.retain(|id, r| r.account_id != account_id || list.iter().any(|i| &i.id == id));
        }
        for i in list {
            let rec = MachineRec { account_id: account_id.into(), region: i.region.clone(), name: i.display_name.clone(), state: i.lifecycle_state.clone(), ip: i.public_ip.clone() };
            m.machines.insert(i.id.clone(), rec);
        }
    });
}

/// Oracle refused this account's key: the key is gone or the account is suspended. Nothing but a
/// request by the user goes to it until one gets through again.
pub fn given_up(account_id: &str) -> bool {
    read(|m| m.refused.contains(account_id))
}

/// Oracle just refused the key.
pub async fn refused(acc: &AccountConfig) {
    // An account that is still being added is reported by the form.
    let known = match crate::notify::config() {
        Some(c) => {
            let cfg = c.read().await;
            cfg.accounts.iter().any(|a| a.id == acc.id && a.fingerprint == acc.fingerprint)
        }
        None => false,
    };
    if !known || given_up(&acc.id) || !update(|m| m.refused.insert(acc.id.clone())) {
        return;
    }
    let detail = "Oracle 拒绝了这个账号的密钥（HTTP 401）。先登录 Oracle 控制台：能登录就是密钥失效，在「编辑」里换一把即可；登录不了，多半是账号被停用了。面板不会再自动访问它。";
    emit(Event::new("account_failed", acc, &acc.region).detail(detail));
    let msg = Msg::bad(format!("账号 {} 连不上", acc.label()), detail).link(format!("/identity/accounts/{}", acc.id));
    tokio::spawn(async move { msg.send().await });
}

/// A request got through.
pub fn accepted(account_id: &str) {
    if given_up(account_id) {
        update(|m| m.refused.remove(account_id));
        crate::cache::invalidate(account_id);
    }
}

/// Housekeeping once a minute. Local only: no request leaves the panel from here.
pub fn spawn(state: AppState) {
    tokio::spawn(async move {
        let mut ticks: u64 = 0;
        loop {
            tokio::time::sleep(Duration::from_secs(60)).await;
            ticks += 1;
            crate::api::apply_pending_reset(&state).await;
            // Persist token last-used stamps every 10 minutes (only if touched).
            if ticks.is_multiple_of(10) && crate::api::has_token_touches() {
                let mut cfg = state.config.write().await;
                if crate::api::flush_token_touches(&mut cfg) {
                    let _ = crate::api::save(&state, &cfg).await;
                }
            }
            // Agents need a moment to call back after a panel restart.
            if ticks > 2 {
                check_agents(&state).await;
                remind_rescues(&state).await;
                let accounts = state.config.read().await.accounts.clone();
                for acc in &accounts {
                    remind_trial(acc).await;
                }
            }
        }
    });
}

/// From the expiry date noted earlier.
async fn remind_trial(acc: &AccountConfig) {
    let today = Utc::now().format("%Y-%m-%d").to_string();
    let key = format!("trial:{}", acc.id);
    if let Some(left) = acc.trial_days_left()
        && left <= 3
        && !given_up(&acc.id)
        && read(|m| m.reminded.get(&key) != Some(&today))
    {
        update(|m| m.reminded.insert(key, today));
        Msg::warn(format!("{} 试用期剩余 {} 天", acc.label(), left), "到期前请清理非免费规格的实例和存储，否则可能被回收或计费。").link("/monitoring/billing").send().await;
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

    #[test]
    fn machines_are_noted_when_looked_at() {
        let inst = |id: &str, state: &str| -> compute::InstanceInfo {
            serde_json::from_value(serde_json::json!({
                "id": id, "display_name": id, "lifecycle_state": state, "shape": "s", "ocpus": 1.0, "memory_in_gbs": 1.0,
                "availability_domain": "", "region": "r", "time_created": ""
            }))
            .unwrap()
        };
        observe("obs", &[inst("obs-1", "RUNNING"), inst("obs-2", "RUNNING")], true);
        observe("obs", &[inst("obs-1", "STOPPED")], false);
        assert_eq!(machine("obs-1").unwrap().state, "STOPPED");
        assert!(machine("obs-2").is_some(), "one region says nothing about the others");
        observe("obs", &[inst("obs-1", "STOPPED")], true);
        assert!(machine("obs-2").is_none(), "gone from the full list");
    }
}

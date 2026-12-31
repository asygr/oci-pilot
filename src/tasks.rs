//! Generic persisted background tasks: IP hunting, rescue mode, and one-off jobs with a log.
use crate::config::AccountConfig;
use crate::notify::Msg;
use crate::oci::{OciClient, blockstore, compute, network, publicip};
use anyhow::{Context, Result};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::RwLock;
use tokio::task::JoinHandle;
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskView {
    pub id: String,
    /// IP_HUNT | RESCUE | RESCUE_EXIT | RESCUE_KEY | AGENT_INSTALL | REINSTALL | REIMAGE | ONBOARD
    pub kind: String,
    pub title: String,
    pub account_id: String,
    pub account_name: String,
    pub region: String,
    pub status: String, // RUNNING | SUCCEEDED | FAILED | STOPPED
    pub attempts: u64,
    pub started_at: String,
    #[serde(default)]
    pub finished_at: Option<String>,
    #[serde(default)]
    pub next_run_at: Option<String>,
    #[serde(default)]
    pub last_error: Option<String>,
    #[serde(default)]
    pub result: Value,
    pub params: Value,
    #[serde(default)]
    pub logs: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HuntParams {
    pub instance_id: String,
    #[serde(default)]
    pub instance_name: String,
    pub cidrs: Vec<String>,
    #[serde(default = "d_max")]
    pub max_attempts: u64,
    #[serde(default = "d_interval")]
    pub interval_sec: u64,
}
fn d_max() -> u64 {
    50
}
fn d_interval() -> u64 {
    30
}

struct Entry {
    view: TaskView,
    handle: Option<JoinHandle<()>>,
}

#[derive(Clone)]
pub struct TaskManager {
    tasks: Arc<RwLock<HashMap<String, Entry>>>,
    path: PathBuf,
}

impl Default for TaskManager {
    fn default() -> Self {
        let path = crate::crypto::data_dir().join("tasks.json");
        let mut map = HashMap::new();
        if let Ok(raw) = fs::read_to_string(&path) {
            match serde_json::from_str::<Vec<TaskView>>(&raw) {
                Ok(list) => {
                    for v in list {
                        map.insert(v.id.clone(), Entry { view: v, handle: None });
                    }
                }
                Err(_) => crate::backup::preserve_corrupt(&path),
            }
        }
        Self { tasks: Arc::new(RwLock::new(map)), path }
    }
}

fn push_log(v: &mut TaskView, msg: impl Into<String>) {
    v.logs.push(format!("[{}] {}", Utc::now().format("%m-%d %H:%M:%S"), msg.into()));
    if v.logs.len() > 200 {
        let drop = v.logs.len() - 200;
        v.logs.drain(0..drop);
    }
}

impl TaskManager {
    async fn persist(&self) {
        const MAX_FINISHED_TASKS: usize = 200;
        let list: Vec<TaskView> = {
            let mut g = self.tasks.write().await;
            let snap: Vec<TaskView> = g.values().map(|e| e.view.clone()).collect();
            let mut finished: Vec<(String, String)> = snap
                .iter()
                .filter(|v| v.status != "RUNNING" && !left_open(&snap, v))
                .map(|v| (v.id.clone(), v.finished_at.clone().unwrap_or_else(|| v.started_at.clone())))
                .collect();
            if finished.len() > MAX_FINISHED_TASKS {
                finished.sort_by(|a, b| b.1.cmp(&a.1));
                for (id, _) in finished.into_iter().skip(MAX_FINISHED_TASKS) {
                    g.remove(&id);
                }
            }
            g.values().map(|e| e.view.clone()).collect()
        };
        if let Ok(j) = serde_json::to_string_pretty(&list) {
            let _ = crate::crypto::write_secret_file(&self.path, &j);
        }
    }

    pub async fn list(&self) -> Vec<TaskView> {
        let mut v: Vec<TaskView> = self.tasks.read().await.values().map(|e| e.view.clone()).collect();
        v.sort_by(|a, b| b.started_at.cmp(&a.started_at));
        v
    }

    pub async fn get(&self, id: &str) -> Option<TaskView> {
        self.tasks.read().await.get(id).map(|e| e.view.clone())
    }

    async fn update(&self, id: &str, f: impl FnOnce(&mut TaskView)) {
        if let Some(e) = self.tasks.write().await.get_mut(id) {
            f(&mut e.view);
        }
    }

    pub async fn stop(&self, id: &str) -> Result<()> {
        {
            let mut g = self.tasks.write().await;
            let e = g.get_mut(id).context("任务不存在")?;
            if let Some(h) = e.handle.take() {
                h.abort();
            }
            if e.view.status == "RUNNING" {
                e.view.status = "STOPPED".into();
                e.view.next_run_at = None;
                e.view.finished_at = Some(Utc::now().to_rfc3339());
                push_log(&mut e.view, "任务已手动停止");
            }
        }
        self.persist().await;
        Ok(())
    }

    pub async fn delete(&self, id: &str) -> Result<()> {
        if let Some(mut e) = self.tasks.write().await.remove(id)
            && let Some(h) = e.handle.take() {
                h.abort();
            }
        self.persist().await;
        Ok(())
    }

    /// Pick up every task that was RUNNING when the process stopped. Those that cannot be continued
    /// are closed, and the user hears about it: a machine may be waiting half-way.
    pub async fn resume_all(&self, st: &crate::api::AppState) {
        let accounts = st.config.read().await.accounts.clone();
        let running: Vec<TaskView> = self.tasks.read().await.values().filter(|e| e.view.status == "RUNNING").map(|e| e.view.clone()).collect();
        for v in running {
            let acc = accounts.iter().find(|a| a.id == v.account_id).cloned();
            let note = "服务重启，任务自动恢复";
            match (v.kind.as_str(), acc) {
                ("IP_HUNT", Some(acc)) => {
                    self.update(&v.id, |t| push_log(t, note)).await;
                    self.spawn_hunt_loop(v.id.clone(), acc, v.region.clone());
                }
                ("ONBOARD", Some(acc)) if serde_json::from_value::<crate::lifecycle::Onboard>(v.params.clone()).is_ok() => {
                    let Ok(p) = serde_json::from_value(v.params.clone()) else { continue };
                    self.update(&v.id, |t| push_log(t, note)).await;
                    self.run_job(&v.id, crate::lifecycle::onboard_job(st.clone(), acc, v.region.clone(), p)).await;
                }
                ("REIMAGE", Some(acc)) if serde_json::from_value::<crate::lifecycle::Reimage>(v.params.clone()).is_ok() => {
                    let Ok(p) = serde_json::from_value(v.params.clone()) else { continue };
                    self.update(&v.id, |t| push_log(t, note)).await;
                    self.run_job(&v.id, crate::lifecycle::reimage_job(st.clone(), acc, v.region.clone(), p)).await;
                }
                ("REINSTALL", Some(acc)) if v.result.get("installing").is_some() => {
                    self.update(&v.id, |t| push_log(t, note)).await;
                    self.run_job(&v.id, crate::reinstall::resume_job(st.clone(), acc, v.params.clone(), v.result.clone())).await;
                }
                _ => {
                    let disk_out = v.kind.starts_with("RESCUE") && v.result.get("boot_volume_id").is_some();
                    let why = if disk_out {
                        "面板重启打断了任务，系统盘可能还挂在救援机上：请点「结束救援」装回去"
                    } else {
                        "面板重启打断了任务，请重新发起"
                    };
                    self.update(&v.id, |t| {
                        t.status = "FAILED".into();
                        t.last_error = Some(why.into());
                        t.finished_at = Some(Utc::now().to_rfc3339());
                        push_log(t, why);
                    })
                    .await;
                    Msg::bad(format!("{} 被中断", v.title), why).link(task_link(&v.id)).send().await;
                }
            }
        }
        self.persist().await;
    }

    pub async fn start_hunt(&self, acc: AccountConfig, region: String, p: HuntParams) -> Result<TaskView> {
        anyhow::ensure!(!p.cidrs.is_empty(), "至少填写一个目标网段");
        for c in &p.cidrs {
            let net = c.split('/').next().unwrap_or("");
            anyhow::ensure!(net.parse::<std::net::Ipv4Addr>().is_ok(), "无效网段: {}", c);
        }
        let running = self.tasks.read().await.values().any(|e| {
            e.view.status == "RUNNING" && e.view.kind == "IP_HUNT" && e.view.params.get("instance_id").and_then(Value::as_str) == Some(&p.instance_id)
        });
        anyhow::ensure!(!running, "这台实例已有正在运行的刷 IP 任务");

        let id = Uuid::new_v4().to_string();
        let mut view = TaskView {
            id: id.clone(),
            kind: "IP_HUNT".into(),
            title: format!("刷 IP · {}", if p.instance_name.is_empty() { &p.instance_id } else { &p.instance_name }),
            account_id: acc.id.clone(),
            account_name: acc.label(),
            region: region.clone(),
            status: "RUNNING".into(),
            attempts: 0,
            started_at: Utc::now().to_rfc3339(),
            finished_at: None,
            next_run_at: None,
            last_error: None,
            result: Value::Null,
            params: serde_json::to_value(&p)?,
            logs: vec![],
        };
        push_log(&mut view, format!("目标网段：{}；最多 {} 次，间隔 {} 秒", p.cidrs.join(", "), p.max_attempts, p.interval_sec));
        self.tasks.write().await.insert(id.clone(), Entry { view: view.clone(), handle: None });
        self.spawn_hunt_loop(id, acc, region);
        self.persist().await;
        Ok(view)
    }

    fn spawn_hunt_loop(&self, id: String, acc: AccountConfig, region: String) {
        let me = self.clone();
        let id2 = id.clone();
        let handle = tokio::spawn(async move {
            let Some(view) = me.get(&id2).await else { return };
            let Ok(p) = serde_json::from_value::<HuntParams>(view.params.clone()) else { return };
            let base = match OciClient::new(acc.clone()) {
                Ok(c) => c.with_region(&region),
                Err(e) => {
                    me.update(&id2, |t| {
                        t.status = "FAILED".into();
                        t.finished_at = Some(Utc::now().to_rfc3339());
                        t.last_error = Some(format!("{:#}", e));
                    })
                    .await;
                    me.persist().await;
                    Msg::bad(format!("刷 IP 任务没能启动：{}", p.instance_name), format!("{:#}", e)).link(task_link(&id2)).send().await;
                    return;
                }
            };
            let mut attempts = view.attempts;
            let mut consecutive_err = 0;
            while attempts < p.max_attempts {
                if me.get(&id2).await.map(|v| v.status != "RUNNING").unwrap_or(true) {
                    return;
                }
                attempts += 1;
                let client = crate::lifecycle::fresh(&base).await;
                match network::change_public_ip(&client, &p.instance_id).await {
                    Ok(r) => {
                        consecutive_err = 0;
                        let hit = p.cidrs.iter().find(|c| publicip::ipv4_in_cidr(&r.new_ip, c)).cloned();
                        me.update(&id2, |t| {
                            t.attempts = attempts;
                            t.last_error = None;
                            t.result = json!({ "ip": r.new_ip, "hit": hit });
                            push_log(t, format!("#{} 新 IP {}{}", attempts, r.new_ip, if hit.is_some() { " ✅ 命中" } else { "" }));
                        })
                        .await;
                        if let Some(c) = hit {
                            me.update(&id2, |t| {
                                t.status = "SUCCEEDED".into();
                                t.next_run_at = None;
                                t.finished_at = Some(Utc::now().to_rfc3339());
                            })
                            .await;
                            me.persist().await;
                            crate::lifecycle::ip_changed(&client, &p.instance_id, Some(&p.instance_name), r.old_ip.as_deref(), Some(&r.new_ip), &format!("刷 IP 命中 {}", c), true, false).await;
                            Msg::good(
                                "刷 IP 命中 🎯",
                                format!("账号: {} ({})\n实例: {}\n新 IP: `{}`\n命中网段: {}\n尝试次数: {}", acc.label(), region, p.instance_name, r.new_ip, c, attempts),
                            )
                            .link(task_link(&id2))
                            .send()
                            .await;
                            return;
                        }
                    }
                    Err(e) => {
                        consecutive_err += 1;
                        let msg = format!("{:#}", e);
                        me.update(&id2, |t| {
                            t.attempts = attempts;
                            t.last_error = Some(msg.clone());
                            push_log(t, format!("#{} 失败：{}", attempts, msg));
                        })
                        .await;
                        if consecutive_err >= 5 {
                            me.update(&id2, |t| {
                                t.status = "FAILED".into();
                                t.next_run_at = None;
                                t.finished_at = Some(Utc::now().to_rfc3339());
                                push_log(t, "连续 5 次失败，任务停止");
                            })
                            .await;
                            me.persist().await;
                            crate::automation::kick_ddns(&acc.id);
                            Msg::bad(format!("刷 IP 失败：{}", p.instance_name), format!("连续 5 次出错，任务已停止。最后的错误：{}", msg)).link(task_link(&id2)).send().await;
                            return;
                        }
                    }
                }
                let wait = p.interval_sec.max(10) + rand::random::<u64>() % 5 + if consecutive_err > 0 { 30 * consecutive_err } else { 0 };
                me.update(&id2, |t| t.next_run_at = Some((Utc::now() + chrono::Duration::seconds(wait as i64)).to_rfc3339())).await;
                me.persist().await;
                tokio::time::sleep(std::time::Duration::from_secs(wait)).await;
            }
            me.update(&id2, |t| {
                t.status = "FAILED".into();
                t.next_run_at = None;
                t.finished_at = Some(Utc::now().to_rfc3339());
                push_log(t, format!("已达到最大尝试次数 {}，未命中目标网段", p.max_attempts));
            })
            .await;
            me.persist().await;
            // The address did change on the way: DNS has to follow the one it ended up with.
            let last = me.get(&id2).await.and_then(|t| t.result.get("ip").and_then(Value::as_str).map(String::from));
            crate::lifecycle::ip_changed(&base, &p.instance_id, Some(&p.instance_name), None, last.as_deref(), "刷 IP 结束（未命中）", true, false).await;
            Msg::warn(
                "刷 IP 未命中",
                format!("实例 {} 已尝试 {} 次仍未命中目标网段，当前 IP：{}", p.instance_name, p.max_attempts, last.as_deref().unwrap_or("无")),
            )
            .link(task_link(&id2))
            .send()
            .await;
        });
        let me = self.clone();
        tokio::spawn(async move {
            if let Some(e) = me.tasks.write().await.get_mut(&id) {
                e.handle = Some(handle);
            }
        });
    }

    /// Rescue mode: move the boot volume of a (broken) instance onto a helper instance
    /// as a data disk ("enter"), or put it back and boot the instance ("exit").
    pub async fn start_rescue(&self, acc: AccountConfig, region: String, p: RescueParams) -> Result<TaskView> {
        anyhow::ensure!(p.mode == "enter" || p.mode == "exit", "mode 只能是 enter / exit");
        if p.mode == "enter" {
            anyhow::ensure!(p.helper_id != p.instance_id, "救援机不能是故障实例本身");
        } else {
            anyhow::ensure!(p.boot_volume_id.is_some() && p.attachment_id.is_some(), "缺少救援记录（引导卷 / 挂载 ID）");
        }
        match self.machine_task(&p.instance_id).await {
            Some(t) if p.mode == "enter" || t != RESCUE_OPEN => anyhow::bail!("这台机器正在进行「{}」，请等它结束再操作", t),
            _ => {}
        }
        let id = Uuid::new_v4().to_string();
        let view = TaskView {
            id: id.clone(),
            kind: if p.mode == "enter" { "RESCUE".into() } else { "RESCUE_EXIT".into() },
            title: format!("{} · {}", if p.mode == "enter" { "进入救援" } else { "结束救援" }, p.instance_name),
            account_id: acc.id.clone(),
            account_name: acc.label(),
            region: region.clone(),
            status: "RUNNING".into(),
            attempts: 0,
            started_at: Utc::now().to_rfc3339(),
            finished_at: None,
            next_run_at: None,
            last_error: None,
            result: Value::Null,
            params: serde_json::to_value(&p)?,
            logs: vec![],
        };
        self.tasks.write().await.insert(id.clone(), Entry { view: view.clone(), handle: None });
        self.persist().await;
        let me = self.clone();
        let id2 = id.clone();
        let handle = tokio::spawn(async move {
            crate::patrol::mark_manual(&p.instance_id);
            let res = async {
                let c = OciClient::new(acc.clone())?.with_region(&region);
                if p.mode == "enter" {
                    rescue_enter(&me, &id2, &c, &p, true).await
                } else {
                    rescue_exit(&me, &id2, &c, &p).await
                }
            }
            .await;
            if res.is_ok() && p.mode == "exit" {
                crate::patrol::mark_manual(&p.instance_id);
                me.mark_restored(&p.instance_id).await;
            }
            me.finish(&id2, res).await;
        });
        if let Some(e) = self.tasks.write().await.get_mut(&id) {
            e.handle = Some(handle);
        }
        Ok(view)
    }

    /// Run a one-off job as a task with logs, e.g. installing an agent or reinstalling an OS.
    /// Refuses a second RUNNING job of the same kind on the same instance.
    pub async fn start_job<F, Fut>(&self, kind: &str, title: String, acc: &AccountConfig, region: String, params: Value, f: F) -> Result<TaskView>
    where
        F: FnOnce(TaskCtx) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<Value>> + Send + 'static,
    {
        let inst = params.get("instance_id").and_then(Value::as_str).map(String::from);
        let busy = self.tasks.read().await.values().any(|e| {
            e.view.status == "RUNNING" && e.view.kind == kind && inst.is_some() && e.view.params.get("instance_id").and_then(Value::as_str) == inst.as_deref()
        });
        anyhow::ensure!(!busy, "这台实例已有一个同类任务在进行中");
        let id = Uuid::new_v4().to_string();
        let view = TaskView {
            id: id.clone(),
            kind: kind.into(),
            title,
            account_id: acc.id.clone(),
            account_name: acc.label(),
            region,
            status: "RUNNING".into(),
            attempts: 0,
            started_at: Utc::now().to_rfc3339(),
            finished_at: None,
            next_run_at: None,
            last_error: None,
            result: Value::Null,
            params,
            logs: vec![],
        };
        self.tasks.write().await.insert(id.clone(), Entry { view: view.clone(), handle: None });
        self.persist().await;
        self.run_job(&id, f).await;
        Ok(view)
    }

    /// The working part of a job whose task already exists (new, or resumed after a restart).
    async fn run_job<F, Fut>(&self, id: &str, f: F)
    where
        F: FnOnce(TaskCtx) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<Value>> + Send + 'static,
    {
        let me = self.clone();
        let id2 = id.to_string();
        let handle = tokio::spawn(async move {
            let res = f(TaskCtx { mgr: me.clone(), id: id2.clone() }).await;
            me.finish(&id2, res).await;
        });
        if let Some(e) = self.tasks.write().await.get_mut(id) {
            e.handle = Some(handle);
        }
    }

    /// Close a job and say how it went. What it recorded so far survives a failure.
    async fn finish(&self, id: &str, res: Result<Value>) {
        let ok = res.is_ok();
        self.update(id, |t| {
            t.finished_at = Some(Utc::now().to_rfc3339());
            match res {
                Ok(v) => {
                    t.status = "SUCCEEDED".into();
                    t.result = v;
                }
                Err(e) => {
                    t.status = "FAILED".into();
                    t.last_error = Some(format!("{:#}", e));
                    push_log(t, format!("❌ {:#}", e));
                }
            }
        })
        .await;
        self.persist().await;
        let Some(v) = self.get(id).await else { return };
        // "[12-26 08:00:00] text" -> "text"
        let last = v.logs.last().map(|l| l.split_once("] ").map(|x| x.1).unwrap_or(l).to_string()).unwrap_or_default();
        let msg = if ok { Msg::good(format!("{} 完成", v.title), last) } else { Msg::bad(format!("{} 失败", v.title), last) };
        msg.link(task_link(id)).send().await;
    }

    async fn log(&self, id: &str, msg: impl Into<String>) {
        let m = msg.into();
        self.update(id, |t| push_log(t, m)).await;
        self.persist().await;
    }
}

/// Handle a job uses to write to its task log.
pub struct TaskCtx {
    mgr: TaskManager,
    id: String,
}

pub fn task_link(id: &str) -> String {
    format!("/compute/tasks?view={}", id)
}

/// What `machine_task` answers for a machine whose boot volume is out for repair.
pub const RESCUE_OPEN: &str = "救援模式";

fn on(t: &TaskView, instance_id: &str) -> bool {
    t.params.get("instance_id").and_then(Value::as_str) == Some(instance_id)
}

/// Did this task leave the boot volume off its instance?
fn left_open(all: &[TaskView], t: &TaskView) -> bool {
    matches!(t.kind.as_str(), "RESCUE" | "RESCUE_KEY")
        && t.status != "RUNNING"
        && t.result.get("boot_volume_id").and_then(Value::as_str).is_some_and(|v| !v.is_empty())
        && t.result.get("restored").is_none()
        && !all.iter().any(|x| x.kind == "RESCUE_EXIT" && x.status == "SUCCEEDED" && x.started_at > t.started_at && x.params.get("instance_id") == t.params.get("instance_id"))
}

impl TaskManager {
    /// The task that has this machine down or its disk apart right now, if any.
    pub async fn machine_task(&self, instance_id: &str) -> Option<String> {
        let all = self.list().await;
        let busy = |t: &&TaskView| t.status == "RUNNING" && on(t, instance_id) && (t.kind.starts_with("RESCUE") || matches!(t.kind.as_str(), "REIMAGE" | "REINSTALL"));
        if let Some(t) = all.iter().find(busy) {
            return Some(t.title.clone());
        }
        all.iter().any(|t| on(t, instance_id) && left_open(&all, t)).then(|| RESCUE_OPEN.into())
    }

    /// Rescues nobody has ended yet.
    pub async fn open_rescues(&self) -> Vec<TaskView> {
        let all = self.list().await;
        all.iter().filter(|t| left_open(&all, t)).cloned().collect()
    }

    /// The boot volume is back: whatever took it off is settled.
    pub(crate) async fn mark_restored(&self, instance_id: &str) {
        for e in self.tasks.write().await.values_mut().filter(|e| on(&e.view, instance_id) && e.view.result.get("boot_volume_id").is_some()) {
            e.view.result["restored"] = json!(true);
        }
        self.persist().await;
    }

    /// Recorded as soon as it is known, so 「结束救援」 can put the disk back even if the task
    /// dies half-way (error, stopped by the user, panel restart).
    async fn set_result(&self, id: &str, v: Value) {
        self.update(id, |t| t.result = v).await;
        self.persist().await;
    }
}

impl TaskCtx {
    pub async fn rescue_enter(&self, c: &OciClient, p: &RescueParams) -> Result<()> {
        rescue_enter(&self.mgr, &self.id, c, p, false).await.map(|_| ())
    }

    /// Undo `rescue_enter`, however far it got, and boot the instance.
    pub async fn rescue_restore(&self, c: &OciClient, p: &RescueParams) -> Result<()> {
        let r = self.mgr.get(&self.id).await.map(|t| t.result).unwrap_or_default();
        let field = |k: &str| r.get(k).and_then(Value::as_str).map(String::from);
        if field("boot_volume_id").is_none() {
            // Failed before the disk was touched: the machine may just be stopped.
            let st = state_of(&blockstore::get_instance(c, &p.instance_id).await?);
            if st != "RUNNING" {
                stop_and_wait(&self.mgr, &self.id, c, &p.instance_id, &p.instance_name).await?;
                compute::instance_action(c, &p.instance_id, "START").await?;
            }
            return Ok(());
        }
        let p = RescueParams { mode: "exit".into(), boot_volume_id: field("boot_volume_id"), attachment_id: field("attachment_id"), ..p.clone() };
        rescue_exit(&self.mgr, &self.id, c, &p).await?;
        self.mgr.set_result(&self.id, serde_json::json!({ "restored": true })).await;
        Ok(())
    }

    pub async fn log(&self, msg: impl Into<String>) {
        self.mgr.log(&self.id, msg).await;
    }

    /// Progress the task can be resumed from.
    pub async fn result(&self) -> Value {
        self.mgr.get(&self.id).await.map(|t| t.result).unwrap_or_default()
    }

    pub async fn set_result(&self, v: Value) {
        self.mgr.set_result(&self.id, v).await;
    }

    pub async fn stop_machine(&self, c: &OciClient, instance_id: &str, name: &str) -> Result<()> {
        stop_and_wait(&self.mgr, &self.id, c, instance_id, name).await
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RescueParams {
    /// "enter" | "exit"
    pub mode: String,
    pub instance_id: String,
    #[serde(default)]
    pub instance_name: String,
    pub helper_id: String,
    #[serde(default)]
    pub helper_name: String,
    /// exit only
    #[serde(default)]
    pub boot_volume_id: Option<String>,
    /// exit only: volume attachment of the boot volume on the helper
    #[serde(default)]
    pub attachment_id: Option<String>,
}

pub(crate) async fn wait_for<F, Fut>(what: &str, timeout_s: u64, mut check: F) -> Result<()>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<bool>>,
{
    let start = std::time::Instant::now();
    loop {
        if check().await.unwrap_or(false) {
            return Ok(());
        }
        anyhow::ensure!(start.elapsed().as_secs() < timeout_s, "等待{}超时（{} 秒）", what, timeout_s);
        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
    }
}

fn state_of(v: &Value) -> String {
    v.get("lifecycleState").and_then(Value::as_str).unwrap_or("").to_string()
}

async fn stop_and_wait(me: &TaskManager, id: &str, c: &OciClient, inst: &str, name: &str) -> Result<()> {
    let st = state_of(&blockstore::get_instance(c, inst).await?);
    if st == "STOPPED" {
        return Ok(());
    }
    me.log(id, format!("关闭实例 {}（当前 {}）", name, st)).await;
    if st == "RUNNING" {
        compute::instance_action(c, inst, "SOFTSTOP").await?;
    }
    let soft = wait_for("实例关机", 240, || async { Ok(state_of(&blockstore::get_instance(c, inst).await?) == "STOPPED") }).await;
    if soft.is_err() {
        me.log(id, "软关机超时，改为强制关机").await;
        compute::instance_action(c, inst, "STOP").await?;
        wait_for("实例关机", 300, || async { Ok(state_of(&blockstore::get_instance(c, inst).await?) == "STOPPED") }).await?;
    }
    me.log(id, "实例已停止").await;
    Ok(())
}

async fn rescue_enter(me: &TaskManager, id: &str, c: &OciClient, p: &RescueParams, manual: bool) -> Result<Value> {
    let target = blockstore::get_instance(c, &p.instance_id).await?;
    let helper = blockstore::get_instance(c, &p.helper_id).await?;
    let ad = target.get("availabilityDomain").and_then(Value::as_str).unwrap_or("").to_string();
    anyhow::ensure!(
        helper.get("availabilityDomain").and_then(Value::as_str) == Some(ad.as_str()),
        "救援机必须和故障实例在同一个可用域（{}）",
        crate::oci::short_ad(&ad)
    );
    anyhow::ensure!(state_of(&helper) == "RUNNING", "救援机需要处于运行状态");

    stop_and_wait(me, id, c, &p.instance_id, &p.instance_name).await?;

    let att = blockstore::boot_attachment_of(c, &p.instance_id, &ad).await?;
    let bv = att.get("bootVolumeId").and_then(Value::as_str).unwrap_or("").to_string();
    let att_id = att.get("id").and_then(Value::as_str).unwrap_or("").to_string();
    let result = |va: &str| serde_json::json!({ "boot_volume_id": bv, "attachment_id": va, "helper_id": p.helper_id, "helper_name": p.helper_name });
    me.set_result(id, result("")).await;
    me.log(id, format!("分离引导卷 {}", &bv[bv.len().saturating_sub(10)..])).await;
    blockstore::detach_boot_volume(c, &att_id).await?;
    wait_for("引导卷分离", 300, || async { Ok(state_of(&blockstore::get_boot_attachment(c, &att_id).await?) == "DETACHED") }).await?;
    me.log(id, "引导卷已分离").await;

    me.log(id, format!("把引导卷作为数据盘挂到救援机 {}", p.helper_name)).await;
    let va = blockstore::attach_volume(c, &p.helper_id, &bv, false).await?;
    let va_id = va.get("id").and_then(Value::as_str).unwrap_or("").to_string();
    me.set_result(id, result(&va_id)).await;
    wait_for("挂载到救援机", 300, || async { Ok(state_of(&blockstore::get_volume_attachment(c, &va_id).await?) == "ATTACHED") }).await?;
    if !manual {
        me.log(id, "已挂载").await;
        return Ok(result(&va_id));
    }
    me.log(
        id,
        "✅ 已挂载。SSH 登录救援机后执行 lsblk 找到新磁盘（通常是 /dev/sdb），例如：sudo mkdir -p /mnt/rescue && sudo mount /dev/sdb1 /mnt/rescue。修复完成后先 umount，再在面板点「结束救援」",
    )
    .await;
    Ok(result(&va_id))
}

async fn rescue_exit(me: &TaskManager, id: &str, c: &OciClient, p: &RescueParams) -> Result<Value> {
    let bv = p.boot_volume_id.clone().unwrap_or_default();
    let va_id = p.attachment_id.clone().unwrap_or_default();
    // Empty when the volume never got as far as the helper.
    if !va_id.is_empty() {
        me.log(id, format!("从救援机 {} 卸载磁盘（请确认已在救援机内 umount）", p.helper_name)).await;
        let cur = blockstore::get_volume_attachment(c, &va_id).await;
        if cur.as_ref().map(|v| state_of(v) != "DETACHED").unwrap_or(false) {
            blockstore::detach_volume(c, &va_id).await?;
            wait_for("从救援机卸载", 300, || async { Ok(state_of(&blockstore::get_volume_attachment(c, &va_id).await?) == "DETACHED") }).await?;
        }
        me.log(id, "已从救援机卸载").await;
    }
    stop_and_wait(me, id, c, &p.instance_id, &p.instance_name).await?;
    let ad = blockstore::get_instance(c, &p.instance_id).await?.get("availabilityDomain").and_then(Value::as_str).unwrap_or("").to_string();
    if blockstore::boot_attachment_of(c, &p.instance_id, &ad).await.is_err() {
        me.log(id, "把引导卷装回原实例").await;
        let ba = blockstore::attach_boot_volume(c, &p.instance_id, &bv).await?;
        let ba_id = ba.get("id").and_then(Value::as_str).unwrap_or("").to_string();
        wait_for("引导卷装回", 300, || async { Ok(state_of(&blockstore::get_boot_attachment(c, &ba_id).await?) == "ATTACHED") }).await?;
    }
    me.log(id, "引导卷已装回，正在开机").await;
    compute::instance_action(c, &p.instance_id, "START").await?;
    me.log(id, "✅ 已发送开机指令，救援结束").await;
    Ok(serde_json::json!({ "done": true }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(kind: &str, status: &str, at: &str, result: Value) -> TaskView {
        serde_json::from_value(json!({
            "id": at, "kind": kind, "title": kind, "account_id": "a", "account_name": "a", "region": "r", "status": status, "attempts": 0,
            "started_at": at, "params": { "instance_id": "i" }, "result": result
        }))
        .unwrap()
    }

    #[test]
    fn a_rescue_stays_open_until_the_disk_is_back() {
        let enter = t("RESCUE", "SUCCEEDED", "1", json!({ "boot_volume_id": "v" }));
        assert!(left_open(std::slice::from_ref(&enter), &enter));
        // an attempt to end it that failed changes nothing
        let failed = [enter.clone(), t("RESCUE_EXIT", "FAILED", "2", Value::Null)];
        assert!(left_open(&failed, &enter));
        let done = [enter.clone(), t("RESCUE_EXIT", "SUCCEEDED", "3", json!({ "done": true }))];
        assert!(!left_open(&done, &enter));
        // stopped before the disk was touched / put back by the task itself
        let early = t("RESCUE", "FAILED", "1", Value::Null);
        assert!(!left_open(std::slice::from_ref(&early), &early));
        let own = t("RESCUE_KEY", "FAILED", "1", json!({ "boot_volume_id": "v", "restored": true }));
        assert!(!left_open(std::slice::from_ref(&own), &own));
    }
}

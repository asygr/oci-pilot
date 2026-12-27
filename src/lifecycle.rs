//! What happens around a machine from birth to end, so that no step leaves the next one hanging:
//! launched -> reachable, login bound, agent reporting; IP changed -> DNS, workflows, message;
//! system disk swapped -> login and agent again; terminated -> nothing left pointing at it.
use crate::api::{ApiError, ApiResult, AppState, RegionQ, client_in, find_account, save};
use crate::automation::{Event, emit, kick_ddns};
use crate::config::{AccountConfig, AgentNodeConfig, AppConfig, WfAction};
use crate::logins::{self, LoginReq, Machine};
use crate::notify::{self, Msg};
use crate::oci::{OciClient, blockstore, compute, storage};
use crate::patrol;
use crate::remote::Ssh;
use crate::tasks::{TaskCtx, TaskView};
use anyhow::{Context, Result, bail, ensure};
use axum::extract::{Path, Query, State};
use axum::routing::post;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

static STATE: OnceLock<AppState> = OnceLock::new();

/// Lets jobs that only know an account (the grabber) hand a machine over to the panel.
pub fn init(st: AppState) {
    let _ = STATE.set(st);
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/accounts/{id}/instances/{inst_id}/onboard", post(onboard_now))
        .route("/accounts/{id}/instances/{inst_id}/reimage", post(reimage).get(reimage_options))
}

/// The same client with the account's current key and proxy: a job may outlive several of them.
pub async fn fresh(c: &OciClient) -> OciClient {
    let Some(cfg) = notify::config() else { return c.clone() };
    let now = cfg.read().await.accounts.iter().find(|a| a.id == c.account.id).cloned();
    match now {
        Some(a) if a.private_key_pem != c.account.private_key_pem || a.fingerprint != c.account.fingerprint || a.user != c.account.user || a.proxy != c.account.proxy => {
            OciClient::new(a).map(|n| n.with_region(&c.region)).unwrap_or_else(|_| c.clone())
        }
        _ => c.clone(),
    }
}

/// "ocid1.instance.oc1.eu-frankfurt-1.xxxx" -> "eu-frankfurt-1" (the oldest regions use short codes).
pub fn region_of(ocid: &str) -> Option<String> {
    match ocid.split('.').nth(3)? {
        "iad" => Some("us-ashburn-1".into()),
        "phx" => Some("us-phoenix-1".into()),
        r if r.matches('-').count() >= 2 => Some(r.into()),
        _ => None,
    }
}

/// Refuse to touch a machine whose disk is being worked on.
pub async fn ensure_free(st: &AppState, instance_id: &str) -> Result<()> {
    if let Some(t) = st.tasks.machine_task(instance_id).await {
        bail!("这台机器正在进行「{}」，请等它结束（或到后台任务里处理）再操作", t);
    }
    Ok(())
}

// ------------------------------------------------------------ public IP changed

/// Everything that depends on a machine's public address follows. `quiet` = the caller reports it
/// itself; `chained` = caused by an ip_changed workflow, which must not trigger itself again.
#[allow(clippy::too_many_arguments)]
pub async fn ip_changed(c: &OciClient, instance_id: &str, name: Option<&str>, old: Option<&str>, new: Option<&str>, how: &str, quiet: bool, chained: bool) {
    let name = match name.filter(|n| !n.is_empty() && *n != instance_id) {
        Some(n) => n.to_string(),
        None => name_of(c, instance_id).await,
    };
    patrol::update(|m| {
        if let Some(r) = m.machines.get_mut(instance_id) {
            r.ip = new.map(String::from);
        }
    });
    kick_ddns();
    let detail = format!("{}：{} → {}", how, old.unwrap_or("无"), new.unwrap_or("无公网 IP"));
    if !chained {
        emit(Event::new("ip_changed", &c.account, &c.region).instance(instance_id, &name).ip(new.map(String::from)).detail(detail.clone()));
    }
    if !quiet {
        let link = format!("/compute/instances/{}/{}", c.account.id, instance_id);
        let msg = Msg::info(format!("{} 的公网 IP 已更换", name), format!("{}（{}）\n{}", c.account.label(), c.region, detail)).link(link);
        tokio::spawn(async move { msg.send().await });
    }
}

pub async fn name_of(c: &OciClient, instance_id: &str) -> String {
    if let Some(r) = patrol::machine(instance_id).filter(|r| !r.name.is_empty()) {
        return r.name;
    }
    let got = blockstore::get_instance(c, instance_id).await.ok();
    got.as_ref().and_then(|v| v.get("displayName")).and_then(Value::as_str).map(String::from).unwrap_or_else(|| format!("…{}", &instance_id[instance_id.len().saturating_sub(8)..]))
}

// ------------------------------------------------------------ the machine is gone

/// Instances of an account that something in the config points at.
pub fn known_instances(cfg: &AppConfig, account_id: &str) -> Vec<String> {
    let mut out: Vec<String> = cfg.instance_logins.iter().filter(|l| l.account_id == account_id).map(|l| l.instance_id.clone()).collect();
    out.extend(cfg.agents.iter().filter(|a| a.account_id.as_deref() == Some(account_id)).filter_map(|a| a.instance_id.clone()));
    out.extend(cfg.automation.ddns_records.iter().filter(|r| r.account_id == account_id && r.enabled).map(|r| r.instance_id.clone()));
    for w in &cfg.automation.workflows {
        out.extend(w.actions.iter().filter_map(target_of).filter(|t| t.account_id == account_id).map(|t| t.instance_id.clone()));
    }
    out.retain(|i| i.starts_with("ocid1.instance."));
    out.sort();
    out.dedup();
    out
}

fn target_of(a: &WfAction) -> Option<&crate::config::InstanceRef> {
    match a {
        WfAction::Power { target, .. } | WfAction::ChangeIp { target } => target.as_ref(),
        _ => None,
    }
}

/// Take a machine out of the config. Returns what was done, and the agent nodes that went with it.
fn forget_in(cfg: &mut AppConfig, instance_id: &str, volume_id: Option<&str>, why: &str) -> (Vec<String>, Vec<String>) {
    let mut notes = Vec::new();
    let logins = cfg.instance_logins.len();
    cfg.instance_logins.retain(|l| l.instance_id != instance_id);
    if cfg.instance_logins.len() != logins {
        notes.push("• 登录绑定（密钥仍在密钥库）".to_string());
    }
    let agents: Vec<String> = cfg.agents.iter().filter(|a| a.instance_id.as_deref() == Some(instance_id)).map(|a| a.id.clone()).collect();
    if !agents.is_empty() {
        cfg.agents.retain(|a| !agents.contains(&a.id));
        notes.push("• Agent 节点".into());
    }
    for a in cfg.accounts.iter_mut().filter(|a| a.exit_via.as_deref() == Some(instance_id)) {
        a.exit_via = None;
        notes.push(format!("• 账号 {} 的指定出口，已改回自动", a.label()));
    }
    // The domain is worth keeping: it only needs another machine to point at.
    for r in cfg.automation.ddns_records.iter_mut().filter(|r| r.instance_id == instance_id && r.enabled) {
        r.enabled = false;
        r.last_result = Some(format!("已暂停：{}，请改绑到其他机器", why));
        notes.push(format!("• 动态域名 {} 已暂停，它仍指向旧 IP，请改绑到其他机器", r.fqdn));
    }
    for w in cfg.automation.workflows.iter_mut() {
        if w.enabled && w.actions.iter().filter_map(target_of).any(|t| t.instance_id == instance_id) {
            w.enabled = false;
            w.last_result = Some(format!("已停用：动作的目标{}", why));
            notes.push(format!("• 工作流「{}」已停用", w.name));
        }
    }
    if let Some(v) = volume_id {
        let n = cfg.automation.snapshots.len();
        cfg.automation.snapshots.retain(|p| p.volume_id != v);
        if cfg.automation.snapshots.len() != n {
            notes.push("• 引导卷的定时快照策略（已有备份仍保留）".into());
        }
    }
    (notes, agents)
}

/// Nothing may keep pointing at a machine that no longer exists.
pub async fn forget_instance(st: &AppState, instance_id: &str, volume_id: Option<&str>, why: &str) -> Vec<String> {
    let (mut notes, agents) = {
        let mut cfg = st.config.write().await;
        let r = forget_in(&mut cfg, instance_id, volume_id, why);
        if !r.0.is_empty() {
            let _ = save(st, &cfg).await;
        }
        r
    };
    for a in agents {
        crate::agent::drop_node(&a).await;
    }
    for t in st.tasks.open_rescues().await.iter().filter(|t| t.params.get("instance_id").and_then(Value::as_str) == Some(instance_id)) {
        let helper = t.params.get("helper_name").and_then(Value::as_str).unwrap_or("");
        notes.push(format!("• 它的系统盘还挂在救援机 {} 上，不再需要的话请到「引导卷」删除", helper));
        st.tasks.mark_restored(instance_id).await;
    }
    for t in st.tasks.list().await {
        if t.status == "RUNNING" && t.params.get("instance_id").and_then(Value::as_str) == Some(instance_id) {
            let _ = st.tasks.stop(&t.id).await;
            notes.push(format!("• 停止任务「{}」", t.title));
        }
    }
    for j in st.grabber.list_jobs().await {
        let on_it = j.request.as_ref().and_then(|r| r.existing_instance()) == Some(instance_id);
        if on_it && matches!(j.status.as_str(), "RUNNING" | "QUEUED") {
            let _ = st.grabber.stop_job(&j.id).await;
            notes.push(format!("• 停止升配抢机「{}」", j.display_name));
        }
    }
    patrol::update(|m| {
        m.machines.remove(instance_id);
        m.manual.remove(instance_id);
        m.guard_stops.retain(|g| g.instance_id != instance_id);
    });
    notes
}

/// Terminate, then clean up. The boot volume has to be looked up while the instance still has one.
pub async fn terminate(st: &AppState, c: &OciClient, instance_id: &str, preserve: bool) -> Result<Vec<String>> {
    if let Some(t) = st.tasks.machine_task(instance_id).await.filter(|t| t != crate::tasks::RESCUE_OPEN) {
        bail!("这台机器正在进行「{}」，请先在后台任务里停止它", t);
    }
    let inst = blockstore::get_instance(c, instance_id).await?;
    let ad = inst.get("availabilityDomain").and_then(Value::as_str).unwrap_or("");
    let volume = if preserve { None } else { blockstore::boot_attachment_of(c, instance_id, ad).await.ok() };
    let volume = volume.as_ref().and_then(|a| a.get("bootVolumeId")).and_then(Value::as_str);
    patrol::mark_manual(instance_id);
    compute::terminate_instance(c, instance_id, preserve).await?;
    Ok(forget_instance(st, instance_id, volume, "实例已终止").await)
}

// ------------------------------------------------------------ a machine is born

/// Agent identity prepared before launch and baked into cloud-init. It becomes a node only once the
/// instance exists, so jobs that never succeed leave nothing behind.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentSeed {
    pub server: String,
    pub token: String,
}

impl AgentSeed {
    pub fn new(server_url: Option<&str>) -> Result<Self> {
        Ok(Self { server: crate::agent::public_server_url(server_url)?, token: hex::encode(crate::crypto::random_bytes::<24>()) })
    }
}

/// cloud-init user data running the user's own script and the agent installer.
pub fn user_data(script: Option<&str>, seed: Option<&AgentSeed>) -> Option<String> {
    let own = script.map(str::trim).filter(|s| !s.is_empty());
    let agent = seed.map(|s| format!("#!/bin/bash\n{}", crate::agent::install_script(&s.server, &s.token, true)));
    match (own, agent) {
        (None, None) => None,
        (Some(s), None) => Some(s.to_string()),
        (None, Some(a)) => Some(a),
        // Already a multi-part document: leave it alone, the agent is installed over SSH afterwards.
        (Some(s), Some(_)) if s.to_ascii_lowercase().starts_with("content-type:") || s.to_ascii_lowercase().starts_with("mime-version:") => Some(s.to_string()),
        (Some(s), Some(a)) => {
            let kind = if s.starts_with("#cloud-config") {
                "text/cloud-config"
            } else if s.starts_with("#include") {
                "text/x-include-url"
            } else {
                "text/x-shellscript"
            };
            let own = if kind == "text/x-shellscript" && !s.starts_with("#!") { format!("#!/bin/bash\n{}", s) } else { s.to_string() };
            const B: &str = "==OCIPILOT==";
            let part = |kind: &str, text: &str| format!("--{B}\nContent-Type: {kind}; charset=\"utf-8\"\n\n{}\n", text.trim_end());
            Some(format!(
                "Content-Type: multipart/mixed; boundary=\"{B}\"\nMIME-Version: 1.0\n\n{}{}--{B}--\n",
                part(kind, &own),
                part("text/x-shellscript", &a)
            ))
        }
    }
}

/// An instance was just created by the panel: give its agent a node and follow the machine until it
/// can be used. Called by the grabber and by 「创建实例」.
pub async fn launched(account: &AccountConfig, region: &str, instance_id: &str, name: &str, seed: Option<&AgentSeed>) {
    let Some(st) = STATE.get() else { return };
    patrol::mark_manual(instance_id);
    if let Some(s) = seed {
        let mut cfg = st.config.write().await;
        if !cfg.agents.iter().any(|a| a.token == s.token) {
            cfg.agents.push(AgentNodeConfig {
                id: uuid::Uuid::new_v4().to_string(),
                name: name.to_string(),
                account_id: Some(account.id.clone()),
                token: s.token.clone(),
                created_at: chrono::Utc::now().to_rfc3339(),
                instance_id: Some(instance_id.to_string()),
            });
            let _ = save(st, &cfg).await;
        }
    }
    if let Err(e) = start_onboard(st, account, region, instance_id, name, seed.map(|s| s.server.clone())).await {
        tracing::warn!("接入新机器 {} 失败：{:#}", name, e);
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Onboard {
    pub instance_id: String,
    pub instance_name: String,
    /// Panel address for the agent; None = no agent wanted.
    #[serde(default)]
    pub server: Option<String>,
}

pub async fn start_onboard(st: &AppState, acc: &AccountConfig, region: &str, iid: &str, name: &str, server: Option<String>) -> Result<TaskView> {
    let p = Onboard { instance_id: iid.into(), instance_name: name.into(), server };
    st.tasks.start_job("ONBOARD", format!("接入新机器 · {}", name), acc, region.into(), serde_json::to_value(&p)?, onboard_job(st.clone(), acc.clone(), region.into(), p)).await
}

pub fn onboard_job(st: AppState, acc: AccountConfig, region: String, p: Onboard) -> impl FnOnce(TaskCtx) -> futures_boxed::BoxFut + Send + 'static {
    move |ctx| {
        Box::pin(async move {
            let c = OciClient::new(acc.clone())?.with_region(&region);
            let out = settle(&ctx, &st, &c, &acc, &p, true).await?;
            Ok(out)
        })
    }
}

pub mod futures_boxed {
    pub type BoxFut = std::pin::Pin<Box<dyn Future<Output = anyhow::Result<serde_json::Value>> + Send>>;
}

/// Wait until the machine runs, the panel can log in and the agent (when wanted) reports.
/// `launched_key_only`: unless a login is bound, only the key it was created with can work.
async fn settle(ctx: &TaskCtx, st: &AppState, c: &OciClient, acc: &AccountConfig, p: &Onboard, launched_key_only: bool) -> Result<Value> {
    let iid = p.instance_id.as_str();
    ctx.log("等待机器启动并分到公网 IP…").await;
    let begin = Instant::now();
    let mut running_since: Option<Instant> = None;
    let inst = loop {
        ensure!(begin.elapsed() < Duration::from_secs(1200), "20 分钟了机器还没有启动完成，请到实例页查看状态");
        let c = fresh(c).await;
        if let Ok(l) = compute::list_instances_enriched(&c).await {
            match l.into_iter().find(|i| i.id == iid) {
                Some(i) if i.lifecycle_state == "RUNNING" => {
                    let since = *running_since.get_or_insert_with(Instant::now);
                    if i.public_ip.is_some() || since.elapsed() > Duration::from_secs(90) {
                        break i;
                    }
                }
                Some(i) if i.lifecycle_state == "TERMINATING" => bail!("机器在启动过程中被终止了"),
                _ => {}
            }
        }
        tokio::time::sleep(Duration::from_secs(10)).await;
    };
    patrol::observe(&acc.id, std::iter::once(&inst));
    let mut m = Machine::of(&acc.id, &inst);
    ctx.log(format!("机器已运行，公网 IP：{}", if m.ip.is_empty() { "无" } else { &m.ip })).await;

    let c0 = fresh(c).await;
    if is_windows(&c0, iid).await {
        ready(acc, c, &m, "Windows 机器请用远程桌面登录");
        ctx.log(format!("✅ {} 已运行（{}）。这是 Windows，请用远程桌面登录，不走 SSH", m.name, m.ip)).await;
        return Ok(json!({ "ip": m.ip }));
    }

    let cands = {
        let cfg = st.config.read().await;
        let bound = cfg.instance_logins.iter().any(|l| l.instance_id == iid);
        if launched_key_only && !bound { logins::launched_with(&cfg, &inst) } else { logins::candidates(&cfg, &inst, &LoginReq::default()).unwrap_or_default() }
    };
    let can_ssh = !cands.is_empty() && !m.ip.is_empty();
    if !can_ssh && p.server.is_none() {
        ready(acc, c, &m, "面板没有登录私钥");
        let why = if m.ip.is_empty() { "它没有公网 IP" } else { "面板里没有这把密钥的私钥" };
        ctx.log(format!("✅ {} 已运行（{}）。{}，面板不能登录它；可以在实例的「连接」里补上私钥", m.name, m.ip, why)).await;
        return Ok(json!({ "ip": m.ip }));
    }
    ctx.log(if can_ssh { "等待系统初始化，尝试登录…" } else { "面板没有它的私钥，等待 Agent 自己连上来…" }).await;

    let begin = Instant::now();
    let mut login: Option<(Ssh, crate::config::InstanceLogin, Instant)> = None;
    let mut agent = p.server.is_none();
    let mut last_err = String::new();
    loop {
        if !agent && crate::agent::hub().online_for(iid, &m.ip).await.is_some() {
            agent = true;
            ctx.log("Agent 已上线").await;
        }
        if can_ssh && login.is_none() {
            match logins::connect(st, &m, cands.clone()).await {
                Ok((ssh, l)) => {
                    ctx.log(format!("可以登录了：ssh -p {} {}@{}，已绑定到这台机器", l.port, l.user, m.ip)).await;
                    login = Some((ssh, l, Instant::now()));
                }
                Err(e) => last_err = format!("{:#}", e),
            }
        }
        if agent && (login.is_some() || !can_ssh) {
            break;
        }
        // cloud-init should have installed the agent by now; do it ourselves.
        if let (false, Some((ssh, _, at)), Some(server)) = (agent, &login, &p.server)
            && at.elapsed() > Duration::from_secs(240)
        {
            ctx.log("Agent 没有随开机装上，改为登录上去安装…").await;
            crate::reinstall::install_agent(ctx, st, ssh, server, &m).await.context("能登录了，但 Agent 没有装上")?;
            agent = true;
            continue;
        }
        if begin.elapsed() > Duration::from_secs(1200) {
            if login.is_none() && can_ssh {
                bail!("机器在运行，但 20 分钟内登录不上（{}）。请确认安全列表放通了 22 端口：{}", m.ip, last_err);
            }
            bail!("机器在运行，但 Agent 20 分钟内没有连上面板，可以在实例菜单里重新「安装 Agent」");
        }
        tokio::time::sleep(Duration::from_secs(15)).await;
        if begin.elapsed().as_secs() % 120 < 16
            && let Ok(l) = compute::list_instances_enriched(&fresh(c).await).await
            && let Some(i) = l.into_iter().find(|i| i.id == iid)
        {
            m.ip = i.public_ip.unwrap_or_default();
        }
    }
    let how = login.as_ref().map(|(_, l, _)| if l.port == 22 { format!("ssh {}@{}", l.user, m.ip) } else { format!("ssh -p {} {}@{}", l.port, l.user, m.ip) });
    ready(acc, c, &m, how.as_deref().unwrap_or("Agent 已上线"));
    let tail = if p.server.is_some() { "，Agent 已上线" } else { "" };
    ctx.log(format!("✅ {} 可以使用了：{}{}", m.name, how.as_deref().unwrap_or(&m.ip), tail)).await;
    Ok(json!({ "ip": m.ip, "user": login.as_ref().map(|(_, l, _)| l.user.clone()), "agent": p.server.is_some(), "verified": true }))
}

fn ready(acc: &AccountConfig, c: &OciClient, m: &Machine, detail: &str) {
    emit(Event::new("machine_ready", acc, &c.region).instance(&m.instance_id, &m.name).ip(Some(m.ip.clone()).filter(|i| !i.is_empty())).detail(detail));
    kick_ddns();
}

async fn is_windows(c: &OciClient, iid: &str) -> bool {
    current_os(c, iid).await.is_some_and(|(os, _)| os.contains("Windows"))
}

/// The system the machine was created with, as Oracle knows it (a DD reinstall does not change it).
async fn current_os(c: &OciClient, iid: &str) -> Option<(String, String)> {
    let i = blockstore::get_instance(c, iid).await.ok()?;
    let id = i.get("imageId").and_then(Value::as_str).or_else(|| i.pointer("/sourceDetails/imageId").and_then(Value::as_str))?;
    blockstore::image_os(c, id).await.ok().filter(|(os, _)| !os.is_empty())
}

#[derive(Deserialize, Default)]
struct OnboardReq {
    #[serde(default)]
    install_agent: bool,
    #[serde(default)]
    server_url: Option<String>,
}

/// 「重新接入」: run the same steps again, e.g. after opening port 22.
async fn onboard_now(State(st): State<AppState>, Path((id, iid)): Path<(String, String)>, Query(q): Query<RegionQ>, Json(r): Json<OnboardReq>) -> ApiResult<TaskView> {
    let acc = find_account(&st, &id).await?;
    let c = client_in(&st, &id, &q.region).await?;
    let server = if r.install_agent { Some(crate::agent::public_server_url(r.server_url.as_deref())?) } else { None };
    let name = name_of(&c, &iid).await;
    Ok(Json(start_onboard(&st, &acc, &c.region, &iid, &name, server).await?))
}

// ------------------------------------------------------------ system disk swap

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Reimage {
    #[serde(default)]
    pub instance_id: String,
    #[serde(default)]
    pub instance_name: String,
    /// image | backup | volume
    pub source: String,
    pub source_id: String,
    #[serde(default)]
    pub source_name: String,
    /// image only
    #[serde(default)]
    pub boot_volume_gb: Option<i64>,
    /// Delete the previous boot volume once the new system has been reached.
    #[serde(default)]
    pub drop_old: bool,
    #[serde(default)]
    pub install_agent: bool,
    #[serde(default)]
    pub server_url: Option<String>,
}

/// Oracle replaces a system disk with an image only within one Linux distribution.
fn can_switch(now: &str, want: &str) -> bool {
    now == want && !now.contains("Windows")
}

/// Images this machine can be switched to: Oracle only allows other versions of the same system.
async fn reimage_options(State(st): State<AppState>, Path((id, iid)): Path<(String, String)>, Query(q): Query<RegionQ>) -> ApiResult<Value> {
    let c = client_in(&st, &id, &q.region).await?;
    let inst = blockstore::get_instance(&c, &iid).await?;
    let shape = inst.get("shape").and_then(Value::as_str).unwrap_or("");
    let os = current_os(&c, &iid).await;
    let (name, version) = os.clone().unwrap_or_default();
    if name.contains("Windows") {
        return Ok(Json(json!({ "os": name, "version": version, "images": [] })));
    }
    let mut images = compute::list_images(&c, shape, os.as_ref().map(|o| o.0.as_str())).await?;
    images.retain(|i| os.is_none() || i.operating_system == name);
    let own = blockstore::list_custom_images(&c).await.unwrap_or_default();
    let own: Vec<_> = own.into_iter().filter(|i| i.lifecycle_state == "AVAILABLE" && (os.is_none() || i.operating_system == name)).collect();
    Ok(Json(json!({ "os": name, "version": version, "images": images, "custom": own })))
}

async fn reimage(State(st): State<AppState>, Path((id, iid)): Path<(String, String)>, Query(q): Query<RegionQ>, Json(mut p): Json<Reimage>) -> ApiResult<TaskView> {
    let c = client_in(&st, &id, &q.region).await?;
    if !matches!(p.source.as_str(), "image" | "backup" | "volume") || p.source_id.trim().is_empty() {
        return Err(ApiError(anyhow::anyhow!("请选择新系统盘的来源")));
    }
    ensure_free(&st, &iid).await?;
    let inst = blockstore::get_instance(&c, &iid).await?;
    let text = |k: &str| inst.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    if p.source == "image"
        && let (Some((now, _)), Ok((want, _))) = (current_os(&c, &iid).await, blockstore::image_os(&c, &p.source_id).await)
        && !can_switch(&now, &want)
    {
        return Err(ApiError(anyhow::anyhow!("Oracle 只允许换成同一种系统的镜像（现在是 {}，所选是 {}）；要换成其他系统请用「DD 重装系统」", now, want)));
    }
    if p.source == "volume" {
        let v = blockstore::get_boot_volume(&c, &p.source_id).await?;
        if v.get("availabilityDomain").and_then(Value::as_str) != Some(text("availabilityDomain").as_str()) {
            return Err(ApiError(anyhow::anyhow!("这块引导卷和机器不在同一个可用域，不能直接换上")));
        }
    }
    p.server_url = if p.install_agent { Some(crate::agent::public_server_url(p.server_url.as_deref())?) } else { None };
    p.instance_id = iid;
    p.instance_name = text("displayName");
    let acc = c.account.clone();
    let what = if p.source == "image" { "重装系统" } else { "换系统盘" };
    let job = reimage_job(st.clone(), acc.clone(), c.region.clone(), p.clone());
    Ok(Json(st.tasks.start_job("REIMAGE", format!("{} · {}", what, p.instance_name), &acc, c.region.clone(), serde_json::to_value(&p)?, job).await?))
}

pub fn reimage_job(st: AppState, acc: AccountConfig, region: String, p: Reimage) -> impl FnOnce(TaskCtx) -> futures_boxed::BoxFut + Send + 'static {
    move |ctx| {
        Box::pin(async move {
            let c = OciClient::new(acc.clone())?.with_region(&region);
            patrol::mark_manual(&p.instance_id);
            let (old, new) = if p.source == "image" { replace_with_image(&ctx, &c, &p).await? } else { swap(&ctx, &c, &p).await? };
            patrol::mark_manual(&p.instance_id);
            {
                // Scheduled snapshots follow the machine to its new disk.
                let mut cfg = st.config.write().await;
                let mut moved = false;
                for s in cfg.automation.snapshots.iter_mut().filter(|s| s.volume_id == old) {
                    s.volume_id = new.clone();
                    moved = true;
                }
                if moved {
                    save(&st, &cfg).await?;
                    drop(cfg);
                    ctx.log("定时快照已改为备份新的系统盘").await;
                }
            }
            if p.source == "image" {
                logins::forget(&st, &p.instance_id).await?;
            }
            let o = Onboard { instance_id: p.instance_id.clone(), instance_name: p.instance_name.clone(), server: p.server_url.clone() };
            let out = settle(&ctx, &st, &c, &acc, &o, p.source == "image").await.context("系统盘已换好并开机，旧系统盘也还在，但新系统没有接上")?;
            let verified = out.get("verified").is_some();
            if p.drop_old && verified {
                match storage::delete_boot_volume(&c, &old).await {
                    Ok(_) => ctx.log("旧系统盘已删除，免费存储额度已释放").await,
                    Err(e) => ctx.log(format!("⚠️ 旧系统盘没有删掉，请到「引导卷」清理：{:#}", e)).await,
                }
            } else {
                ctx.log(format!("旧系统盘还保留着（…{}），确认不需要后可在「引导卷」删除", &old[old.len().saturating_sub(8)..])).await;
            }
            ctx.log(format!("✅ {} 的新系统可以使用了", p.instance_name)).await;
            Ok(json!({ "ip": out.get("ip"), "user": out.get("user"), "old_volume_id": old, "new_volume_id": new }))
        })
    }
}

/// Hand the swap to Oracle and watch the attachment. Safe to call again after a panel restart.
async fn replace_with_image(ctx: &TaskCtx, c: &OciClient, p: &Reimage) -> Result<(String, String)> {
    let iid = p.instance_id.as_str();
    let inst = blockstore::get_instance(c, iid).await?;
    let ad = inst.get("availabilityDomain").and_then(Value::as_str).context("读不到机器的可用域")?.to_string();
    let saved = ctx.result().await;
    let old = match saved.get("old_volume_id").and_then(Value::as_str) {
        Some(o) => o.to_string(),
        None => {
            let old = attached_volume(c, iid, &ad).await.context("机器当前没有系统盘，请先结束救援")?;
            // Noted first: if the panel dies right after the request, it must not be sent twice.
            ctx.set_result(json!({ "old_volume_id": old })).await;
            if let Err(e) = blockstore::replace_boot_volume_with_image(c, iid, &p.source_id, p.boot_volume_gb.unwrap_or(50).max(50)).await {
                ctx.set_result(Value::Null).await;
                return Err(e.context("Oracle 没有接受重装请求，机器没有受影响"));
            }
            old
        }
    };
    ctx.log("Oracle 正在关机并换上新系统盘，通常 5–10 分钟…").await;
    let begin = Instant::now();
    let mut left = false; // the machine went down for the swap
    loop {
        tokio::time::sleep(Duration::from_secs(10)).await;
        let c = fresh(c).await;
        let Ok(inst) = blockstore::get_instance(&c, iid).await else { continue };
        let st = state(&inst);
        let now = attached_volume(&c, iid, &ad).await;
        match swap_seen(&old, now.as_deref(), &st, left, begin.elapsed().as_secs()) {
            Swap::Done(new) => {
                ctx.set_result(json!({ "old_volume_id": old, "new_volume_id": new })).await;
                start(&c, iid).await?; // it returns to the state it was in, which may be "off"
                ctx.log("新系统盘已换上").await;
                return Ok((old, new));
            }
            Swap::RolledBack => bail!("Oracle 没有换成，机器已恢复到原来的系统盘，数据没有变化。可以换一个镜像版本再试"),
            Swap::Stuck => bail!("等了 30 分钟系统盘还没有换好（机器状态 {}）。请到 Oracle 控制台查看这台机器的「工作请求」", st),
            Swap::Wait => left |= st != "RUNNING" || now.is_none(),
        }
    }
}

#[derive(Debug, PartialEq)]
enum Swap {
    Wait,
    Done(String),
    RolledBack,
    Stuck,
}

/// What one look at the machine says about a swap Oracle is doing. `left` = it has been down since.
fn swap_seen(old: &str, attached: Option<&str>, state: &str, left: bool, secs: u64) -> Swap {
    let settled = matches!(state, "RUNNING" | "STOPPED");
    match attached {
        Some(v) if v != old && settled => Swap::Done(v.into()),
        // Back up on the old disk after having been down; or nothing happened at all for a long time.
        Some(v) if v == old && state == "RUNNING" && (left && secs > 120 || secs > 900) => Swap::RolledBack,
        _ if secs > 1800 => Swap::Stuck,
        _ => Swap::Wait,
    }
}

/// Put the new boot volume in place; on any failure after the old one came off, put that back.
/// Progress is kept in the task result, so a panel restart picks up where it stopped.
async fn swap(ctx: &TaskCtx, c: &OciClient, p: &Reimage) -> Result<(String, String)> {
    let iid = p.instance_id.as_str();
    let inst = blockstore::get_instance(c, iid).await?;
    let ad = inst.get("availabilityDomain").and_then(Value::as_str).context("读不到机器的可用域")?.to_string();
    let saved = ctx.result().await;
    let keep = |k: &str| saved.get(k).and_then(Value::as_str).map(String::from);
    let attached = attached_volume(c, iid, &ad).await;
    let old = match keep("old_volume_id") {
        Some(o) => o,
        None => attached.clone().context("机器当前没有系统盘，请先结束救援")?,
    };
    let new = match keep("new_volume_id") {
        Some(n) => n,
        None => {
            let name = format!("{}-{}", p.instance_name, chrono::Utc::now().format("%m%d-%H%M"));
            let v = match p.source.as_str() {
                "volume" => p.source_id.clone(),
                "backup" => id_of(&blockstore::restore_backup(c, "boot", &p.source_id, &ad, &name).await.context("恢复备份失败")?)?,
                other => bail!("不认识的系统盘来源：{}", other),
            };
            ctx.set_result(json!({ "old_volume_id": old, "new_volume_id": v })).await;
            v
        }
    };
    ensure!(old != new, "这块引导卷已经是这台机器的系统盘了");
    ctx.log("准备新系统盘（机器此时还在正常运行）…").await;
    let made = p.source != "volume";
    if let Err(e) = crate::tasks::wait_for("新系统盘就绪", 1800, || async { Ok(state(&blockstore::get_boot_volume(c, &new).await?) == "AVAILABLE") }).await {
        if made {
            let _ = storage::delete_boot_volume(c, &new).await;
        }
        return Err(e.context("机器没有受影响"));
    }

    let res = async {
        if attached_volume(c, iid, &ad).await.as_deref() != Some(new.as_str()) {
            ctx.stop_machine(c, iid, &p.instance_name).await?;
            ctx.log("换上新系统盘…").await;
            detach(c, iid, &ad).await?;
            attach(c, iid, &ad, &new).await?;
        }
        start(c, iid).await
    }
    .await;
    if let Err(e) = res {
        ctx.log(format!("⚠️ {:#}。正在把原来的系统盘装回去…", e)).await;
        let back = async {
            ctx.stop_machine(c, iid, &p.instance_name).await?;
            if attached_volume(c, iid, &ad).await.as_deref() != Some(old.as_str()) {
                detach(c, iid, &ad).await?;
                attach(c, iid, &ad, &old).await?;
            }
            start(c, iid).await
        }
        .await;
        match back {
            Ok(()) => {
                if made {
                    let _ = storage::delete_boot_volume(c, &new).await;
                }
                bail!("没有换成：{:#}。原系统盘已装回并开机，数据没有变化", e);
            }
            Err(b) => bail!("没有换成：{:#}；原系统盘也没能自动装回：{:#}。请在 Oracle 控制台把引导卷 {} 附加回这台机器", e, b, old),
        }
    }
    ctx.log("新系统盘已换上，正在开机").await;
    Ok((old, new))
}

fn id_of(v: &Value) -> Result<String> {
    v.get("id").and_then(Value::as_str).map(String::from).context("Oracle 没有返回新卷的 ID")
}

fn state(v: &Value) -> String {
    v.get("lifecycleState").and_then(Value::as_str).unwrap_or("").to_string()
}

async fn attached_volume(c: &OciClient, iid: &str, ad: &str) -> Option<String> {
    blockstore::boot_attachment_of(c, iid, ad).await.ok()?.get("bootVolumeId").and_then(Value::as_str).map(String::from)
}

async fn detach(c: &OciClient, iid: &str, ad: &str) -> Result<()> {
    let Ok(att) = blockstore::boot_attachment_of(c, iid, ad).await else { return Ok(()) };
    let id = id_of(&att)?;
    blockstore::detach_boot_volume(c, &id).await?;
    crate::tasks::wait_for("系统盘分离", 300, || async { Ok(state(&blockstore::get_boot_attachment(c, &id).await?) == "DETACHED") }).await
}

async fn attach(c: &OciClient, iid: &str, ad: &str, volume: &str) -> Result<()> {
    if attached_volume(c, iid, ad).await.as_deref() == Some(volume) {
        return Ok(());
    }
    let id = id_of(&blockstore::attach_boot_volume(c, iid, volume).await?)?;
    crate::tasks::wait_for("系统盘挂载", 300, || async { Ok(state(&blockstore::get_boot_attachment(c, &id).await?) == "ATTACHED") }).await
}

async fn start(c: &OciClient, iid: &str) -> Result<()> {
    if state(&blockstore::get_instance(c, iid).await?) != "RUNNING" {
        compute::instance_action(c, iid, "START").await?;
    }
    crate::tasks::wait_for("开机", 600, || async { Ok(state(&blockstore::get_instance(c, iid).await?) == "RUNNING") }).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{DdnsRecord, InstanceLogin, Workflow};

    const I: &str = "ocid1.instance.oc1.eu-frankfurt-1.aaaa";

    fn cfg() -> AppConfig {
        let mut c = AppConfig::default();
        for i in [I, "ocid1.instance.oc1.eu-frankfurt-1.bbbb"] {
            c.instance_logins.push(InstanceLogin { instance_id: i.into(), account_id: "a".into(), key_id: "k".into(), user: "u".into(), port: 22, verified_at: String::new() });
            c.agents.push(AgentNodeConfig { id: format!("n-{i}"), name: "n".into(), account_id: Some("a".into()), token: "t".into(), created_at: String::new(), instance_id: Some(i.into()) });
            let r = json!({ "id": i, "provider_id": "p", "account_id": "a", "region": "r", "instance_id": i, "fqdn": "x.example.com", "zone": "example.com", "record_type": "A" });
            c.automation.ddns_records.push(serde_json::from_value::<DdnsRecord>(r).unwrap());
            let w = json!({ "id": i, "name": "w", "trigger": { "type": "schedule" }, "actions": [{ "type": "power", "action": "START", "target": { "account_id": "a", "region": "r", "instance_id": i } }] });
            c.automation.workflows.push(serde_json::from_value::<Workflow>(w).unwrap());
        }
        c
    }

    #[test]
    fn a_terminated_machine_leaves_nothing_pointing_at_it() {
        let mut c = cfg();
        assert_eq!(known_instances(&c, "a").len(), 2);
        assert!(known_instances(&c, "other").is_empty());
        let (notes, agents) = forget_in(&mut c, I, None, "实例已终止");
        assert_eq!((notes.len(), agents.len()), (4, 1));
        assert_eq!((c.instance_logins.len(), c.agents.len()), (1, 1));
        // the domain and the workflow stay, switched off and saying why
        assert!(!c.automation.ddns_records[0].enabled && c.automation.ddns_records[1].enabled);
        assert!(c.automation.ddns_records[0].last_result.as_deref().unwrap().contains("改绑"));
        assert!(!c.automation.workflows[0].enabled && c.automation.workflows[1].enabled);
        // a second pass finds nothing to do
        assert!(forget_in(&mut c, I, None, "x").0.is_empty());
    }

    #[test]
    fn a_swap_done_by_oracle_is_read_from_the_attachment() {
        let see = |v, st, left, secs| swap_seen("old", v, st, left, secs);
        assert_eq!(see(Some("old"), "RUNNING", false, 10), Swap::Wait); // not begun yet
        assert_eq!(see(Some("old"), "STOPPING", false, 30), Swap::Wait);
        assert_eq!(see(None, "STOPPED", true, 60), Swap::Wait);
        assert_eq!(see(Some("new"), "STARTING", true, 200), Swap::Wait);
        assert_eq!(see(Some("new"), "RUNNING", true, 240), Swap::Done("new".into()));
        assert_eq!(see(Some("new"), "STOPPED", true, 240), Swap::Done("new".into()));
        assert_eq!(see(Some("old"), "RUNNING", true, 300), Swap::RolledBack);
        assert_eq!(see(None, "STOPPED", true, 1900), Swap::Stuck);
    }

    #[test]
    fn only_the_same_linux_can_be_switched_to() {
        assert!(can_switch("Canonical Ubuntu", "Canonical Ubuntu"));
        assert!(!can_switch("Canonical Ubuntu", "Oracle Linux"));
        assert!(!can_switch("Windows", "Windows"));
    }

    #[test]
    fn region_comes_from_the_ocid() {
        assert_eq!(region_of(I).as_deref(), Some("eu-frankfurt-1"));
        assert_eq!(region_of("ocid1.instance.oc1.iad.xx").as_deref(), Some("us-ashburn-1"));
        assert_eq!(region_of("ocid1.instance.oc1.zzz.xx"), None);
        assert_eq!(region_of("junk"), None);
    }

    #[test]
    fn user_data_runs_both_scripts() {
        let seed = AgentSeed { server: "https://p.example.com".into(), token: "tok".into() };
        assert_eq!(user_data(None, None), None);
        assert_eq!(user_data(Some("  "), None), None);
        assert_eq!(user_data(Some("#!/bin/sh\nid"), None).unwrap(), "#!/bin/sh\nid");
        assert!(user_data(None, Some(&seed)).unwrap().starts_with("#!/bin/bash\nset -e"));
        let both = user_data(Some("#cloud-config\npackages: [htop]"), Some(&seed)).unwrap();
        assert!(both.contains("text/cloud-config") && both.contains("--token tok") && both.ends_with("--==OCIPILOT==--\n"));
        let sh = user_data(Some("apt install htop"), Some(&seed)).unwrap();
        assert!(sh.contains("\n#!/bin/bash\napt install htop\n"));
        assert!(!user_data(Some("Content-Type: multipart/mixed; x"), Some(&seed)).unwrap().contains("tok"));
    }
}

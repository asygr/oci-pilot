//! Installing the agent on an existing instance, and reinstalling an instance's OS in place
//! ("DD") with bin456789/reinstall, then bringing the agent back on the new system.
//!
//! Both run as background tasks (see tasks.rs `start_job`) because a reinstall takes 10–30 min.
use crate::api::{ApiResult, AppState, RegionQ, client_in, find_account, save};
use crate::config::SshKey;
use crate::oci::compute::{self, InstanceInfo};
use crate::remote::{self, Ssh, tail};
use crate::tasks::{TaskCtx, TaskView};
use anyhow::{Context, Result, anyhow, bail, ensure};
use axum::extract::{Path, Query, State};
use axum::routing::post;
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;
use std::time::Duration;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/accounts/{id}/instances/{inst_id}/agent-install", post(agent_install))
        .route("/accounts/{id}/instances/{inst_id}/dd", post(reinstall))
}

const SCRIPT_URL: &str = "https://raw.githubusercontent.com/bin456789/reinstall/main/reinstall.sh";

/// Systems offered for reinstalling: (keyword, version, ID in /etc/os-release, has systemd).
const SYSTEMS: &[(&str, &str, &str, bool)] = &[
    ("debian", "12", "debian", true),
    ("debian", "13", "debian", true),
    ("ubuntu", "24.04", "ubuntu", true),
    ("ubuntu", "22.04", "ubuntu", true),
    ("rocky", "9", "rocky", true),
    ("almalinux", "9", "almalinux", true),
    ("oracle", "9", "ol", true),
    ("alpine", "", "alpine", false),
];

fn system(os: &str, version: &str) -> Result<(&'static str, &'static str, &'static str, bool)> {
    SYSTEMS.iter().copied().find(|s| s.0 == os && s.1 == version).ok_or_else(|| anyhow!("不支持的系统：{} {}", os, version))
}

/// Login details given for an existing system: a library key, or a private key pasted just for this job.
#[derive(Deserialize, Default, Clone)]
struct LoginReq {
    #[serde(default)]
    key_id: Option<String>,
    #[serde(default)]
    private_key: Option<String>,
    #[serde(default)]
    username: Option<String>,
    #[serde(default)]
    port: Option<u16>,
}

async fn instance(c: &crate::oci::OciClient, iid: &str) -> Result<InstanceInfo> {
    let i = compute::list_instances_enriched(c).await?.into_iter().find(|i| i.id == iid).context("实例不存在")?;
    ensure!(i.lifecycle_state == "RUNNING", "实例当前是 {}，需要先开机", i.lifecycle_state);
    ensure!(i.public_ip.is_some(), "实例没有公网 IP，面板连不上它");
    Ok(i)
}

/// Pick the private key to log in to the current system: pasted > chosen > the library key the
/// instance was launched with. None = no key known (fine when the machine has an online agent).
fn login_key(keys: &[SshKey], inst: &InstanceInfo, r: &LoginReq) -> Result<Option<String>> {
    if let Some(p) = r.private_key.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        ensure!(p.contains("PRIVATE KEY"), "粘贴的不是私钥（应以 -----BEGIN … PRIVATE KEY----- 开头）");
        return Ok(Some(p.to_string()));
    }
    if let Some(id) = r.key_id.as_deref().filter(|s| !s.is_empty()) {
        let k = keys.iter().find(|k| k.id == id).context("所选密钥不存在")?;
        ensure!(!k.private_key.is_empty(), "密钥「{}」只有公钥，没有私钥可以登录", k.name);
        return Ok(Some(k.private_key.clone()));
    }
    let body = |l: &str| l.split_whitespace().take(2).collect::<Vec<_>>().join(" ");
    let authorized = inst.ssh_authorized_keys.as_deref().unwrap_or("");
    Ok(keys
        .iter()
        .filter(|k| !k.private_key.is_empty())
        .find(|k| authorized.lines().any(|l| body(l) == body(&k.public_key)))
        .map(|k| k.private_key.clone()))
}

fn ssh_for(ip: &str, key: Option<String>, r: &LoginReq) -> Option<Ssh> {
    key.map(|private_key| Ssh { host: ip.to_string(), port: r.port.unwrap_or(22), user: r.username.clone().filter(|u| !u.trim().is_empty()), private_key })
}

/// Install the agent over SSH and wait until it reports in.
async fn install_agent_over_ssh(ctx: &TaskCtx, ssh: &Ssh, server: &str, node: &crate::config::AgentNodeConfig) -> Result<()> {
    ctx.log("下载并安装 Agent…").await;
    let out = remote::ssh_run(ssh, &crate::agent::install_script(server, &node.token, true), Duration::from_secs(300)).await?;
    ensure!(out.code == 0, "安装脚本出错（退出码 {}）：{}", out.code, tail(&out.text, 400));
    ctx.log("已安装，等待 Agent 连上面板…").await;
    for _ in 0..30 {
        if crate::agent::hub().is_online(&node.id).await {
            ctx.log("Agent 已上线").await;
            return Ok(());
        }
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
    bail!("Agent 装好了，但 90 秒内没有连上面板：请确认这台服务器能访问 {}", server)
}

// ------------------------------------------------------------ install agent

#[derive(Deserialize)]
struct InstallReq {
    server_url: Option<String>,
    #[serde(flatten)]
    login: LoginReq,
}

async fn agent_install(State(st): State<AppState>, Path((id, iid)): Path<(String, String)>, Query(q): Query<RegionQ>, Json(r): Json<InstallReq>) -> ApiResult<TaskView> {
    Ok(Json(start_agent_install(&st, &id, &iid, &q.region, r).await?))
}

async fn start_agent_install(st: &AppState, id: &str, iid: &str, region: &Option<String>, r: InstallReq) -> Result<TaskView> {
    let server = crate::agent::public_server_url(r.server_url.as_deref())?;
    let acc = find_account(st, id).await?;
    let c = client_in(st, id, region).await?;
    let inst = instance(&c, iid).await?;
    let ip = inst.public_ip.clone().unwrap_or_default();
    ensure!(crate::agent::hub().online_by_ip(&ip).await.is_none(), "这台机器的 Agent 已经在线了");
    let key = login_key(&st.config.read().await.ssh_keys, &inst, &r.login)?;
    let ssh = ssh_for(&ip, key, &r.login).ok_or_else(|| anyhow!("面板没有这台机器的私钥：请选一个密钥或粘贴登录用的私钥"))?;
    let node = crate::agent::ensure_node(st, &inst.display_name, &acc.id, Some(&ip)).await?;
    let notify = st.config.read().await.notify.clone();
    let params = json!({ "instance_id": iid.to_string(), "instance_name": inst.display_name, "ip": ip });
    let view = st
        .tasks
        .start_job("AGENT_INSTALL", format!("安装 Agent · {}", inst.display_name), &acc, c.region.clone(), params, notify, move |ctx| async move {
            ctx.log(format!("SSH 登录 {}…", ip)).await;
            install_agent_over_ssh(&ctx, &ssh, &server, &node).await?;
            Ok(json!({ "agent_id": node.id }))
        })
        .await?;
    Ok(view)
}

// ------------------------------------------------------------ reinstall (DD)

#[derive(Deserialize)]
struct ReinstallReq {
    server_url: Option<String>,
    os: String,
    #[serde(default)]
    version: String,
    /// Library key that will log in as root on the new system; None = panel default, or a new pair.
    #[serde(default)]
    new_key_id: Option<String>,
    #[serde(default)]
    ssh_port: Option<u16>,
    #[serde(default = "yes")]
    install_agent: bool,
    /// Must equal the instance name: reinstalling wipes the disk.
    confirm: String,
    /// How to log in to the current system when it has no online agent.
    #[serde(default)]
    login: LoginReq,
}
fn yes() -> bool {
    true
}

/// Library key for root on the new system: chosen > panel default (with private key) > new pair.
async fn target_key(st: &AppState, chosen: Option<&str>, name: &str) -> Result<(SshKey, bool)> {
    let mut cfg = st.config.write().await;
    if let Some(id) = chosen.filter(|s| !s.is_empty()) {
        let k = cfg.ssh_keys.iter().find(|k| k.id == id).context("所选密钥不存在")?;
        ensure!(!k.private_key.is_empty(), "密钥「{}」没有私钥，面板重装后将无法登录；请选有私钥的密钥", k.name);
        return Ok((k.clone(), false));
    }
    if let Some(k) = cfg.default_ssh_key_id.clone().and_then(|id| cfg.ssh_keys.iter().find(|k| k.id == id && !k.private_key.is_empty()).cloned()) {
        return Ok((k, false));
    }
    let k = crate::sshkeys::generate(&format!("{}-dd-{}", name, chrono::Utc::now().format("%m%d-%H%M")))?;
    cfg.ssh_keys.push(k.clone());
    save(st, &cfg).await?;
    Ok((k, true))
}

fn reinstall_script(os: &str, version: &str, public_key: &str, port: u16) -> Result<String> {
    ensure!(!public_key.contains('\'') && !public_key.contains('\n'), "公钥格式异常");
    Ok(format!(
        r#"set -e
cd /root 2>/dev/null || cd /tmp
URL={SCRIPT_URL}
curl -fsSL -o reinstall.sh "$URL" || wget -qO reinstall.sh "$URL"
bash reinstall.sh {os} {version} --ssh-key '{public_key}' --ssh-port {port} </dev/null
nohup sh -c 'sleep 5; reboot' >/dev/null 2>&1 &
echo OCIPILOT_REINSTALL_READY
"#
    ))
}

/// True once the machine answers on the new system (not the temporary installer, which has /trans.sh).
async fn new_system_up(ssh: &Ssh, os_id: &str) -> bool {
    let probe = format!(". /etc/os-release; [ ! -e /trans.sh ] && [ \"$ID\" = \"{}\" ] && echo OCIPILOT_NEW_SYSTEM", os_id);
    matches!(remote::ssh_run(ssh, &probe, Duration::from_secs(30)).await, Ok(o) if o.text.contains("OCIPILOT_NEW_SYSTEM"))
}

async fn reinstall(State(st): State<AppState>, Path((id, iid)): Path<(String, String)>, Query(q): Query<RegionQ>, Json(r): Json<ReinstallReq>) -> ApiResult<TaskView> {
    Ok(Json(start_reinstall(&st, &id, &iid, &q.region, r).await?))
}

async fn start_reinstall(st: &AppState, id: &str, iid: &str, region: &Option<String>, r: ReinstallReq) -> Result<TaskView> {
    let (os, version, os_id, systemd) = system(r.os.trim(), r.version.trim())?;
    let acc = find_account(st, id).await?;
    let c = client_in(st, id, region).await?;
    let inst = instance(&c, iid).await?;
    ensure!(r.confirm.trim() == inst.display_name, "请输入实例名称「{}」确认重装", inst.display_name);
    let install_agent = r.install_agent && systemd;
    let server = if install_agent { Some(crate::agent::public_server_url(r.server_url.as_deref())?) } else { None };
    let ip = inst.public_ip.clone().unwrap_or_default();
    let port = r.ssh_port.unwrap_or(22);
    ensure!(port > 0, "SSH 端口无效");

    // How to reach the current system: its agent, or SSH.
    let login = ssh_for(&ip, login_key(&st.config.read().await.ssh_keys, &inst, &r.login)?, &r.login);
    ensure!(
        login.is_some() || crate::agent::hub().online_by_ip(&ip).await.is_some(),
        "这台机器没有在线的 Agent，面板也没有它的私钥：请先安装 Agent，或粘贴登录用的私钥"
    );
    let (key, generated) = target_key(st, r.new_key_id.as_deref(), &inst.display_name).await?;
    let script = reinstall_script(os, version, &key.public_key, port)?;
    let node = match &server {
        Some(_) => Some(crate::agent::ensure_node(st, &inst.display_name, &acc.id, Some(&ip)).await?),
        None => None,
    };
    let label = format!("{} {}", os, version).trim().to_string();
    let notify = st.config.read().await.notify.clone();
    let params = json!({ "instance_id": iid.to_string(), "instance_name": inst.display_name, "ip": ip, "os": label, "ssh_port": port, "key_id": key.id, "key_name": key.name, "key_generated": generated });
    let key_name = key.name.clone();
    let view = st
        .tasks
        .start_job("REINSTALL", format!("重装 {} · {}", label, inst.display_name), &acc, c.region.clone(), params, notify, move |ctx| async move {
            ctx.log(format!("准备重装为 {}，新系统用 root + 密钥「{}」登录，SSH 端口 {}", label, key_name, port)).await;
            let started = std::time::Instant::now();
            match remote::run_on_instance(&ip, login.as_ref(), &script, Duration::from_secs(900)).await {
                Ok((via, out)) => {
                    ensure!(
                        out.code == 0 && out.text.contains("OCIPILOT_REINSTALL_READY"),
                        "重装脚本没有成功（{}，退出码 {}）：{}",
                        via,
                        out.code,
                        tail(&out.text, 600)
                    );
                    ctx.log(format!("已通过 {} 下发，机器正在重启并安装新系统（通常 10–30 分钟）", via)).await;
                }
                // The script ran for a while and then the connection went away: the machine is rebooting.
                Err(e) if started.elapsed() > Duration::from_secs(20) => {
                    ctx.log(format!("连接在执行中断开（{:#}），按已开始重启处理，继续等待新系统", e)).await;
                }
                Err(e) => return Err(e),
            }

            let ssh = Ssh { host: ip.clone(), port, user: Some("root".into()), private_key: key.private_key.clone() };
            tokio::time::sleep(Duration::from_secs(90)).await;
            let mut up = false;
            for i in 0..120 {
                if new_system_up(&ssh, os_id).await {
                    up = true;
                    break;
                }
                if i > 0 && i % 10 == 0 {
                    ctx.log(format!("还在安装，已等待约 {} 分钟", (90 + i * 30) / 60)).await;
                }
                tokio::time::sleep(Duration::from_secs(30)).await;
            }
            ensure!(
                up,
                "等了 60 分钟还连不上新系统（root@{}:{}）。可以用串口控制台查看进度；如果改了 SSH 端口，请确认安全列表已放通",
                ip,
                port
            );
            ctx.log(format!("新系统已就绪：ssh -p {} root@{}", port, ip)).await;
            if let (Some(server), Some(node)) = (server, node) {
                install_agent_over_ssh(&ctx, &ssh, &server, &node).await?;
            }
            Ok(json!({ "ip": ip, "ssh_port": port, "user": "root", "key_id": key.id }))
        })
        .await?;
    Ok(view)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generated_scripts_parse() {
        for script in [reinstall_script("ubuntu", "24.04", "ssh-ed25519 AAAA c", 2222).unwrap(), crate::agent::install_script("https://p.example.com", "abc", false)] {
            let out = std::process::Command::new("bash")
                .args(["-n", "-c", &script])
                .output()
                .unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        }
        assert!(crate::agent::install_script("https://p", "t", false).contains("--token t --no-exec\n"));
    }

    #[test]
    fn only_listed_systems() {
        assert!(system("debian", "12").is_ok());
        assert!(system("alpine", "").is_ok_and(|s| !s.3));
        assert!(system("debian", "12; rm -rf /").is_err());
        assert!(system("windows", "11").is_err());
    }

    #[test]
    fn script_quotes_the_key_and_reboots_only_after_success() {
        let s = reinstall_script("debian", "12", "ssh-ed25519 AAAA oci-pilot", 22).unwrap();
        assert!(s.contains("bash reinstall.sh debian 12 --ssh-key 'ssh-ed25519 AAAA oci-pilot' --ssh-port 22"));
        assert!(s.starts_with("set -e"));
        assert!(s.find("reinstall.sh debian").unwrap() < s.find("reboot").unwrap());
        assert!(reinstall_script("debian", "12", "ssh-ed25519 A' ; reboot ; '", 22).is_err());
    }
}

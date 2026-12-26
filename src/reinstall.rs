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

/// A Linux distribution bin456789/reinstall can install.
#[derive(Deserialize, Clone)]
pub struct Distro {
    pub key: String,
    pub name: String,
    /// Newest first; empty = the script takes no version (rolling release).
    pub versions: Vec<String>,
    pub default: String,
    /// `ID=` in /etc/os-release of the installed system (any of; empty = don't check).
    pub ids: Vec<String>,
    /// systemd + glibc: the agent can be installed.
    pub agent: bool,
}

#[derive(Deserialize)]
struct WinImage {
    name: String,
}
#[derive(Deserialize)]
struct WinLang {
    key: String,
}
#[derive(Deserialize)]
struct WinCatalog {
    images: Vec<WinImage>,
    langs: Vec<WinLang>,
}
#[derive(Deserialize)]
struct Catalog {
    linux: Vec<Distro>,
    windows: WinCatalog,
}

/// The same file the web UI imports, so both offer exactly the same systems.
static CATALOG: std::sync::LazyLock<Catalog> = std::sync::LazyLock::new(|| serde_json::from_str(include_str!("reinstall_systems.json")).expect("reinstall_systems.json"));

/// What to install.
#[derive(Debug, Clone, PartialEq)]
enum Target {
    Linux { distro: Distro, version: String },
    Windows { image: String, lang: String, password: String },
    /// Raw disk image written as is.
    Dd { img: String },
}

impl std::fmt::Debug for Distro {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.key)
    }
}
impl PartialEq for Distro {
    fn eq(&self, o: &Self) -> bool {
        self.key == o.key
    }
}

impl Target {
    fn parse(r: &ReinstallReq) -> Result<Self> {
        let os = r.os.trim();
        match os {
            "windows" => {
                let image = CATALOG.windows.images.iter().find(|w| w.name == r.image_name.trim()).context("请选择 Windows 版本")?.name.clone();
                let lang = CATALOG.windows.langs.iter().find(|l| l.key == r.lang.trim()).context("请选择 Windows 语言")?.key.clone();
                let password = r.password.clone();
                ensure!(password.chars().count() >= 8, "Windows 密码至少 8 位");
                ensure!(password.chars().all(|c| c.is_ascii_graphic() && c != '\'' && c != '\\'), "密码只能用字母、数字和常见符号（不能有空格、单引号、反斜杠）");
                Ok(Target::Windows { image, lang, password })
            }
            "dd" => {
                let img = r.img.trim().to_string();
                ensure!(img.starts_with("http://") || img.starts_with("https://"), "镜像地址要以 http:// 或 https:// 开头");
                ensure!(img.chars().all(|c| c.is_ascii_graphic() && c != '\'' && c != '"' && c != '\\' && c != '`' && c != '$'), "镜像地址里有不允许的字符");
                Ok(Target::Dd { img })
            }
            _ => {
                let distro = CATALOG.linux.iter().find(|d| d.key == os).cloned().ok_or_else(|| anyhow!("不支持的系统：{}", os))?;
                let v = r.version.trim();
                let version = if distro.versions.is_empty() {
                    String::new()
                } else if v.is_empty() {
                    distro.default.clone()
                } else {
                    ensure!(distro.versions.iter().any(|x| x == v), "{} 没有 {} 这个版本", distro.name, v);
                    v.to_string()
                };
                Ok(Target::Linux { distro, version })
            }
        }
    }

    fn label(&self) -> String {
        match self {
            Target::Linux { distro, version } => format!("{} {}", distro.name, version).trim().to_string(),
            Target::Windows { image, .. } => image.clone(),
            Target::Dd { .. } => "自定义镜像".into(),
        }
    }

    fn agent(&self) -> bool {
        matches!(self, Target::Linux { distro, .. } if distro.agent)
    }

    /// Arguments for reinstall.sh (everything after `bash reinstall.sh`).
    fn args(&self, public_key: &str, port: u16) -> Result<String> {
        ensure!(!public_key.contains('\'') && !public_key.contains('\n'), "公钥格式异常");
        Ok(match self {
            Target::Linux { distro, version } => {
                let v = if version.is_empty() { String::new() } else { format!(" {}", version) };
                format!("{}{} --username root --ssh-key '{}' --ssh-port {}", distro.key, v, public_key, port)
            }
            Target::Windows { image, lang, password } => format!("windows --image-name '{}' --lang {} --username administrator --password '{}' --rdp-port {}", image, lang, password, port),
            Target::Dd { img } => format!("dd --img '{}' --ssh-key '{}' --ssh-port {}", img, public_key, port),
        })
    }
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
    /// Also keep the pasted private key in the library.
    #[serde(default)]
    save_key: bool,
}

/// Store the pasted key when asked (after it has been checked to be a private key).
async fn keep_pasted(st: &AppState, r: &LoginReq, inst: &InstanceInfo) -> Result<()> {
    let Some(pem) = r.private_key.as_deref().map(str::trim).filter(|s| !s.is_empty() && r.save_key) else { return Ok(()) };
    let mut cfg = st.config.write().await;
    crate::sshkeys::remember_private(&mut cfg, pem, &format!("{} 的登录密钥", inst.display_name))?;
    crate::api::save(st, &cfg).await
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
    keep_pasted(st, &r.login, &inst).await?;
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
    /// A Linux key from reinstall_systems.json, "windows" or "dd".
    os: String,
    #[serde(default)]
    version: String,
    /// Windows only.
    #[serde(default)]
    image_name: String,
    #[serde(default)]
    lang: String,
    /// Windows only: Administrator password. Never stored or logged.
    #[serde(default)]
    password: String,
    /// dd only: image URL.
    #[serde(default)]
    img: String,
    /// Library key that will log in as root on the new system; None = panel default, or a new pair.
    #[serde(default)]
    new_key_id: Option<String>,
    /// SSH port (Linux / dd) or remote desktop port (Windows).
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

/// Runs on the current system: fetch the script, prepare the reinstall, then reboot into it.
/// (reinstall.sh only prepares; it never reboots by itself.)
fn reinstall_script(args: &str) -> String {
    format!(
        r#"set -e
cd /root 2>/dev/null || cd /tmp
echo "OCIPILOT_BOOT_ID=$(cat /proc/sys/kernel/random/boot_id)"
URL={SCRIPT_URL}
curl -fsSL -o reinstall.sh "$URL" || wget -qO reinstall.sh "$URL"
bash reinstall.sh {args} </dev/null
nohup sh -c 'sleep 5; reboot' >/dev/null 2>&1 &
echo OCIPILOT_REINSTALL_READY
"#
    )
}

/// Shell probe that prints the marker only on the installed system: root on a disk filesystem
/// (the installer runs from RAM), no installer script, a different boot than the one the
/// reinstall started from, and (when known) the expected distro.
fn probe_script(ids: &[String], old_boot: Option<&str>) -> String {
    let boot = old_boot.map(|b| format!(" && [ \"$(cat /proc/sys/kernel/random/boot_id)\" != \"{}\" ]", b)).unwrap_or_default();
    let id = if ids.is_empty() { String::new() } else { format!(" && case \" {} \" in *\" $id \"*) true ;; *) false ;; esac", ids.join(" ")) };
    format!(
        r#"id=$( (. /etc/os-release 2>/dev/null; echo "$ID") | tr 'A-Z' 'a-z')
fs=$(awk '$2=="/"{{f=$3}} END{{print f}}' /proc/mounts)
case "$fs" in ext2|ext3|ext4|xfs|btrfs) ;; *) exit 0 ;; esac
[ ! -e /trans.sh ] && [ ! -e /etc/local.d/trans.start ]{boot}{id} && echo OCIPILOT_NEW_SYSTEM
"#
    )
}

/// Boot ID of the old system, from the reinstall script's output.
fn boot_id(out: &str) -> Option<String> {
    out.lines()
        .find_map(|l| l.trim().strip_prefix("OCIPILOT_BOOT_ID="))
        .map(str::trim)
        .filter(|b| !b.is_empty() && b.chars().all(|c| c.is_ascii_hexdigit() || c == '-'))
        .map(String::from)
}

async fn new_system_up(ssh: &Ssh, probe: &str) -> bool {
    matches!(remote::ssh_run(ssh, probe, Duration::from_secs(30)).await, Ok(o) if o.text.contains("OCIPILOT_NEW_SYSTEM"))
}

/// Windows is up once remote desktop answers (the old Linux system never listened there).
async fn port_open(ip: &str, port: u16) -> bool {
    matches!(tokio::time::timeout(Duration::from_secs(8), tokio::net::TcpStream::connect((ip, port))).await, Ok(Ok(_)))
}

async fn reinstall(State(st): State<AppState>, Path((id, iid)): Path<(String, String)>, Query(q): Query<RegionQ>, Json(r): Json<ReinstallReq>) -> ApiResult<TaskView> {
    Ok(Json(start_reinstall(&st, &id, &iid, &q.region, r).await?))
}

async fn start_reinstall(st: &AppState, id: &str, iid: &str, region: &Option<String>, r: ReinstallReq) -> Result<TaskView> {
    let target = Target::parse(&r)?;
    let windows = matches!(target, Target::Windows { .. });
    let acc = find_account(st, id).await?;
    let c = client_in(st, id, region).await?;
    let inst = instance(&c, iid).await?;
    ensure!(r.confirm.trim() == inst.display_name, "请输入实例名称「{}」确认重装", inst.display_name);
    let install_agent = r.install_agent && target.agent();
    let server = if install_agent { Some(crate::agent::public_server_url(r.server_url.as_deref())?) } else { None };
    let ip = inst.public_ip.clone().unwrap_or_default();
    let port = r.ssh_port.filter(|p| *p > 0).unwrap_or(if windows { 3389 } else { 22 });

    // How to reach the current system: its agent, or SSH.
    let login = ssh_for(&ip, login_key(&st.config.read().await.ssh_keys, &inst, &r.login)?, &r.login);
    ensure!(
        login.is_some() || crate::agent::hub().online_by_ip(&ip).await.is_some(),
        "这台机器没有在线的 Agent，面板也没有它的私钥：请先安装 Agent，或粘贴登录用的私钥"
    );
    keep_pasted(st, &r.login, &inst).await?;
    let key = if windows { None } else { Some(target_key(st, r.new_key_id.as_deref(), &inst.display_name).await?) };
    let script = reinstall_script(&target.args(key.as_ref().map(|k| k.0.public_key.as_str()).unwrap_or(""), port)?);
    let secret = match &target {
        Target::Windows { password, .. } => Some(password.clone()),
        _ => None,
    };
    let node = match &server {
        Some(_) => Some(crate::agent::ensure_node(st, &inst.display_name, &acc.id, Some(&ip)).await?),
        None => None,
    };
    let label = target.label();
    let notify = st.config.read().await.notify.clone();
    let mut params = json!({ "instance_id": iid.to_string(), "instance_name": inst.display_name, "ip": ip, "os": label, "ssh_port": port, "windows": windows });
    if let Some((k, generated)) = &key {
        params["key_id"] = json!(k.id);
        params["key_name"] = json!(k.name);
        params["key_generated"] = json!(generated);
    }
    let view = st
        .tasks
        .start_job("REINSTALL", format!("重装 {} · {}", label, inst.display_name), &acc, c.region.clone(), params, notify, move |ctx| async move {
            let hide = |s: &str| match &secret {
                Some(p) => s.replace(p.as_str(), "******"),
                None => s.to_string(),
            };
            ctx.log(match (&target, &key) {
                (Target::Windows { .. }, _) => format!("准备重装为 {}，用户 Administrator，远程桌面端口 {}", label, port),
                (Target::Dd { .. }, _) => format!("准备写入自定义镜像，SSH 端口 {}", port),
                (_, Some((k, _))) => format!("准备重装为 {}，新系统用 root + 密钥「{}」登录，SSH 端口 {}", label, k.name, port),
                _ => String::new(),
            })
            .await;
            let started = std::time::Instant::now();
            let mut old_boot = None;
            match remote::run_on_instance(&ip, login.as_ref(), &script, Duration::from_secs(900)).await {
                Ok((via, out)) => {
                    ensure!(
                        out.code == 0 && out.text.contains("OCIPILOT_REINSTALL_READY"),
                        "重装脚本没有成功（{}，退出码 {}）：{}",
                        via,
                        out.code,
                        hide(&tail(&out.text, 600))
                    );
                    old_boot = boot_id(&out.text);
                    ctx.log(format!("已通过 {} 下发，机器正在重启并安装新系统（通常 10–30 分钟，Windows 更久）", via)).await;
                }
                // The script ran for a while and then the connection went away: the machine is rebooting.
                Err(e) if started.elapsed() > Duration::from_secs(20) => {
                    ctx.log(format!("连接在执行中断开（{}），按已开始重启处理，继续等待新系统", hide(&format!("{:#}", e)))).await;
                }
                Err(e) => bail!("{}", hide(&format!("{:#}", e))),
            }

            if let Target::Dd { .. } = target {
                ctx.log("镜像写入后用镜像自带的账号登录；镜像支持 cloud-init 时，所选密钥也可以登录。面板不再等待。").await;
                return Ok(json!({ "ip": ip }));
            }
            let ssh = key.as_ref().map(|(k, _)| Ssh { host: ip.clone(), port, user: Some("root".into()), private_key: k.private_key.clone() });
            let probe = match &target {
                Target::Linux { distro, .. } => probe_script(&distro.ids, old_boot.as_deref()),
                _ => String::new(),
            };
            tokio::time::sleep(Duration::from_secs(90)).await;
            let rounds = if windows { 180 } else { 120 };
            let mut up = false;
            for i in 0..rounds {
                up = match &ssh {
                    Some(ssh) => new_system_up(ssh, &probe).await,
                    None => port_open(&ip, port).await,
                };
                if up {
                    break;
                }
                if i > 0 && i % 10 == 0 {
                    ctx.log(format!("还在安装，已等待约 {} 分钟", (90 + i * 30) / 60)).await;
                }
                tokio::time::sleep(Duration::from_secs(30)).await;
            }
            ensure!(
                up,
                "等了 {} 分钟还连不上新系统（{}:{}）。可以用串口控制台查看进度；如果改了端口，请确认安全列表已放通",
                rounds / 2,
                ip,
                port
            );
            if windows {
                ctx.log(format!("Windows 已就绪：远程桌面连接 {}:{}，用户 Administrator", ip, port)).await;
                return Ok(json!({ "ip": ip, "rdp_port": port, "user": "Administrator" }));
            }
            ctx.log(format!("新系统已就绪：ssh -p {} root@{}", port, ip)).await;
            if let (Some(server), Some(node), Some(ssh)) = (server, node, &ssh) {
                install_agent_over_ssh(&ctx, ssh, &server, &node).await?;
            }
            Ok(json!({ "ip": ip, "ssh_port": port, "user": "root", "key_id": key.map(|k| k.0.id) }))
        })
        .await?;
    Ok(view)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(os: &str, version: &str) -> ReinstallReq {
        serde_json::from_value(json!({ "os": os, "version": version, "confirm": "x" })).unwrap()
    }

    #[test]
    fn generated_scripts_parse() {
        let linux = Target::parse(&req("ubuntu", "24.04")).unwrap();
        let mut w = req("windows", "");
        w.image_name = "Windows 11 Pro".into();
        w.lang = "zh-cn".into();
        w.password = "Abc!12345#".into();
        let win = Target::parse(&w).unwrap();
        for script in [
            reinstall_script(&linux.args("ssh-ed25519 AAAA c", 2222).unwrap()),
            reinstall_script(&win.args("", 3389).unwrap()),
            probe_script(&["debian".into()], Some("ab")),
            probe_script(&[], None),
            crate::agent::install_script("https://p.example.com", "abc", false),
        ] {
            let out = std::process::Command::new("bash").args(["-n", "-c", &script]).output().unwrap();
            assert!(out.status.success(), "{}\n{}", String::from_utf8_lossy(&out.stderr), script);
        }
        assert!(crate::agent::install_script("https://p", "t", false).contains("--token t --no-exec\n"));
    }

    #[test]
    fn targets_are_validated() {
        assert_eq!(Target::parse(&req("debian", "")).unwrap().label(), "Debian 12");
        assert_eq!(Target::parse(&req("arch", "x")).unwrap().args("k", 22).unwrap(), "arch --username root --ssh-key 'k' --ssh-port 22");
        assert!(Target::parse(&req("debian", "12; rm -rf /")).is_err());
        assert!(Target::parse(&req("talos", "")).is_err());
        assert!(!Target::parse(&req("alpine", "3.25")).unwrap().agent());

        let mut w = req("windows", "");
        w.image_name = "Windows 11 Pro".into();
        w.lang = "zh-cn".into();
        w.password = "short".into();
        assert!(Target::parse(&w).is_err());
        w.password = "Abc'1234567".into();
        assert!(Target::parse(&w).is_err());
        w.password = "Abc!12345#".into();
        let a = Target::parse(&w).unwrap().args("", 3389).unwrap();
        assert!(a.contains("--password 'Abc!12345#'") && a.contains("--rdp-port 3389") && !a.contains("ssh-key"));

        let mut d = req("dd", "");
        d.img = "https://x/a.raw.xz';reboot;'".into();
        assert!(Target::parse(&d).is_err());
        d.img = "https://example.com/os.raw.xz".into();
        assert_eq!(Target::parse(&d).unwrap().args("k", 22).unwrap(), "dd --img 'https://example.com/os.raw.xz' --ssh-key 'k' --ssh-port 22");
    }

    #[test]
    fn every_distro_is_one_the_script_accepts() {
        // Mirrors verify_os_name in bin456789/reinstall.
        let script: &[(&str, &[&str])] = &[
            ("anolis", &["7", "8", "23"]),
            ("opencloudos", &["8", "9", "23"]),
            ("rocky", &["8", "9", "10"]),
            ("oracle", &["8", "9", "10"]),
            ("almalinux", &["8", "9", "10"]),
            ("centos", &["9", "10"]),
            ("fnos", &["1"]),
            ("nixos", &["26.11"]),
            ("fedora", &["44", "45"]),
            ("debian", &["9", "10", "11", "12", "13"]),
            ("alpine", &["3.22", "3.23", "3.24", "3.25"]),
            ("opensuse", &["16.0", "16.1", "tumbleweed"]),
            ("kali", &["last-snapshot", "rolling"]),
            ("openeuler", &["20.03", "22.03", "24.03", "26.09"]),
            ("ubuntu", &["18.04", "20.04", "22.04", "24.04", "26.04", "26.10"]),
            ("arch", &[]),
            ("gentoo", &[]),
            ("aosc", &[]),
        ];
        for d in &CATALOG.linux {
            let (_, vers) = script.iter().find(|s| s.0 == d.key).unwrap_or_else(|| panic!("{}", d.key));
            for v in &d.versions {
                assert!(vers.contains(&v.as_str()), "{} {}", d.key, v);
            }
            assert!(d.versions.is_empty() == d.default.is_empty() && (d.default.is_empty() || d.versions.contains(&d.default)), "{}", d.key);
        }
        assert!(!CATALOG.windows.images.is_empty() && !CATALOG.windows.langs.is_empty());
    }

    #[test]
    fn probe_only_matches_the_installed_system() {
        let run = |script: &str| {
            let out = std::process::Command::new("bash").args(["-c", script]).output().unwrap();
            String::from_utf8_lossy(&out.stdout).contains("OCIPILOT_NEW_SYSTEM")
        };
        let me = std::fs::read_to_string("/etc/os-release").unwrap();
        let id = me.lines().find_map(|l| l.strip_prefix("ID=")).unwrap().trim_matches('"').to_lowercase();
        let now = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").unwrap().trim().to_string();
        let disk = std::fs::read_to_string("/proc/mounts")
            .unwrap()
            .lines()
            .rfind(|l| l.split(' ').nth(1) == Some("/"))
            .is_some_and(|l| ["ext4", "xfs", "btrfs", "ext3", "ext2"].contains(&l.split(' ').nth(2).unwrap_or("")));
        let other = "00000000-0000-0000-0000-000000000000";
        assert_eq!(run(&probe_script(&["x".into(), id.clone()], Some(other))), disk);
        assert_eq!(run(&probe_script(&[], Some(other))), disk);
        // same boot as before the reinstall = the old system is still up
        assert!(!run(&probe_script(std::slice::from_ref(&id), Some(&now))));
        assert!(!run(&probe_script(&["someotheros".into()], None)));
        assert_eq!(boot_id("x\nOCIPILOT_BOOT_ID=ab-12\n").as_deref(), Some("ab-12"));
        assert_eq!(boot_id("OCIPILOT_BOOT_ID=$(rm -rf)"), None);
    }
}

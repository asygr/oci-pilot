//! How the panel gets into each instance: the private key, user name and port that have actually
//! worked, bound to the instance OCID (public IPs change, OCIDs do not).
//!
//! A login is stored only after it succeeded once. The private key itself lives (sealed) in the
//! key library; the binding just points at it, so one key can serve many machines.
use crate::api::{ApiResult, AppState, RegionQ, client_in, save};
use crate::config::{AppConfig, InstanceLogin, SshKey};
use crate::oci::compute::InstanceInfo;
use crate::remote::{self, Ssh, Via};
use crate::tasks::TaskCtx;
use anyhow::{Context, Result, bail, ensure};
use axum::extract::{Path, Query, State};
use axum::routing::get;
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::Duration;

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/instance-logins", get(list))
        .route("/accounts/{id}/instances/{inst_id}/login", get(show).post(test_and_bind).delete(unbind))
}

/// Login details in a request. All empty = work it out from what the panel knows.
#[derive(Deserialize, Default, Clone)]
pub struct LoginReq {
    #[serde(default)]
    pub key_id: Option<String>,
    /// A private key pasted or uploaded for this machine.
    #[serde(default)]
    pub private_key: Option<String>,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub port: Option<u16>,
}

/// One key + user + port worth trying.
#[derive(Clone)]
pub struct Candidate {
    /// None = pasted, not in the library yet.
    key_id: Option<String>,
    label: String,
    private_key: String,
    user: Option<String>,
    port: u16,
}

/// Library keys tried on spec, on top of the bound one and the one the instance was launched with.
const MAX_GUESSES: usize = 6;

/// Logins to try, best first. Pasted or chosen keys are used alone: the user said which one.
pub fn candidates(cfg: &AppConfig, inst: &InstanceInfo, r: &LoginReq) -> Result<Vec<Candidate>> {
    let bound = cfg.instance_logins.iter().find(|l| l.instance_id == inst.id);
    let user = r.username.clone().map(|u| u.trim().to_string()).filter(|u| !u.is_empty());
    if let Some(u) = &user {
        ensure!(u.chars().all(|c| c.is_ascii_alphanumeric() || "_-.".contains(c)) && !u.starts_with('-'), "用户名格式不正确");
    }
    let port = r.port.filter(|p| *p > 0);
    let from = |k: &SshKey, user: Option<String>, port: u16| Candidate {
        key_id: Some(k.id.clone()),
        label: k.name.clone(),
        private_key: k.private_key.clone(),
        user,
        port,
    };
    let any_port = port.or(bound.map(|b| b.port)).unwrap_or(22);

    if let Some(p) = r.private_key.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        crate::sshkeys::check_private(p)?;
        return Ok(vec![Candidate { key_id: None, label: "刚提供的私钥".into(), private_key: p.to_string(), user, port: any_port }]);
    }
    if let Some(id) = r.key_id.as_deref().filter(|s| !s.is_empty()) {
        let k = cfg.ssh_keys.iter().find(|k| k.id == id).context("所选密钥不存在")?;
        ensure!(!k.private_key.is_empty(), "密钥「{}」只有公钥，不能用来登录；请提供它对应的私钥", k.name);
        return Ok(vec![from(k, user, any_port)]);
    }

    let usable: Vec<&SshKey> = cfg.ssh_keys.iter().filter(|k| !k.private_key.is_empty()).collect();
    let mut out: Vec<Candidate> = Vec::new();
    if let Some((b, k)) = bound.and_then(|b| usable.iter().find(|k| k.id == b.key_id).map(|k| (b, *k))) {
        out.push(from(k, user.clone().or(Some(b.user.clone())), port.unwrap_or(b.port)));
    }
    let authorized = inst.ssh_authorized_keys.as_deref().unwrap_or("");
    let launched = |k: &SshKey| authorized.lines().any(|l| crate::sshkeys::key_body(l) == crate::sshkeys::key_body(&k.public_key));
    out.extend(usable.iter().filter(|k| launched(k)).map(|k| from(k, user.clone(), any_port)));
    out.extend(usable.iter().filter(|k| !launched(k) && bound.is_none_or(|b| b.key_id != k.id)).take(MAX_GUESSES).map(|k| from(k, user.clone(), any_port)));
    Ok(out)
}

/// Library keys the instance was created with: the only ones a freshly installed system accepts.
pub fn launched_with(cfg: &AppConfig, inst: &InstanceInfo) -> Vec<Candidate> {
    let authorized: Vec<String> = inst.ssh_authorized_keys.as_deref().unwrap_or("").lines().map(crate::sshkeys::key_body).collect();
    cfg.ssh_keys
        .iter()
        .filter(|k| !k.private_key.is_empty() && authorized.contains(&crate::sshkeys::key_body(&k.public_key)))
        .map(|k| Candidate { key_id: Some(k.id.clone()), label: k.name.clone(), private_key: k.private_key.clone(), user: None, port: 22 })
        .collect()
}

/// Remember a login that worked, replacing the previous one for that instance.
pub fn bind(cfg: &mut AppConfig, login: InstanceLogin) {
    cfg.instance_logins.retain(|l| l.instance_id != login.instance_id);
    cfg.instance_logins.push(login);
}

pub async fn forget(st: &AppState, instance_id: &str) -> Result<()> {
    let mut cfg = st.config.write().await;
    let before = cfg.instance_logins.len();
    cfg.instance_logins.retain(|l| l.instance_id != instance_id);
    if cfg.instance_logins.len() != before {
        save(st, &cfg).await?;
    }
    Ok(())
}

/// Which machine a login is for.
#[derive(Clone)]
pub struct Machine {
    pub account_id: String,
    pub instance_id: String,
    pub name: String,
    pub ip: String,
}

impl Machine {
    pub fn of(account_id: &str, i: &InstanceInfo) -> Self {
        Self { account_id: account_id.into(), instance_id: i.id.clone(), name: i.display_name.clone(), ip: i.public_ip.clone().unwrap_or_default() }
    }
}

/// Log in with the first candidate that works, then store and bind it.
pub async fn connect(st: &AppState, m: &Machine, cands: Vec<Candidate>) -> Result<(Ssh, InstanceLogin)> {
    ensure!(!cands.is_empty(), "面板没有能登录「{}」的私钥", m.name);
    let mut dead_ports: Vec<u16> = Vec::new();
    let mut last = None;
    for c in cands {
        if dead_ports.contains(&c.port) {
            continue;
        }
        let ssh = Ssh { host: m.ip.clone(), port: c.port, user: c.user.clone(), private_key: c.private_key.clone() };
        match remote::ssh_run(&ssh, "echo OCIPILOT_LOGIN_OK\n", Duration::from_secs(45)).await {
            Ok(o) if o.code == 0 && o.text.contains("OCIPILOT_LOGIN_OK") => {
                let mut cfg = st.config.write().await;
                let key_id = match c.key_id {
                    Some(id) => id,
                    None => crate::sshkeys::remember_private(&mut cfg, &c.private_key, &format!("{} 的登录密钥", m.name))?,
                };
                let login = InstanceLogin {
                    instance_id: m.instance_id.clone(),
                    account_id: m.account_id.clone(),
                    key_id,
                    user: o.user.clone(),
                    port: c.port,
                    verified_at: chrono::Utc::now().to_rfc3339(),
                };
                bind(&mut cfg, login.clone());
                save(st, &cfg).await?;
                return Ok((Ssh { user: Some(o.user), ..ssh }, login));
            }
            // e.g. root's "Please login as the user ubuntu" banner on Oracle images
            Ok(o) => last = Some(anyhow::anyhow!("「{}」登录后不能执行命令：{}", c.label, remote::tail(&o.text, 200))),
            Err(e) => {
                if !remote::is_rejected(&e) {
                    dead_ports.push(c.port);
                }
                last = Some(e.context(format!("用「{}」登录失败", c.label)));
            }
        }
    }
    Err(last.unwrap_or_else(|| anyhow::anyhow!("登录失败")))
}

/// Root access to a machine: its agent when that can run commands, else SSH.
pub async fn reach(ctx: &TaskCtx, st: &AppState, m: &Machine, cands: Vec<Candidate>) -> Result<Via> {
    if let Some(a) = crate::agent::hub().exec_agent_for(&m.instance_id, &m.ip).await {
        return Ok(Via::Agent(a));
    }
    ctx.log(format!("SSH 登录 {}（{}）…", m.name, m.ip)).await;
    let (ssh, l) = connect(st, m, cands).await?;
    ctx.log(format!("登录成功（用户 {}），这把密钥已绑定到「{}」", l.user, m.name)).await;
    Ok(Via::Ssh(ssh))
}

fn view(cfg: &AppConfig, l: &InstanceLogin) -> Value {
    json!({
        "instance_id": l.instance_id,
        "account_id": l.account_id,
        "key_id": l.key_id,
        "key_name": cfg.ssh_keys.iter().find(|k| k.id == l.key_id).map(|k| k.name.clone()),
        "user": l.user,
        "port": l.port,
        "verified_at": l.verified_at,
    })
}

async fn list(State(st): State<AppState>) -> ApiResult<Vec<Value>> {
    let cfg = st.config.read().await;
    Ok(Json(cfg.instance_logins.iter().map(|l| view(&cfg, l)).collect()))
}

async fn show(State(st): State<AppState>, Path((_, iid)): Path<(String, String)>) -> ApiResult<Value> {
    let cfg = st.config.read().await;
    Ok(Json(cfg.instance_logins.iter().find(|l| l.instance_id == iid).map(|l| view(&cfg, l)).unwrap_or(Value::Null)))
}

async fn test_and_bind(State(st): State<AppState>, Path((id, iid)): Path<(String, String)>, Query(q): Query<RegionQ>, Json(r): Json<LoginReq>) -> ApiResult<Value> {
    Ok(Json(do_test(&st, &id, &iid, &q.region, r).await?))
}

async fn do_test(st: &AppState, id: &str, iid: &str, region: &Option<String>, r: LoginReq) -> Result<Value> {
    let c = client_in(st, id, region).await?;
    let inst = crate::reinstall::instance(&c, iid).await?;
    let cands = candidates(&*st.config.read().await, &inst, &r)?;
    if cands.is_empty() {
        bail!("密钥库里没有可用的私钥，请粘贴或上传这台机器的私钥");
    }
    let (_, login) = connect(st, &Machine::of(id, &inst), cands).await?;
    let cfg = st.config.read().await;
    Ok(view(&cfg, &login))
}

async fn unbind(State(st): State<AppState>, Path((_, iid)): Path<(String, String)>) -> ApiResult<Value> {
    forget(&st, &iid).await?;
    Ok(Json(json!({ "ok": true })))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inst(authorized: Option<&str>) -> InstanceInfo {
        serde_json::from_value(json!({
            "id": "ocid1.instance.a", "display_name": "m", "lifecycle_state": "RUNNING", "shape": "s", "ocpus": 1.0, "memory_in_gbs": 1.0,
            "availability_domain": "ad", "region": "r", "time_created": "", "public_ip": "1.2.3.4", "private_ip": null, "ipv6": null, "vnic_id": null,
            "ssh_authorized_keys": authorized
        }))
        .unwrap()
    }

    #[test]
    fn best_login_comes_first() {
        let mut cfg = AppConfig::default();
        let [a, b, c] = ["a", "b", "c"].map(|n| crate::sshkeys::generate(n).unwrap());
        let public_only = SshKey { private_key: String::new(), ..crate::sshkeys::generate("pub").unwrap() };
        cfg.ssh_keys = vec![a.clone(), public_only.clone(), b.clone(), c.clone()];
        bind(&mut cfg, InstanceLogin { instance_id: "ocid1.instance.a".into(), account_id: "x".into(), key_id: c.id.clone(), user: "root".into(), port: 2222, verified_at: String::new() });

        // bound > launched with > the rest; public-only keys never
        let got = candidates(&cfg, &inst(Some(&b.public_key)), &LoginReq::default()).unwrap();
        assert_eq!(got.iter().map(|x| x.label.as_str()).collect::<Vec<_>>(), ["c", "b", "a"]);
        assert_eq!((got[0].user.as_deref(), got[0].port), (Some("root"), 2222));

        // an explicit choice is the only one tried
        let one = candidates(&cfg, &inst(None), &LoginReq { key_id: Some(a.id.clone()), port: Some(22), ..Default::default() }).unwrap();
        assert_eq!((one.len(), one[0].label.as_str(), one[0].port), (1, "a", 22));
        assert!(candidates(&cfg, &inst(None), &LoginReq { key_id: Some(public_only.id), ..Default::default() }).is_err());

        // pasting the public half says what is wrong
        let err = candidates(&cfg, &inst(None), &LoginReq { private_key: Some(a.public_key.clone()), ..Default::default() }).err().unwrap();
        assert!(err.to_string().contains("公钥"), "{err}");
        assert!(candidates(&cfg, &inst(None), &LoginReq { username: Some("-oProxyCommand=x".into()), ..Default::default() }).is_err());
    }

    #[test]
    fn one_login_per_instance() {
        let mut cfg = AppConfig::default();
        let l = |k: &str| InstanceLogin { instance_id: "i".into(), account_id: "x".into(), key_id: k.into(), user: "u".into(), port: 22, verified_at: String::new() };
        bind(&mut cfg, l("1"));
        bind(&mut cfg, l("2"));
        assert_eq!(cfg.instance_logins.len(), 1);
        assert_eq!(cfg.instance_logins[0].key_id, "2");
    }

    /// Against a real sshd: cargo test -- --ignored login_is_saved, with TEST_SSH_KEY=<file that
    /// opens root@127.0.0.1> and OCI_PILOT_DATA=<empty dir>.
    #[tokio::test]
    #[ignore]
    async fn login_is_saved_only_after_it_worked() {
        let pem = std::fs::read_to_string(std::env::var("TEST_SSH_KEY").unwrap()).unwrap();
        let dir = std::path::PathBuf::from(std::env::var("OCI_PILOT_DATA").unwrap());
        crate::crypto::init_master_key().unwrap();
        let st = crate::api::tests::test_state(&dir);
        let wrong = crate::sshkeys::generate("wrong").unwrap();
        let mut here = inst(None);
        here.public_ip = Some("127.0.0.1".into());
        let m = Machine::of("acc", &here);
        let paste = |k: &str| LoginReq { private_key: Some(k.into()), ..Default::default() };

        // refused: nothing is stored
        let c = candidates(&*st.config.read().await, &here, &paste(&wrong.private_key)).unwrap();
        let e = connect(&st, &m, c).await.err().unwrap();
        println!("{e:#}");
        assert!(st.config.read().await.ssh_keys.is_empty() && st.config.read().await.instance_logins.is_empty());

        // works: stored in the library and bound, with the user that got in
        let c = candidates(&*st.config.read().await, &here, &paste(&pem)).unwrap();
        let (_, l) = connect(&st, &m, c).await.unwrap();
        println!("{} {}", l.user, l.port);
        assert_eq!(st.config.read().await.ssh_keys[0].id, l.key_id);
        assert!(!std::fs::read_to_string(dir.join("config.json")).unwrap().contains("PRIVATE KEY"));

        // from then on nothing has to be given, even with other keys around
        st.config.write().await.ssh_keys.insert(0, wrong);
        let c = candidates(&*st.config.read().await, &here, &LoginReq::default()).unwrap();
        assert_eq!(connect(&st, &m, c).await.unwrap().1.key_id, l.key_id);
    }
}

//! SSH key library: panel-wide keys used to log in to instances, one of which can be the default.
//!
//! Private keys are sealed at rest like every other secret (see config.rs) and only leave the
//! panel through the explicit export endpoint. Every launch resolves its key with `resolve`, so
//! an instance is never created without one: explicit choice, account default, panel default,
//! and finally a freshly generated pair.
use crate::api::{ApiError, ApiResult, AppState, save};
use crate::config::{AccountConfig, AppConfig, SshKey};
use crate::grabber::GrabRequest;
use anyhow::{Context, Result, anyhow, bail, ensure};
use axum::extract::{Path, State};
use axum::http::header::CACHE_CONTROL;
use axum::response::IntoResponse;
use axum::routing::{get, patch, put};
use axum::{Json, Router};
use rsa::pkcs1::DecodeRsaPrivateKey;
use rsa::pkcs8::DecodePrivateKey;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use ssh_key::private::{Ed25519Keypair, RsaKeypair};
use ssh_key::{HashAlg, LineEnding, PrivateKey, PublicKey};
use uuid::Uuid;

/// `ssh_key_id` value that asks for a new pair even when a default exists.
pub const AUTO: &str = "auto";

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/ssh-keys", get(list).post(create))
        .route("/ssh-keys/default", put(set_default))
        .route("/ssh-keys/{id}", patch(rename).delete(remove))
        .route("/ssh-keys/{id}/export", get(export))
}

// ---------- key material ----------

/// New ed25519 pair as (public line, OpenSSH private key).
fn generate_pair(comment: &str) -> Result<(String, String)> {
    let pair = Ed25519Keypair::from_seed(&crate::crypto::random_bytes::<32>());
    let key = PrivateKey::new(pair.into(), comment)?;
    Ok((key.public_key().to_openssh()?, key.to_openssh(LineEnding::LF)?.to_string()))
}

/// Public line of a private key in OpenSSH, PKCS#1 or PKCS#8 form (the console hands out PKCS#1).
fn public_from_private(pem: &str, comment: &str) -> Result<String> {
    let pem = pem.trim();
    let public = if pem.contains("BEGIN OPENSSH PRIVATE KEY") {
        let key = PrivateKey::from_openssh(pem).context("无法解析 OpenSSH 私钥")?;
        ensure!(!key.is_encrypted(), "私钥有密码保护，请先用 ssh-keygen -p 去掉密码再导入");
        key.public_key().clone()
    } else if pem.contains("ENCRYPTED") {
        bail!("私钥有密码保护，请先用 ssh-keygen -p 去掉密码再导入");
    } else {
        let rsa = rsa::RsaPrivateKey::from_pkcs1_pem(pem)
            .or_else(|_| rsa::RsaPrivateKey::from_pkcs8_pem(pem))
            .map_err(|_| anyhow!("无法解析私钥：支持 OpenSSH 格式，或 PEM 格式的 RSA 私钥"))?;
        PrivateKey::from(RsaKeypair::try_from(&rsa)?).public_key().clone()
    };
    let mut public = public;
    public.set_comment(comment);
    Ok(public.to_openssh()?)
}

/// Algorithm + key data, i.e. the line without its comment.
pub fn key_body(line: &str) -> String {
    line.split_whitespace().take(2).collect::<Vec<_>>().join(" ")
}

/// Is this a private key the panel can log in with? Says so when it is the public half.
pub fn check_private(text: &str) -> Result<()> {
    if !text.contains("PRIVATE KEY") {
        ensure!(
            !["ssh-", "ecdsa-", "sk-"].iter().any(|p| text.trim_start().starts_with(p)) && !text.contains("PUBLIC KEY"),
            "这是公钥，登录机器需要对应的私钥（通常是不带 .pub 的那个文件，或创建实例时下载的 .key 文件）"
        );
        bail!("这不是私钥：内容应以 -----BEGIN … PRIVATE KEY----- 开头");
    }
    public_from_private(text, "").map(|_| ())
}

/// Light check for a pasted public key (may be several authorized_keys lines with options).
pub fn check_public(text: &str) -> Result<()> {
    ensure!(!text.contains("PRIVATE KEY"), "这是私钥，这里需要填公钥（ssh-ed25519 / ssh-rsa 开头的一行）");
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
        ensure!(
            ["ssh-", "ecdsa-", "sk-"].iter().any(|p| line.split_whitespace().any(|w| w.starts_with(p))),
            "SSH 公钥格式不正确，应以 ssh-ed25519、ssh-rsa 或 ecdsa- 开头"
        );
    }
    Ok(())
}

fn build(name: &str, public_key: String, private_key: String, source: &str) -> SshKey {
    SshKey {
        id: Uuid::new_v4().to_string(),
        name: name.to_string(),
        public_key,
        private_key,
        source: source.to_string(),
        created_at: chrono::Utc::now().to_rfc3339(),
    }
}

pub fn generate(name: &str) -> Result<SshKey> {
    let (public, private) = generate_pair("oci-pilot")?;
    Ok(build(name, public, private, "generated"))
}

/// Keep a private key that was pasted for a one-off login, so machines launched with the same
/// key match it from now on. Fills in the private half of a public-only entry; returns its id.
pub fn remember_private(cfg: &mut AppConfig, pem: &str, name: &str) -> Result<String> {
    let public = public_from_private(pem, "oci-pilot")?;
    let body = key_body(&public);
    if let Some(k) = cfg.ssh_keys.iter_mut().find(|k| key_body(&k.public_key) == body) {
        if k.private_key.is_empty() {
            k.private_key = pem.trim().to_string() + "\n";
        }
        return Ok(k.id.clone());
    }
    let key = build(name, public, pem.trim().to_string() + "\n", "imported");
    let id = key.id.clone();
    cfg.ssh_keys.push(key);
    Ok(id)
}

/// Merge keys from a backup. Never drops local keys: a lost private key means a lost machine.
pub fn merge(cfg: &mut AppConfig, incoming: Vec<SshKey>, default_id: Option<String>, replace_default: bool) {
    let default_body = incoming.iter().find(|k| Some(&k.id) == default_id.as_ref()).map(|k| key_body(&k.public_key));
    for k in incoming {
        match cfg.ssh_keys.iter_mut().find(|x| key_body(&x.public_key) == key_body(&k.public_key)) {
            Some(x) if x.private_key.is_empty() => x.private_key = k.private_key,
            Some(_) => {}
            None => cfg.ssh_keys.push(k),
        }
    }
    if (replace_default || cfg.default_ssh_key_id.is_none())
        && let Some(b) = default_body {
            cfg.default_ssh_key_id = cfg.ssh_keys.iter().find(|x| key_body(&x.public_key) == b).map(|x| x.id.clone());
        }
}

// ---------- choosing the key for a launch ----------

/// What the caller asked for; both empty = use the defaults.
#[derive(Debug, Clone, Default)]
pub struct Choice {
    pub key_id: Option<String>,
    pub public_key: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Resolved {
    /// Library id, when the key is in the library.
    pub id: Option<String>,
    pub name: String,
    pub generated: bool,
    #[serde(skip)]
    pub public_key: String,
}

fn from_library(k: &SshKey) -> Resolved {
    Resolved { id: Some(k.id.clone()), name: k.name.clone(), generated: false, public_key: k.public_key.clone() }
}

/// Key from the request or the defaults; None = a new pair has to be generated.
fn pick(cfg: &AppConfig, account: &AccountConfig, choice: &Choice) -> Result<Option<Resolved>> {
    let text = |s: &Option<String>| s.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(String::from);
    let raw = |public_key: String, name: &str| match cfg.ssh_keys.iter().find(|k| key_body(&k.public_key) == key_body(&public_key)) {
        // Only a single-line value is the same thing as the library key.
        Some(k) if public_key.lines().count() == 1 => from_library(k),
        _ => Resolved { id: None, name: name.into(), generated: false, public_key },
    };
    if let Some(id) = text(&choice.key_id) {
        if id == AUTO {
            return Ok(None);
        }
        let k = cfg.ssh_keys.iter().find(|k| k.id == id).context("所选的 SSH 密钥已被删除，请重新选择")?;
        return Ok(Some(from_library(k)));
    }
    if let Some(p) = text(&choice.public_key) {
        check_public(&p)?;
        return Ok(Some(raw(p, "自定义公钥")));
    }
    if let Some(p) = text(&account.default_ssh_pub_key) {
        return Ok(Some(raw(p, "账号默认公钥")));
    }
    Ok(default_key(cfg).map(from_library))
}

/// The key for a machine nobody chose one for: the default that was set, else the one most machines
/// are logged in to with. A new pair is only made when the library has none to log in with.
pub fn default_key(cfg: &AppConfig) -> Option<&SshKey> {
    if let Some(k) = cfg.default_ssh_key_id.as_ref().and_then(|id| cfg.ssh_keys.iter().find(|k| &k.id == id)) {
        return Some(k);
    }
    let used = |k: &SshKey| cfg.instance_logins.iter().filter(|l| l.key_id == k.id).count();
    // `rev`: of equals the oldest.
    cfg.ssh_keys.iter().rev().filter(|k| !k.private_key.is_empty()).max_by_key(|k| used(k))
}

fn auto_name(hint: &str) -> String {
    format!("{}-{}", hint.trim(), chrono::Utc::now().format("%m%d-%H%M%S"))
}

/// Pick the key for a launch. A generated pair is on disk before this returns, so the private
/// key cannot be lost once the instance exists.
pub async fn resolve(state: &AppState, account: &AccountConfig, choice: &Choice, name_hint: &str) -> Result<Resolved> {
    let mut cfg = state.config.write().await;
    if let Some(r) = pick(&cfg, account, choice)? {
        return Ok(r);
    }
    let key = generate(&auto_name(name_hint))?;
    let out = Resolved { generated: true, ..from_library(&key) };
    cfg.ssh_keys.push(key);
    if let Err(e) = save(state, &cfg).await {
        cfg.ssh_keys.pop();
        return Err(e.context("保存自动生成的 SSH 密钥失败，已取消创建"));
    }
    Ok(out)
}

/// Remove a pair generated for a launch that certainly did not happen.
pub async fn discard(state: &AppState, key: &Resolved) {
    let Some(id) = key.id.as_ref().filter(|_| key.generated) else { return };
    let mut cfg = state.config.write().await;
    // The user may have made it the default in the meantime.
    if cfg.default_ssh_key_id.as_ref() == Some(id) {
        return;
    }
    cfg.ssh_keys.retain(|k| &k.id != id);
    if let Err(e) = save(state, &cfg).await {
        tracing::warn!("清理未使用的 SSH 密钥失败：{:#}", e);
    }
}

/// Pin the key into a grab request so that restarts and re-runs keep using the same one.
/// None when the job resizes an existing instance and launches nothing.
pub async fn resolve_for_grab(state: &AppState, account: &AccountConfig, req: &mut GrabRequest) -> Result<Option<Resolved>> {
    if req.existing_instance().is_some() {
        return Ok(None);
    }
    let choice = Choice { key_id: req.ssh_key_id.clone(), public_key: req.ssh_public_key.clone() };
    let r = resolve(state, account, &choice, &req.display_name).await?;
    pin(req, &r);
    Ok(Some(r))
}

/// Like `resolve_for_grab`, but accounts that need a new pair share the one in `generated`.
pub async fn resolve_for_batch(state: &AppState, account: &AccountConfig, req: &mut GrabRequest, generated: &mut Option<Resolved>) -> Result<()> {
    if let Some(shared) = generated.as_ref() {
        let choice = Choice { key_id: req.ssh_key_id.clone(), public_key: req.ssh_public_key.clone() };
        if req.existing_instance().is_none() && pick(&*state.config.read().await, account, &choice)?.is_none() {
            pin(req, shared);
            return Ok(());
        }
    }
    if let Some(r) = resolve_for_grab(state, account, req).await?.filter(|r| r.generated) {
        *generated = Some(r);
    }
    Ok(())
}

fn pin(req: &mut GrabRequest, key: &Resolved) {
    req.ssh_key_id = key.id.clone();
    req.ssh_public_key = Some(key.public_key.clone());
}

/// CLI variant: no server state to update, so a generated private key goes to its own file.
pub fn resolve_cli(cfg: &AppConfig, account: &AccountConfig, name_hint: &str) -> Result<String> {
    if let Some(r) = pick(cfg, account, &Choice::default())? {
        return Ok(r.public_key);
    }
    let key = generate(&auto_name(name_hint))?;
    let path = crate::crypto::data_dir().join("ssh-keys").join(format!("{}.key", file_stem(&key.name)));
    crate::crypto::write_secret_file(&path, &key.private_key)?;
    println!("没有配置默认 SSH 密钥，已自动生成，私钥保存在 {}", path.display());
    Ok(key.public_key)
}

fn file_stem(name: &str) -> String {
    let s: String = name.chars().map(|c| if c.is_alphanumeric() || "-_.".contains(c) { c } else { '-' }).collect();
    let s = s.trim_matches(['.', '-']).to_string();
    if s.is_empty() { "ssh-key".into() } else { s }
}

// ---------- endpoints ----------

#[derive(Serialize)]
struct SshKeyView {
    id: String,
    name: String,
    public_key: String,
    fingerprint: String,
    algorithm: String,
    has_private_key: bool,
    is_default: bool,
    source: String,
    created_at: String,
    /// Accounts whose own default is this key.
    account_ids: Vec<String>,
}

fn view(cfg: &AppConfig, k: &SshKey) -> SshKeyView {
    let parsed = PublicKey::from_openssh(&k.public_key).ok();
    let body = key_body(&k.public_key);
    SshKeyView {
        id: k.id.clone(),
        name: k.name.clone(),
        public_key: k.public_key.clone(),
        fingerprint: parsed.as_ref().map(|p| p.fingerprint(HashAlg::Sha256).to_string()).unwrap_or_default(),
        algorithm: parsed.map(|p| p.algorithm().to_string()).unwrap_or_default(),
        has_private_key: !k.private_key.is_empty(),
        is_default: default_key(cfg).is_some_and(|d| d.id == k.id),
        source: k.source.clone(),
        created_at: k.created_at.clone(),
        account_ids: accounts_using(cfg, &body).map(|a| a.id.clone()).collect(),
    }
}

fn accounts_using<'a>(cfg: &'a AppConfig, body: &'a str) -> impl Iterator<Item = &'a AccountConfig> {
    cfg.accounts.iter().filter(move |a| a.default_ssh_pub_key.as_deref().is_some_and(|p| p.lines().any(|l| key_body(l) == body)))
}

async fn list(State(st): State<AppState>) -> ApiResult<Vec<SshKeyView>> {
    let cfg = st.config.read().await;
    Ok(Json(cfg.ssh_keys.iter().rev().map(|k| view(&cfg, k)).collect()))
}

#[derive(Deserialize)]
struct CreateReq {
    name: String,
    /// Both empty = generate a pair.
    #[serde(default)]
    public_key: String,
    #[serde(default)]
    private_key: String,
    #[serde(default)]
    set_default: bool,
}

fn build_from_request(r: &CreateReq) -> Result<SshKey> {
    let name = r.name.trim();
    ensure!(!name.is_empty(), "请填写密钥名称");
    let (public, private) = (r.public_key.trim(), r.private_key.trim());
    if !private.is_empty() {
        let derived = public_from_private(private, "oci-pilot")?;
        ensure!(public.is_empty() || key_body(public) == key_body(&derived), "公钥和私钥不是一对");
        // OpenSSH refuses private key files without a trailing newline.
        let private = format!("{}\n", private.replace("\r\n", "\n"));
        return Ok(build(name, derived, private, "imported"));
    }
    if !public.is_empty() {
        check_public(public)?;
        let parsed = PublicKey::from_openssh(public).context("无法解析公钥，请粘贴完整的一行")?;
        return Ok(build(name, parsed.to_openssh()?, String::new(), "imported"));
    }
    generate(name)
}

async fn create(State(st): State<AppState>, Json(r): Json<CreateReq>) -> ApiResult<SshKeyView> {
    let key = build_from_request(&r)?;
    let mut cfg = st.config.write().await;
    let body = key_body(&key.public_key);
    let id = match cfg.ssh_keys.iter_mut().find(|k| key_body(&k.public_key) == body) {
        // Adding the private half to a key that was stored as public only.
        Some(k) if k.private_key.is_empty() && !key.private_key.is_empty() => {
            k.private_key = key.private_key;
            k.id.clone()
        }
        Some(k) => return Err(ApiError(anyhow!("这个密钥已经在库里了：{}", k.name))),
        None => {
            let id = key.id.clone();
            cfg.ssh_keys.push(key);
            id
        }
    };
    if r.set_default {
        cfg.default_ssh_key_id = Some(id.clone());
    }
    save(&st, &cfg).await?;
    let k = cfg.ssh_keys.iter().find(|k| k.id == id).context("密钥不存在")?;
    Ok(Json(view(&cfg, k)))
}

#[derive(Deserialize)]
struct RenameReq {
    name: String,
}

async fn rename(State(st): State<AppState>, Path(id): Path<String>, Json(r): Json<RenameReq>) -> ApiResult<Value> {
    let name = r.name.trim();
    if name.is_empty() {
        return Err(ApiError(anyhow!("请填写密钥名称")));
    }
    let mut cfg = st.config.write().await;
    cfg.ssh_keys.iter_mut().find(|k| k.id == id).context("密钥不存在")?.name = name.to_string();
    save(&st, &cfg).await?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct DefaultReq {
    /// null clears the default
    id: Option<String>,
}

async fn set_default(State(st): State<AppState>, Json(r): Json<DefaultReq>) -> ApiResult<Value> {
    let mut cfg = st.config.write().await;
    if let Some(id) = &r.id
        && !cfg.ssh_keys.iter().any(|k| &k.id == id) {
            return Err(ApiError(anyhow!("密钥不存在")));
        }
    cfg.default_ssh_key_id = r.id;
    save(&st, &cfg).await?;
    Ok(Json(json!({ "ok": true })))
}

async fn remove(State(st): State<AppState>, Path(id): Path<String>) -> ApiResult<Value> {
    let running = st.grabber.list_jobs().await;
    if let Some(j) = running.iter().find(|j| (j.status == "RUNNING" || j.status == "QUEUED") && j.request.as_ref().is_some_and(|r| r.ssh_key_id.as_ref() == Some(&id))) {
        return Err(ApiError(anyhow!("抢机任务「{}」正在使用这个密钥，请先停止任务", j.display_name)));
    }
    let mut cfg = st.config.write().await;
    let body = key_body(&cfg.ssh_keys.iter().find(|k| k.id == id).context("密钥不存在")?.public_key);
    let used: Vec<String> = accounts_using(&cfg, &body).map(AccountConfig::label).collect();
    if !used.is_empty() {
        return Err(ApiError(anyhow!("它是这些账号的默认密钥，请先在账号「编辑」里更换：{}", used.join("、"))));
    }
    cfg.ssh_keys.retain(|k| k.id != id);
    cfg.instance_logins.retain(|l| l.key_id != id);
    if cfg.default_ssh_key_id.as_ref() == Some(&id) {
        cfg.default_ssh_key_id = None;
    }
    save(&st, &cfg).await?;
    Ok(Json(json!({ "ok": true })))
}

async fn export(State(st): State<AppState>, Path(id): Path<String>) -> Result<impl IntoResponse, ApiError> {
    let cfg = st.config.read().await;
    let k = cfg.ssh_keys.iter().find(|k| k.id == id).context("密钥不存在")?;
    if k.private_key.is_empty() {
        return Err(ApiError(anyhow!("库里只有这个密钥的公钥，没有私钥可以导出")));
    }
    let body = json!({ "filename": format!("{}.key", file_stem(&k.name)), "private_key": k.private_key, "public_key": k.public_key });
    Ok(([(CACHE_CONTROL, "no-store")], Json(body)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rsa::pkcs1::EncodeRsaPrivateKey;
    use rsa::pkcs8::EncodePrivateKey;

    fn account(default: Option<&str>) -> AccountConfig {
        crate::config::parse_oci_ini("a".into(), "user=u\nfingerprint=f\ntenancy=t\nregion=r", "k".into(), default.map(String::from)).unwrap()
    }

    #[test]
    fn pasted_key_is_remembered_once() {
        let mut cfg = AppConfig::default();
        let k = generate("x").unwrap();
        // first time: a new imported entry, with the public half derived
        let id = remember_private(&mut cfg, &k.private_key, "m1 的登录密钥").unwrap();
        assert_eq!(cfg.ssh_keys.len(), 1);
        assert_eq!((cfg.ssh_keys[0].id.as_str(), cfg.ssh_keys[0].name.as_str()), (id.as_str(), "m1 的登录密钥"));
        assert_eq!(key_body(&cfg.ssh_keys[0].public_key), key_body(&k.public_key));
        assert_eq!(cfg.ssh_keys[0].source, "imported");
        // same key again (pasted for another machine): no duplicate
        assert_eq!(remember_private(&mut cfg, &k.private_key, "m2 的登录密钥").unwrap(), id);
        assert_eq!(cfg.ssh_keys.len(), 1);
        // a public-only entry gets its private half filled in
        let other = generate("y").unwrap();
        cfg.ssh_keys.push(SshKey { private_key: String::new(), ..other.clone() });
        assert_eq!(remember_private(&mut cfg, &other.private_key, "z").unwrap(), other.id);
        assert_eq!(cfg.ssh_keys.len(), 2);
        assert!(!cfg.ssh_keys[1].private_key.is_empty());
        assert!(remember_private(&mut cfg, "not a key", "w").is_err());
    }

    #[test]
    fn generated_pair_roundtrips() {
        let k = generate("x").unwrap();
        assert!(k.public_key.starts_with("ssh-ed25519 "));
        assert!(k.private_key.ends_with("-----END OPENSSH PRIVATE KEY-----\n"));
        assert_eq!(key_body(&public_from_private(&k.private_key, "c").unwrap()), key_body(&k.public_key));
        assert_ne!(generate("x").unwrap().public_key, k.public_key);
    }

    #[test]
    fn rsa_pem_import() {
        let rsa = rsa::RsaPrivateKey::new(&mut rsa::rand_core::OsRng, 2048).unwrap();
        let p1 = rsa.to_pkcs1_pem(rsa::pkcs1::LineEnding::LF).unwrap();
        let p8 = rsa.to_pkcs8_pem(rsa::pkcs8::LineEnding::LF).unwrap();
        let a = public_from_private(&p1, "").unwrap();
        assert!(a.starts_with("ssh-rsa "));
        assert_eq!(a, public_from_private(&p8, "").unwrap());
        assert!(public_from_private("nonsense", "").is_err());
    }

    #[test]
    fn resolution_order() {
        let (one, two, acc) = (generate("one").unwrap(), generate("two").unwrap(), generate("acc").unwrap());
        let mut cfg = AppConfig { ssh_keys: vec![one.clone(), two.clone()], ..Default::default() };
        let none = Choice::default();
        // Nothing to log in with: a pair has to be generated.
        assert!(pick(&AppConfig::default(), &account(None), &none).unwrap().is_none());
        // No default set: a key that is there is used again, the one with the most machines first.
        assert_eq!(pick(&cfg, &account(None), &none).unwrap().unwrap().id, Some(one.id.clone()));
        cfg.instance_logins = vec![serde_json::from_value(serde_json::json!({ "instance_id": "i", "account_id": "a", "key_id": two.id, "user": "ubuntu", "port": 22, "verified_at": "" })).unwrap()];
        assert_eq!(pick(&cfg, &account(None), &none).unwrap().unwrap().id, Some(two.id.clone()));
        cfg.default_ssh_key_id = Some(one.id.clone());
        assert_eq!(pick(&cfg, &account(None), &none).unwrap().unwrap().id, Some(one.id.clone()));
        // Account default beats the panel default.
        let with_acc = account(Some(&acc.public_key));
        assert_eq!(pick(&cfg, &with_acc, &none).unwrap().unwrap().public_key, acc.public_key);
        // An explicit choice beats both.
        let by_id = Choice { key_id: Some(two.id.clone()), public_key: None };
        assert_eq!(pick(&cfg, &with_acc, &by_id).unwrap().unwrap().id, Some(two.id.clone()));
        let auto = Choice { key_id: Some(AUTO.into()), public_key: None };
        assert!(pick(&cfg, &with_acc, &auto).unwrap().is_none());
        // Never silently fall back when the chosen key is gone.
        let gone = Choice { key_id: Some("gone".into()), public_key: Some(two.public_key.clone()) };
        assert!(pick(&cfg, &with_acc, &gone).is_err());
        let private = Choice { key_id: None, public_key: Some(one.private_key.clone()) };
        assert!(pick(&cfg, &with_acc, &private).is_err());
    }

    #[test]
    fn backup_merge_keeps_local_keys() {
        let (local, remote) = (generate("local").unwrap(), generate("remote").unwrap());
        let mut cfg = AppConfig { ssh_keys: vec![local.clone()], default_ssh_key_id: Some(local.id.clone()), ..Default::default() };
        merge(&mut cfg, vec![], None, true);
        assert_eq!(cfg.default_ssh_key_id, Some(local.id.clone()));
        merge(&mut cfg, vec![remote.clone(), local.clone()], Some(remote.id.clone()), false);
        assert_eq!(cfg.ssh_keys.len(), 2);
        assert_eq!(cfg.default_ssh_key_id, Some(local.id));
        merge(&mut cfg, vec![remote.clone()], Some(remote.id.clone()), true);
        assert_eq!(cfg.default_ssh_key_id, Some(remote.id));
    }

    #[test]
    fn export_names_are_safe() {
        assert_eq!(file_stem("../a b/c"), "a-b-c");
        assert_eq!(file_stem("主力 key"), "主力-key");
        assert_eq!(file_stem("///"), "ssh-key");
    }
}

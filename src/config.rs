use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccountConfig {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub tenancy_name: Option<String>,
    #[serde(default)]
    pub user_email: Option<String>,
    pub user: String,
    pub fingerprint: String,
    pub tenancy: String,
    pub region: String,
    pub private_key_pem: String,
    #[serde(default)]
    pub compartment_id: Option<String>,
    #[serde(default)]
    pub default_ssh_pub_key: Option<String>,
    /// Optional outbound proxy for this account: http://, https://, socks5:// or socks5h://
    #[serde(default)]
    pub proxy: Option<String>,
    /// Regions the tenancy is subscribed to (home region first). Empty = only `region`.
    #[serde(default)]
    pub subscribed_regions: Vec<String>,
    #[serde(default)]
    pub home_region: Option<String>,
    /// Cached tenancy classification: FREE | TRIAL | PAYG | PAID (trial or PAYG) | UNKNOWN
    #[serde(default)]
    pub account_type: Option<String>,
    /// When the free trial ends or ended, as Oracle says.
    #[serde(default)]
    pub trial_ends_at: Option<String>,
    /// When `account_type` was last read from Oracle (RFC 3339).
    #[serde(default)]
    pub plan_checked_at: Option<String>,
    #[serde(default)]
    pub note: Option<String>,
    /// Free-form group label ("家庭", "客户A"…) used to scope the console to a set of accounts.
    #[serde(default)]
    pub group: Option<String>,
    /// ISO-8601 timestamp when the OCI tenancy (or root user) was created.
    #[serde(default)]
    pub created_at: Option<String>,
    /// By default OCI API calls go out through an online Agent bound to this account (its own
    /// instance, i.e. its own IP). true = never do that for this account.
    #[serde(default)]
    pub agent_proxy_off: bool,
    /// The machine whose Agent carries this account's API calls: an instance OCID, or the id of a
    /// node on another server. None = any online one of this account.
    #[serde(default)]
    pub exit_via: Option<String>,
}

fn utc(iso: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    chrono::DateTime::parse_from_rfc3339(iso).ok().map(|t| t.with_timezone(&chrono::Utc))
}

impl AccountConfig {
    pub fn regions(&self) -> Vec<String> {
        if self.subscribed_regions.is_empty() {
            vec![self.region.clone()]
        } else {
            self.subscribed_regions.clone()
        }
    }

    pub fn label(&self) -> String {
        self.tenancy_name.clone().filter(|s| !s.is_empty()).unwrap_or_else(|| self.name.clone())
    }

    pub fn effective_compartment(&self) -> &str {
        self.compartment_id
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&self.tenancy)
    }

    pub fn effective_account_type(&self) -> Option<String> {
        let raw = self.account_type.as_deref()?;
        let kind = match raw {
            // The trial ran out since the last look. An upgrade shows up with the next one.
            "TRIAL" if self.trial_left().is_some_and(|d| d <= chrono::Duration::zero()) => "FREE",
            "PAID" => match (self.age_days()?, self.plan_checked_at.as_deref().and_then(utc), self.created_at.as_deref().and_then(utc)) {
                (days, ..) if days < 30 => "TRIAL",
                // Paid limits seen well after the trial. Seen before, they say nothing about now.
                (_, Some(checked), Some(born)) if checked - born > chrono::Duration::days(31) => "PAYG",
                _ => "UNKNOWN",
            },
            other => other,
        };
        Some(kind.to_string())
    }

    pub fn age_days(&self) -> Option<i64> {
        Some((chrono::Utc::now() - self.created_at.as_deref().and_then(utc)?).num_days().max(0))
    }

    fn trial_left(&self) -> Option<chrono::Duration> {
        Some(utc(self.trial_ends_at.as_deref()?)? - chrono::Utc::now())
    }

    /// The day it ends counts as one.
    pub fn trial_days_left(&self) -> Option<i64> {
        if self.effective_account_type().as_deref() != Some("TRIAL") {
            return None;
        }
        match self.trial_left() {
            Some(d) => Some((d.num_seconds() + 86_399) / 86_400),
            None => Some((30 - self.age_days()?).max(0)),
        }
    }

    pub fn redacted(&self) -> AccountSummary {
        AccountSummary {
            id: self.id.clone(),
            name: self.name.clone(),
            tenancy_name: self.tenancy_name.clone(),
            user_email: self.user_email.clone(),
            user: self.user.clone(),
            fingerprint: self.fingerprint.clone(),
            tenancy: self.tenancy.clone(),
            region: self.region.clone(),
            compartment_id: self.compartment_id.clone(),
            has_private_key: !self.private_key_pem.trim().is_empty(),
            default_ssh_pub_key: self.default_ssh_pub_key.clone(),
            proxy: self.proxy.as_deref().map(redact_proxy),
            subscribed_regions: self.regions(),
            home_region: self.home_region.clone(),
            account_type: self.effective_account_type(),
            note: self.note.clone(),
            group: self.group.clone(),
            created_at: self.created_at.clone(),
            trial_days_left: self.trial_days_left(),
            trial_ends_at: self.trial_ends_at.clone(),
            use_agent_proxy: !self.agent_proxy_off,
            exit_via: self.exit_via.clone(),
            agent_online_ip: None,
            exit_name: None,
            exit_fallback: false,
            egress: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccountSummary {
    pub id: String,
    pub name: String,
    pub tenancy_name: Option<String>,
    pub user_email: Option<String>,
    pub user: String,
    pub fingerprint: String,
    pub tenancy: String,
    pub region: String,
    pub compartment_id: Option<String>,
    pub has_private_key: bool,
    pub default_ssh_pub_key: Option<String>,
    pub proxy: Option<String>,
    pub subscribed_regions: Vec<String>,
    pub home_region: Option<String>,
    pub account_type: Option<String>,
    pub note: Option<String>,
    pub group: Option<String>,
    pub created_at: Option<String>,
    pub trial_days_left: Option<i64>,
    pub trial_ends_at: Option<String>,
    pub use_agent_proxy: bool,
    #[serde(default)]
    pub agent_online_ip: Option<String>,
    /// The machine chosen by hand, if any.
    #[serde(default)]
    pub exit_via: Option<String>,
    /// The machine in use right now; `exit_fallback`: another one than the chosen, which is offline.
    #[serde(default)]
    pub exit_name: Option<String>,
    #[serde(default)]
    pub exit_fallback: bool,
    /// How its latest API request left (filled in by the API layer).
    pub egress: Option<crate::oci::Egress>,
}

/// Hide proxy credentials: socks5://user:pass@host:1080 -> socks5://user:***@host:1080
pub fn redact_proxy(p: &str) -> String {
    if let Some((scheme, rest)) = p.split_once("://")
        && let Some((cred, host)) = rest.rsplit_once('@') {
            let user = cred.split(':').next().unwrap_or("");
            return format!("{}://{}:***@{}", scheme, user, host);
        }
    p.to_string()
}

pub const SECRET_MASK: &str = "••••••••";

impl NotifyConfig {
    pub fn redacted(&self) -> Self {
        let mask = |s: &str| if s.trim().is_empty() { String::new() } else { SECRET_MASK.to_string() };
        Self {
            telegram_bot_token: mask(&self.telegram_bot_token),
            webhook_url: mask(&self.webhook_url),
            bark_url: mask(&self.bark_url),
            serverchan_key: mask(&self.serverchan_key),
            pushplus_token: mask(&self.pushplus_token),
            dingtalk_webhook: mask(&self.dingtalk_webhook),
            feishu_webhook: mask(&self.feishu_webhook),
            wecom_webhook: mask(&self.wecom_webhook),
            smtp_password: mask(&self.smtp_password),
            ..self.clone()
        }
    }

    pub fn merge_redacted(&self, mut next: Self) -> Self {
        let keep = |incoming: &mut String, cur: &str| {
            if incoming.trim() == SECRET_MASK {
                *incoming = cur.to_string();
            }
        };
        keep(&mut next.telegram_bot_token, &self.telegram_bot_token);
        keep(&mut next.webhook_url, &self.webhook_url);
        keep(&mut next.bark_url, &self.bark_url);
        keep(&mut next.serverchan_key, &self.serverchan_key);
        keep(&mut next.pushplus_token, &self.pushplus_token);
        keep(&mut next.dingtalk_webhook, &self.dingtalk_webhook);
        keep(&mut next.feishu_webhook, &self.feishu_webhook);
        keep(&mut next.wecom_webhook, &self.wecom_webhook);
        keep(&mut next.smtp_password, &self.smtp_password);
        next
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct NotifyConfig {
    #[serde(default)]
    pub telegram_bot_token: String,
    #[serde(default)]
    pub telegram_chat_id: String,
    #[serde(default)]
    pub webhook_url: String,
    /// Bark full URL incl. key, e.g. https://api.day.app/XXXX
    #[serde(default)]
    pub bark_url: String,
    #[serde(default)]
    pub serverchan_key: String,
    #[serde(default)]
    pub pushplus_token: String,
    #[serde(default)]
    pub dingtalk_webhook: String,
    #[serde(default)]
    pub feishu_webhook: String,
    #[serde(default)]
    pub wecom_webhook: String,
    #[serde(default)]
    pub smtp_host: String,
    #[serde(default)]
    pub smtp_port: u16,
    /// "tls" (implicit, 465) | "starttls" (587) | "none"
    #[serde(default)]
    pub smtp_security: String,
    #[serde(default)]
    pub smtp_user: String,
    /// sealed at rest
    #[serde(default)]
    pub smtp_password: String,
    #[serde(default)]
    pub smtp_from: String,
    /// comma separated
    #[serde(default)]
    pub smtp_to: String,
    /// Answer commands sent to the Telegram bot (long polling).
    #[serde(default)]
    pub telegram_commands: bool,
}

impl NotifyConfig {
    /// Is there any channel a message could go to?
    pub fn any_channel(&self) -> bool {
        let set = |s: &String| !s.trim().is_empty();
        (set(&self.telegram_bot_token) && set(&self.telegram_chat_id))
            || (set(&self.smtp_host) && set(&self.smtp_to))
            || [&self.webhook_url, &self.bark_url, &self.serverchan_key, &self.pushplus_token, &self.dingtalk_webhook, &self.feishu_webhook, &self.wecom_webhook]
                .into_iter()
                .any(set)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredToken {
    pub id: String,
    pub name: String,
    /// sha256 hex of the bearer value
    pub hash: String,
    pub prefix: String,
    pub created_at: String,
    #[serde(default)]
    pub last_used_at: Option<String>,
    /// "session" (browser login) | "api" (external automation)
    pub kind: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SecurityConfig {
    /// base32 TOTP secret (sealed at rest). Empty = 2FA off.
    #[serde(default)]
    pub totp_secret: String,
    #[serde(default)]
    pub tokens: Vec<StoredToken>,
    /// Kept apart from `tokens`, so that they never open the panel's own API.
    #[serde(default)]
    pub ai_tokens: Vec<AiToken>,
}

/// A connected AI agent (see mcp.rs).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AiToken {
    pub id: String,
    pub name: String,
    /// sha256 hex of the bearer value
    pub hash: String,
    /// false = may only look.
    #[serde(default)]
    pub can_act: bool,
    /// Commands on machines run without asking each time.
    #[serde(default)]
    pub free_exec: bool,
    pub created_at: String,
    #[serde(default)]
    pub last_used_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WatchConfig {
    /// Alert when an agent stops reporting while its machine should be up
    #[serde(default = "yes")]
    pub alert_agent_offline: bool,
}

impl Default for WatchConfig {
    fn default() -> Self {
        Self { alert_agent_offline: true }
    }
}

fn yes() -> bool {
    true
}

/// A key pair of the SSH key library (see sshkeys.rs).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SshKey {
    pub id: String,
    pub name: String,
    pub public_key: String,
    /// Sealed at rest. Empty when only the public key was imported.
    #[serde(default)]
    pub private_key: String,
    /// "generated" | "imported"
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub created_at: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AppConfig {
    #[serde(default)]
    pub accounts: Vec<AccountConfig>,
    #[serde(default)]
    pub ssh_keys: Vec<SshKey>,
    /// Key used when neither the request nor the account names one.
    #[serde(default)]
    pub default_ssh_key_id: Option<String>,
    #[serde(default)]
    pub notify: NotifyConfig,
    /// UI edition: "full" or "lite" (fewer menus for individual users). None = OCI_PILOT_EDITION or full.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edition: Option<String>,
    /// pbkdf2 hash (legacy plaintext is migrated on load)
    #[serde(default)]
    pub panel_password: String,
    #[serde(default)]
    pub security: SecurityConfig,
    #[serde(default)]
    pub watch: WatchConfig,
    #[serde(default)]
    pub automation: AutomationConfig,
    #[serde(default)]
    pub agents: Vec<AgentNodeConfig>,
    /// Logins that worked, one per instance (see logins.rs).
    #[serde(default)]
    pub instance_logins: Vec<InstanceLogin>,
    /// Proxies handed out automatically to accounts that have none (see proxypool.rs).
    #[serde(default)]
    pub proxy_pool: Vec<String>,
    /// The address machines reach the panel at, learned from the browser.
    #[serde(default)]
    pub public_url: Option<String>,
    /// Always 1: 0.6.3 and 0.6.4 switch their patrol on in a file without it (after going back to them).
    #[serde(default)]
    pub defaults_round: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstanceLogin {
    pub instance_id: String,
    pub account_id: String,
    /// Key in the library (which holds the sealed private key).
    pub key_id: String,
    pub user: String,
    pub port: u16,
    pub verified_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentNodeConfig {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub account_id: Option<String>,
    pub token: String,
    pub created_at: String,
    /// The instance it runs on: set when installed from the panel, corrected by what it reports.
    #[serde(default)]
    pub instance_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SnapshotPolicy {
    #[serde(default)]
    pub id: String,
    pub account_id: String,
    pub region: String,
    /// "boot" | "block"
    pub volume_kind: String,
    pub volume_id: String,
    #[serde(default)]
    pub volume_name: String,
    /// Run every N hours (24 = daily, 168 = weekly)
    pub every_hours: u64,
    /// Preferred hour of day in Beijing time (0-23) for daily/weekly policies
    #[serde(default)]
    pub at_hour: Option<u32>,
    /// How many automatic backups to keep
    pub keep: u32,
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default)]
    pub last_run_at: Option<String>,
    #[serde(default)]
    pub last_result: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DnsProvider {
    #[serde(default)]
    pub id: String,
    /// cloudflare | aliyun | dnspod | namecheap
    pub kind: String,
    pub name: String,
    /// Aliyun AccessKeyId / DNSPod ID (empty for Cloudflare, Namecheap)
    #[serde(default)]
    pub key_id: String,
    /// Cloudflare API token / Aliyun secret / DNSPod token / Namecheap DDNS password. Sealed at rest.
    #[serde(default)]
    pub secret: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DdnsRecord {
    #[serde(default)]
    pub id: String,
    pub provider_id: String,
    pub account_id: String,
    pub region: String,
    pub instance_id: String,
    #[serde(default)]
    pub instance_name: String,
    /// Full host name, e.g. vps.example.com
    pub fqdn: String,
    /// Zone / root domain, e.g. example.com
    pub zone: String,
    /// "A" | "AAAA"
    pub record_type: String,
    #[serde(default)]
    pub proxied: bool,
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default)]
    pub last_ip: Option<String>,
    #[serde(default)]
    pub last_sync_at: Option<String>,
    #[serde(default)]
    pub last_result: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstanceRef {
    pub account_id: String,
    pub region: String,
    pub instance_id: String,
    #[serde(default)]
    pub instance_name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WfTrigger {
    /// every_min > 0, or daily_at "HH:MM" (Beijing time)
    Schedule {
        #[serde(default)]
        every_min: u64,
        #[serde(default)]
        daily_at: String,
    },
    InstanceStopped,
    EgressExceeded,
    GrabSucceeded,
    IpChanged,
    AccountFailed,
    /// An agent stopped reporting
    AgentOffline,
    /// A new machine is up and the panel can get into it
    MachineReady,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WfAction {
    Notify {
        #[serde(default)]
        title: String,
        #[serde(default)]
        message: String,
    },
    /// START | STOP | SOFTSTOP | SOFTRESET | RESET. target None = the event's instance.
    Power {
        action: String,
        #[serde(default)]
        target: Option<InstanceRef>,
    },
    ChangeIp {
        #[serde(default)]
        target: Option<InstanceRef>,
    },
    DdnsSync,
    Webhook {
        url: String,
        #[serde(default)]
        body: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Workflow {
    #[serde(default)]
    pub id: String,
    pub name: String,
    #[serde(default = "yes")]
    pub enabled: bool,
    pub trigger: WfTrigger,
    /// Only for events of these accounts (empty = all)
    #[serde(default)]
    pub account_ids: Vec<String>,
    /// Only for instances whose name contains this text (empty = all)
    #[serde(default)]
    pub instance_match: String,
    pub actions: Vec<WfAction>,
    #[serde(default)]
    pub last_run_at: Option<String>,
    #[serde(default)]
    pub last_result: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AutomationConfig {
    #[serde(default)]
    pub snapshots: Vec<SnapshotPolicy>,
    #[serde(default)]
    pub dns_providers: Vec<DnsProvider>,
    #[serde(default)]
    pub ddns_records: Vec<DdnsRecord>,
    #[serde(default)]
    pub workflows: Vec<Workflow>,
}

pub fn default_config_path() -> PathBuf {
    crate::crypto::data_dir().join("config.json")
}

/// Load config and decrypt secrets into memory. Plaintext legacy secrets are
/// encrypted (after taking a one-time backup copy of the old file).
pub fn load_config(path: &Path) -> Result<AppConfig> {
    if !path.exists() {
        return Ok(AppConfig::default());
    }
    let raw = fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let mut cfg: AppConfig = serde_json::from_str(&raw).context("parsing config.json")?;

    let needs_migration = cfg.accounts.iter().any(|a| !a.private_key_pem.is_empty() && !crate::crypto::is_encrypted(&a.private_key_pem))
        || (!cfg.panel_password.is_empty() && !crate::crypto::is_password_hash(&cfg.panel_password));

    for a in &mut cfg.accounts {
        a.private_key_pem = crate::crypto::open(&a.private_key_pem).with_context(|| format!("decrypting key of account {}", a.name))?;
        if let Some(p) = a.proxy.as_mut() {
            *p = crate::crypto::open(p)?;
        }
    }
    for k in &mut cfg.ssh_keys {
        k.private_key = crate::crypto::open(&k.private_key).with_context(|| format!("decrypting SSH key {}", k.name))?;
    }
    cfg.security.totp_secret = crate::crypto::open(&cfg.security.totp_secret)?;
    cfg.notify.smtp_password = crate::crypto::open(&cfg.notify.smtp_password)?;
    cfg.notify.telegram_bot_token = crate::crypto::open(&cfg.notify.telegram_bot_token)?;
    cfg.notify.webhook_url = crate::crypto::open(&cfg.notify.webhook_url)?;
    cfg.notify.bark_url = crate::crypto::open(&cfg.notify.bark_url)?;
    cfg.notify.serverchan_key = crate::crypto::open(&cfg.notify.serverchan_key)?;
    cfg.notify.pushplus_token = crate::crypto::open(&cfg.notify.pushplus_token)?;
    cfg.notify.dingtalk_webhook = crate::crypto::open(&cfg.notify.dingtalk_webhook)?;
    cfg.notify.feishu_webhook = crate::crypto::open(&cfg.notify.feishu_webhook)?;
    cfg.notify.wecom_webhook = crate::crypto::open(&cfg.notify.wecom_webhook)?;
    for p in &mut cfg.automation.dns_providers {
        p.secret = crate::crypto::open(&p.secret)?;
    }
    for p in &mut cfg.proxy_pool {
        *p = crate::crypto::open(p)?;
    }
    for ag in &mut cfg.agents {
        ag.token = crate::crypto::open(&ag.token).with_context(|| format!("decrypting agent token {}", ag.name))?;
    }
    if !cfg.panel_password.is_empty() && !crate::crypto::is_password_hash(&cfg.panel_password) {
        cfg.panel_password = crate::crypto::hash_password(cfg.panel_password.trim());
    }

    if needs_migration {
        let ts = chrono::Utc::now().format("%Y%m%d%H%M%S");
        let bak = path.with_file_name(format!("config.plaintext-backup-{}.json", ts));
        fs::copy(path, &bak)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&bak, fs::Permissions::from_mode(0o600));
        }
        save_config(path, &cfg)?;
        tracing::warn!(
            "migrated plaintext secrets to AES-256-GCM; old file kept at {} — delete it once you have verified the panel works",
            bak.display()
        );
    }
    Ok(cfg)
}

/// Serialise config with all secrets sealed by the master key.
pub fn sealed_json(cfg: &AppConfig) -> Result<String> {
    let mut out = cfg.clone();
    for a in &mut out.accounts {
        a.private_key_pem = crate::crypto::seal(&a.private_key_pem)?;
        if let Some(p) = a.proxy.as_mut() {
            *p = crate::crypto::seal(p)?;
        }
    }
    for k in &mut out.ssh_keys {
        k.private_key = crate::crypto::seal(&k.private_key)?;
    }
    out.security.totp_secret = crate::crypto::seal(&out.security.totp_secret)?;
    out.notify.smtp_password = crate::crypto::seal(&out.notify.smtp_password)?;
    out.notify.telegram_bot_token = crate::crypto::seal(&out.notify.telegram_bot_token)?;
    out.notify.webhook_url = crate::crypto::seal(&out.notify.webhook_url)?;
    out.notify.bark_url = crate::crypto::seal(&out.notify.bark_url)?;
    out.notify.serverchan_key = crate::crypto::seal(&out.notify.serverchan_key)?;
    out.notify.pushplus_token = crate::crypto::seal(&out.notify.pushplus_token)?;
    out.notify.dingtalk_webhook = crate::crypto::seal(&out.notify.dingtalk_webhook)?;
    out.notify.feishu_webhook = crate::crypto::seal(&out.notify.feishu_webhook)?;
    out.notify.wecom_webhook = crate::crypto::seal(&out.notify.wecom_webhook)?;
    for p in &mut out.automation.dns_providers {
        p.secret = crate::crypto::seal(&p.secret)?;
    }
    for p in &mut out.proxy_pool {
        *p = crate::crypto::seal(p)?;
    }
    for ag in &mut out.agents {
        ag.token = crate::crypto::seal(&ag.token)?;
    }
    Ok(serde_json::to_string_pretty(&out)?)
}

pub fn save_config(path: &Path, cfg: &AppConfig) -> Result<()> {
    let json = sealed_json(cfg)?;
    crate::crypto::write_secret_file(path, &json)
}

/// Parse a standard OCI INI config snippet (`[DEFAULT]\nuser=...\nfingerprint=...`)
pub fn parse_oci_ini(
    name: String,
    ini_text: &str,
    private_key_pem: String,
    default_ssh_pub_key: Option<String>,
) -> Result<AccountConfig> {
    let mut user = String::new();
    let mut fingerprint = String::new();
    let mut tenancy = String::new();
    let mut region = String::new();
    let mut compartment_id = None;

    for line in ini_text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('[') {
            continue;
        }
        if let Some((k, v)) = trimmed.split_once('=') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.split('#').next().unwrap_or("").trim().to_string();
            match key.as_str() {
                "user" => user = val,
                "fingerprint" => fingerprint = val,
                "tenancy" => tenancy = val,
                "region" => region = val,
                "compartment" | "compartment_id" => compartment_id = Some(val),
                _ => {}
            }
        }
    }

    anyhow::ensure!(!user.is_empty(), "Missing `user` in OCI config");
    anyhow::ensure!(!fingerprint.is_empty(), "Missing `fingerprint` in OCI config");
    anyhow::ensure!(!tenancy.is_empty(), "Missing `tenancy` in OCI config");
    anyhow::ensure!(!region.is_empty(), "Missing `region` in OCI config");
    anyhow::ensure!(!private_key_pem.trim().is_empty(), "Missing private key PEM");

    Ok(AccountConfig {
        id: Uuid::new_v4().to_string(),
        name,
        tenancy_name: None,
        user_email: None,
        user,
        fingerprint,
        tenancy,
        region,
        private_key_pem,
        compartment_id,
        default_ssh_pub_key,
        proxy: None,
        subscribed_regions: vec![],
        home_region: None,
        account_type: None,
        trial_ends_at: None,
        plan_checked_at: None,
        note: None,
        group: None,
        created_at: None,
        agent_proxy_off: false,
        exit_via: None,
    })
}

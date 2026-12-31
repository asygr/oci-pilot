use crate::oci::{OciClient, governance};
use anyhow::Result;
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::Instant;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HealthReport {
    pub account_id: String,
    pub account_name: String,
    pub region: String,
    pub status: String, // "ALIVE" | "AUTH_FAILED" | "RATE_LIMITED" | "ERROR"
    pub http_status: u16,
    pub latency_ms: u128,
    pub availability_domains: Vec<String>,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FreeTierAudit {
    pub arm_ocpus_used: f64,
    pub arm_ocpus_limit: f64,
    pub arm_memory_gb_used: f64,
    pub arm_memory_gb_limit: f64,
    pub amd_micro_used: usize,
    pub amd_micro_limit: usize,
    /// Boot and block volumes together: they share the free allowance.
    pub boot_volume_gb_used: i64,
    pub boot_volume_gb_limit: i64,
    /// The block volume part of `boot_volume_gb_used`.
    #[serde(default)]
    pub block_volume_gb_used: i64,
    #[serde(default)]
    pub free_backups_limit: usize,
    pub orphaned_volumes_count: usize,
    pub total_instances: usize,
    pub running_instances: usize,
    #[serde(default)]
    pub billing_risks: Vec<String>,
    /// Compartments whose resources the panel does not list.
    #[serde(default)]
    pub other_compartments: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccountIdentity {
    pub tenancy_name: Option<String>,
    pub user_email: Option<String>,
    pub created_at: Option<String>,
}

/// Automatically query OCI Identity API for Tenancy Name, User Email/Name, and Tenancy/User Registration Time.
pub async fn fetch_account_identity(client: &OciClient) -> AccountIdentity {
    let host = client.identity_host();
    let tenancy_val = client
        .get(&host, &format!("/20160918/tenancies/{}", client.account.tenancy))
        .await
        .ok();
    let tenancy_name = tenancy_val
        .as_ref()
        .and_then(|v| v.get("name").and_then(Value::as_str).map(String::from));
    let tenancy_created = tenancy_val
        .as_ref()
        .and_then(|v| v.get("timeCreated").and_then(Value::as_str).map(String::from));

    let user_val = client
        .get(&host, &format!("/20160918/users/{}", client.account.user))
        .await
        .ok();
    let user_email = user_val.as_ref().and_then(|v| {
        v.get("email")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .or_else(|| v.get("name").and_then(Value::as_str))
            .map(String::from)
    });
    let user_created = user_val
        .as_ref()
        .and_then(|v| v.get("timeCreated").and_then(Value::as_str).map(String::from));

    AccountIdentity {
        tenancy_name,
        user_email,
        created_at: tenancy_created.or(user_created),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiKeyInfo {
    pub key_id: String,
    pub fingerprint: String,
    pub time_created: String,
    pub lifecycle_state: String,
    pub is_current: bool,
}

pub async fn list_api_keys(client: &OciClient) -> Result<Vec<ApiKeyInfo>> {
    let path = format!("/20160918/users/{}/apiKeys", client.account.user);
    let val = client.get(&client.home_identity_host(), &path).await?;
    let cur_fp = client.account.fingerprint.to_ascii_lowercase();
    let keys = val
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .map(|k| {
            let fp = k
                .get("fingerprint")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            ApiKeyInfo {
                is_current: fp.to_ascii_lowercase() == cur_fp,
                key_id: k.get("keyId").and_then(Value::as_str).unwrap_or("").to_string(),
                fingerprint: fp,
                time_created: k
                    .get("timeCreated")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                lifecycle_state: k
                    .get("lifecycleState")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
            }
        })
        .collect();
    Ok(keys)
}

pub async fn delete_api_key(client: &OciClient, fingerprint: &str) -> Result<Value> {
    let path = format!(
        "/20160918/users/{}/apiKeys/{}",
        client.account.user, fingerprint
    );
    client.delete(&client.home_identity_host(), &path).await
}

pub async fn list_availability_domains(client: &OciClient) -> Result<Vec<String>> {
    let path = format!(
        "/20160918/availabilityDomains?compartmentId={}",
        client.compartment_id()
    );
    let val = client.get(&client.identity_host(), &path).await?;
    let ads = val
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|v| v.get("name").and_then(Value::as_str).map(String::from))
        .collect();
    Ok(ads)
}

pub async fn health_check(client: &OciClient) -> HealthReport {
    let start = Instant::now();
    let path = format!(
        "/20160918/availabilityDomains?compartmentId={}",
        client.compartment_id()
    );
    match client
        .request(Method::GET, &client.identity_host(), &path, None)
        .await
    {
        Ok(resp) => {
            let latency_ms = start.elapsed().as_millis();
            if resp.ok {
                let ads: Vec<String> = resp
                    .body
                    .as_array()
                    .cloned()
                    .unwrap_or_default()
                    .into_iter()
                    .filter_map(|v| v.get("name").and_then(Value::as_str).map(String::from))
                    .collect();
                HealthReport {
                    account_id: client.account.id.clone(),
                    account_name: client.account.name.clone(),
                    region: client.region.clone(),
                    status: "ALIVE".to_string(),
                    http_status: resp.status,
                    latency_ms,
                    availability_domains: ads,
                    message: "API 密钥有效，账号状态正常".to_string(),
                }
            } else {
                let (status, msg) = match resp.status {
                    401 | 403 => (
                        "AUTH_FAILED",
                        "认证失败（密钥无效或账号可能已被限制/封禁）".to_string(),
                    ),
                    429 => ("RATE_LIMITED", "请求频率受限（HTTP 429）".to_string()),
                    _ => (
                        "ERROR",
                        format!(
                            "HTTP {}: {}",
                            resp.status,
                            resp.body
                                .get("message")
                                .and_then(Value::as_str)
                                .unwrap_or("Unknown error")
                        ),
                    ),
                };
                HealthReport {
                    account_id: client.account.id.clone(),
                    account_name: client.account.name.clone(),
                    region: client.region.clone(),
                    status: status.to_string(),
                    http_status: resp.status,
                    latency_ms,
                    availability_domains: vec![],
                    message: msg,
                }
            }
        }
        Err(err) => HealthReport {
            account_id: client.account.id.clone(),
            account_name: client.account.name.clone(),
            region: client.region.clone(),
            status: "ERROR".to_string(),
            http_status: 0,
            latency_ms: start.elapsed().as_millis(),
            availability_domains: vec![],
            message: format!("网络请求失败: {}", err),
        },
    }
}

/// Free resources exist in the home region only; what runs elsewhere is outside the allowance.
pub async fn free_tier_audit(client: &OciClient) -> Result<FreeTierAudit> {
    let home = client.account.home_region.clone().filter(|r| !r.is_empty()).unwrap_or_else(|| client.region.clone());
    let elsewhere: Vec<OciClient> = client.account.regions().iter().filter(|r| **r != home).map(|r| client.with_region(r)).collect();
    let client = &client.with_region(&home);
    let (instances, volumes) = tokio::try_join!(crate::oci::compute::list_instances_raw(client), crate::oci::storage::list_boot_volumes(client))?;

    let mut arm_ocpus = 0.0;
    let mut arm_mem = 0.0;
    let mut amd_micro = 0usize;
    let mut total_instances = 0usize;
    let mut running_instances = 0usize;
    let mut paid_shapes = Vec::new();

    for inst in &instances {
        let state = inst
            .get("lifecycleState")
            .and_then(Value::as_str)
            .unwrap_or("");
        if state == "TERMINATED" || state == "TERMINATING" {
            continue;
        }
        total_instances += 1;
        if state == "RUNNING" {
            running_instances += 1;
        }
        let shape = inst.get("shape").and_then(Value::as_str).unwrap_or("");
        let name = inst.get("displayName").and_then(Value::as_str).unwrap_or("实例");
        if shape == "VM.Standard.A1.Flex" {
            if let Some(sc) = inst.get("shapeConfig") {
                arm_ocpus += sc.get("ocpus").and_then(Value::as_f64).unwrap_or(0.0);
                arm_mem += sc.get("memoryInGBs").and_then(Value::as_f64).unwrap_or(0.0);
            }
        } else if shape == "VM.Standard.E2.1.Micro" {
            amd_micro += 1;
        } else if !shape.is_empty() {
            paid_shapes.push(format!("{name}（{shape}）"));
        }
    }

    let mut all_volumes: Vec<crate::oci::storage::RegionalBootVolume> = volumes
        .iter()
        .cloned()
        .map(|inner| crate::oci::storage::RegionalBootVolume { region: client.region.clone(), inner })
        .collect();
    let mut away_gb = 0i64;
    let mut away_orphaned = 0usize;
    for c in &elsewhere {
        let (list, vols) = tokio::try_join!(crate::oci::compute::list_instances_raw(c), crate::oci::storage::list_boot_volumes(c))?;
        for i in &list {
            let get = |k: &str| i.get(k).and_then(Value::as_str).unwrap_or("");
            if matches!(get("lifecycleState"), "TERMINATED" | "TERMINATING") {
                continue;
            }
            total_instances += 1;
            running_instances += usize::from(get("lifecycleState") == "RUNNING");
            paid_shapes.push(format!("{}（在非主区域 {}）", get("displayName"), c.region));
        }
        let live = vols.iter().filter(|v| v.lifecycle_state != "TERMINATING" && v.lifecycle_state != "TERMINATED");
        away_gb += live.clone().map(|v| v.size_in_gbs).sum::<i64>();
        away_orphaned += live.filter(|v| v.is_orphaned).count();
        all_volumes.extend(vols.into_iter().map(|inner| crate::oci::storage::RegionalBootVolume { region: c.region.clone(), inner }));
    }
    // Share the already-fetched regional boot volumes with the Boot Volumes page so opening it
    // after Dashboard returns instantly with the exact RegionalBootVolume schema.
    crate::cache::warm_part(format!("/accounts/{}/boot-volumes", client.account.id), &all_volumes);

    let mut boot_gb = 0i64;
    let mut orphaned = away_orphaned;
    for v in &volumes {
        if v.lifecycle_state != "TERMINATED" && v.lifecycle_state != "TERMINATING" {
            boot_gb += v.size_in_gbs;
            if v.is_orphaned {
                orphaned += 1;
            }
        }
    }

    let compartments = format!("/20160918/compartments?compartmentId={}&compartmentIdInSubtree=true&accessLevel=ACCESSIBLE&limit=100", client.account.tenancy);
    let home_iam = client.home_identity_host();
    let (arm_c, arm_m, micro, disk, backups, subs) = tokio::join!(
        governance::availability(client, "compute", "standard-a1-core-regional-count", None),
        governance::availability(client, "compute", "standard-a1-memory-regional-count", None),
        governance::limit_total(client, "compute", "vm-standard-e2-1-micro-count"),
        governance::availability(client, "block-storage", "total-free-storage-gb-regional", None),
        governance::limit_total(client, "block-storage", "free-backup-count"),
        client.get_all(&home_iam, &compartments, 5),
    );
    // The panel lists one compartment. Oracle's own count covers the tenancy.
    let (arm_ocpus, arm_mem) = (arm_ocpus.max(arm_c.map_or(0.0, |a| a.0)), arm_mem.max(arm_m.map_or(0.0, |a| a.0)));
    let (arm_c, arm_m) = (arm_c.map(|a| a.0 + a.1), arm_m.map(|a| a.0 + a.1));
    let other_compartments: Vec<String> = subs
        .unwrap_or_default()
        .iter()
        .filter(|c| c["lifecycleState"] == "ACTIVE" && c["name"] != "ManagedCompartmentForPaaS" && c["id"].as_str() != Some(client.compartment_id()))
        .filter_map(|c| c["name"].as_str().map(String::from))
        .collect();
    let kind = client.account.effective_account_type();
    let free_only = kind.as_deref() == Some("FREE");
    let (arm_c_limit, arm_m_limit) = match kind.as_deref() {
        Some("PAYG") => payg_arm_free().await,
        _ => arm_allowance(free_only, arm_c, arm_m),
    };
    let micro_limit = micro.map_or(2, |m| m as usize).min(2);
    let boot_limit = disk.map(|(used, left)| (used + left).round() as i64).filter(|g| *g > 0).unwrap_or(200);
    // Oracle counts data volumes too.
    let block_gb = disk.map_or(0, |(used, _)| (used.round() as i64 - boot_gb).max(0));
    let storage_gb = boot_gb + block_gb;

    let over = match kind.as_deref() {
        Some("FREE") => "可能被 Oracle 停用",
        Some("TRIAL") => "现在用试用额度抵扣，试用结束后可能被停用",
        _ => "超出部分会计费",
    };
    let mut billing_risks: Vec<String> = paid_shapes.iter().map(|s| format!("不在免费范围的规格：{s}，{}", if over.starts_with("超出") { "会计费" } else { over })).collect();
    if arm_ocpus > arm_c_limit || arm_mem > arm_m_limit {
        billing_risks.push(format!("ARM 超出 {arm_c_limit}C/{arm_m_limit}G 免费额度（当前 {arm_ocpus}C/{arm_mem}G），{over}"));
    }
    if amd_micro > 2 {
        billing_risks.push(format!("AMD Micro 超出 2 台免费额度（当前 {amd_micro} 台），{over}"));
    }
    if storage_gb > boot_limit {
        billing_risks.push(format!("引导卷和块存储超出 {boot_limit} GB 免费额度（当前 {storage_gb} GB），{over}"));
    }

    if away_gb > 0 {
        billing_risks.push(format!("非主区域有 {away_gb} GB 引导卷，不在免费范围，{over}"));
    }

    Ok(FreeTierAudit {
        other_compartments,
        arm_ocpus_used: arm_ocpus,
        arm_ocpus_limit: arm_c_limit,
        arm_memory_gb_used: arm_mem,
        arm_memory_gb_limit: arm_m_limit,
        amd_micro_used: amd_micro,
        amd_micro_limit: micro_limit,
        boot_volume_gb_used: storage_gb,
        boot_volume_gb_limit: boot_limit,
        block_volume_gb_used: block_gb,
        free_backups_limit: backups.filter(|b| *b > 0.0).map_or(5, |b| b as usize),
        orphaned_volumes_count: orphaned,
        total_instances,
        running_instances,
        billing_risks,
    })
}

/// Free ARM per month is 1,500 OCPU hours and 9,000 GB hours, which is 2C/12G around the clock.
/// The service limit of an Always Free tenancy is that allowance. A trial has a higher limit, but
/// only this much survives its end. Pay as you go: see `payg_arm_free`.
fn arm_allowance(free_only: bool, cores: Option<f64>, mem: Option<f64>) -> (f64, f64) {
    let (c, m) = (cores.unwrap_or(2.0), mem.unwrap_or(12.0));
    if free_only { (c, m) } else { (c.min(2.0), m.min(12.0)) }
}

/// Free ARM of a pay-as-you-go tenancy: the zero-priced tier of Oracle's public price list
/// (3,000 OCPU hours and 18,000 GB hours, i.e. 4C/24G). Asked once a day.
async fn payg_arm_free() -> (f64, f64) {
    static LAST: tokio::sync::Mutex<Option<(std::time::Instant, (f64, f64))>> = tokio::sync::Mutex::const_new(None);
    let mut last = LAST.lock().await;
    if let Some((_, v)) = last.filter(|(at, _)| at.elapsed().as_secs() < 24 * 3600) {
        return v;
    }
    let (c, m) = tokio::join!(free_hours("B93297"), free_hours("B93298"));
    let known = last.map_or((4.0, 24.0), |(_, v)| v);
    let v = (c.map_or(known.0, always_on), m.map_or(known.1, always_on));
    *last = Some((std::time::Instant::now(), v));
    v
}

/// Hours per month -> units that can run all month (31 days).
fn always_on(hours: f64) -> f64 {
    (hours / 744.0).floor()
}

async fn free_hours(part: &str) -> Option<f64> {
    let http = reqwest::Client::builder().timeout(std::time::Duration::from_secs(8)).build().ok()?;
    let url = format!("https://apexapps.oracle.com/pls/apex/cetools/api/v1/products/?partNumber={part}&currencyCode=USD");
    zero_tier(&http.get(url).send().await.ok()?.json().await.ok()?)
}

fn zero_tier(v: &Value) -> Option<f64> {
    let prices = v.pointer("/items/0/currencyCodeLocalizations/0/prices")?.as_array()?;
    prices.iter().find(|p| p["value"].as_f64() == Some(0.0))?["rangeMax"].as_f64()
}

#[cfg(test)]
mod tests {
    use super::{always_on, arm_allowance, zero_tier};

    #[test]
    fn payg_allowance_is_the_free_tier_of_the_price_list() {
        let list = |max: i64| serde_json::json!({ "items": [{ "currencyCodeLocalizations": [{ "prices": [{ "value": 0, "rangeMin": 0, "rangeMax": max }, { "value": 0.01, "rangeMin": max, "rangeMax": 999999999999999i64 }] }] }] });
        assert_eq!(zero_tier(&list(3000)).map(always_on), Some(4.0));
        assert_eq!(zero_tier(&list(18000)).map(always_on), Some(24.0));
        assert_eq!(zero_tier(&serde_json::json!({ "items": [] })), None);
    }

    #[tokio::test]
    #[ignore = "asks Oracle's public price list"]
    async fn payg_allowance_live() {
        assert_eq!((super::free_hours("B93297").await, super::free_hours("B93298").await), (Some(3000.0), Some(18000.0)));
    }

    #[test]
    fn only_a_free_tenancy_takes_its_limit_as_the_allowance() {
        assert_eq!(arm_allowance(true, Some(4.0), Some(24.0)), (4.0, 24.0));
        assert_eq!(arm_allowance(false, Some(80.0), Some(512.0)), (2.0, 12.0));
        assert_eq!(arm_allowance(false, None, None), (2.0, 12.0));
    }
}

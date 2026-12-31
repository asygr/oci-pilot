use crate::oci::{OciClient, OciResponse};
use anyhow::Result;
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstanceInfo {
    pub id: String,
    pub display_name: String,
    pub lifecycle_state: String,
    pub shape: String,
    pub ocpus: f64,
    pub memory_in_gbs: f64,
    pub availability_domain: String,
    pub region: String,
    pub time_created: String,
    pub public_ip: Option<String>,
    pub private_ip: Option<String>,
    pub ipv6: Option<String>,
    pub vnic_id: Option<String>,
    /// authorized_keys the instance was launched with
    #[serde(default)]
    pub ssh_authorized_keys: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImageInfo {
    pub id: String,
    pub display_name: String,
    pub operating_system: String,
    pub operating_system_version: String,
}

pub async fn list_instances_raw(client: &OciClient) -> Result<Vec<Value>> {
    let path = format!(
        "/20160918/instances?compartmentId={}",
        client.compartment_id()
    );
    client.get_all(&client.iaas_host(), &path, 20).await
}

pub async fn list_instances_enriched(client: &OciClient) -> Result<Vec<InstanceInfo>> {
    let raw = list_instances_raw(client).await?;
    let host = client.iaas_host();
    let comp = client.compartment_id();

    let vnic_atts = match client.get_all(&host, &format!("/20160918/vnicAttachments?compartmentId={}", comp), 20).await {
        Ok(v) => v,
        Err(e) => {
            let msg = format!("{:#}", e);
            if msg.contains("HTTP 404") || msg.contains("NotAuthorizedOrNotFound") {
                Vec::new()
            } else {
                return Err(e);
            }
        }
    };

    // Fetch all primary VNIC details concurrently (bounded by the per-account Semaphore),
    // reading publicIp, privateIp AND ipv6Addresses from a single GET /vnics/{vid} call
    // instead of 2 serial OCI calls per instance.
    let mut vnic_ids: Vec<String> = Vec::new();
    for a in &vnic_atts {
        if a.get("lifecycleState").and_then(Value::as_str) == Some("ATTACHED")
            && let Some(vid) = a.get("vnicId").and_then(Value::as_str)
            && !vnic_ids.iter().any(|x| x == vid)
        {
            vnic_ids.push(vid.to_string());
        }
    }
    type VnicIps = (Option<String>, Option<String>, Option<String>);
    let mut vnic_map: std::collections::HashMap<String, VnicIps> = std::collections::HashMap::new();
    let mut set = tokio::task::JoinSet::new();
    for vid in vnic_ids {
        let c = client.clone();
        let h = host.clone();
        set.spawn(async move {
            let vnic = match c.get(&h, &format!("/20160918/vnics/{}", vid)).await {
                Ok(v) => v,
                Err(e) => {
                    let msg = format!("{:#}", e);
                    // Ignore 404 for a VNIC detached mid-list, but surface rate-limit / upstream
                    // errors so we never cache an IP-less instance list as HTTP 200.
                    if msg.contains("HTTP 404") || msg.contains("NotAuthorizedOrNotFound") {
                        return Ok(None);
                    }
                    return Err(e);
                }
            };
            let pub_ip = vnic.get("publicIp").and_then(Value::as_str).map(String::from);
            let priv_ip = vnic.get("privateIp").and_then(Value::as_str).map(String::from);
            let ipv6 = vnic
                .get("ipv6Addresses")
                .and_then(Value::as_array)
                .and_then(|arr| arr.first())
                .and_then(Value::as_str)
                .map(String::from);
            Ok(Some((vid, pub_ip, priv_ip, ipv6)))
        });
    }
    while let Some(res) = set.join_next().await {
        match res {
            Ok(Ok(Some((vid, pub_ip, priv_ip, ipv6)))) => {
                vnic_map.insert(vid, (pub_ip, priv_ip, ipv6));
            }
            Ok(Err(e)) => return Err(e),
            _ => {}
        }
    }

    let mut out = Vec::new();
    for inst in raw {
        let state = inst
            .get("lifecycleState")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if state == "TERMINATED" {
            continue;
        }
        let id = inst
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();

        let vnic_id = vnic_atts
            .iter()
            .find(|a| {
                a.get("instanceId").and_then(Value::as_str) == Some(id.as_str())
                    && a.get("lifecycleState").and_then(Value::as_str) == Some("ATTACHED")
            })
            .and_then(|a| a.get("vnicId").and_then(Value::as_str))
            .map(String::from);

        let (public_ip, private_ip, ipv6) = vnic_id
            .as_ref()
            .and_then(|vid| vnic_map.get(vid).cloned())
            .unwrap_or((None, None, None));

        let ssh_authorized_keys = inst
            .get("metadata")
            .and_then(|m| m.get("ssh_authorized_keys"))
            .and_then(Value::as_str)
            .map(String::from);
        let sc = inst.get("shapeConfig");
        out.push(InstanceInfo {
            ssh_authorized_keys,
            id,
            display_name: inst
                .get("displayName")
                .and_then(Value::as_str)
                .unwrap_or("unnamed")
                .to_string(),
            lifecycle_state: state,
            shape: inst
                .get("shape")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            ocpus: sc
                .and_then(|s| s.get("ocpus"))
                .and_then(Value::as_f64)
                .unwrap_or(1.0),
            memory_in_gbs: sc
                .and_then(|s| s.get("memoryInGBs"))
                .and_then(Value::as_f64)
                .unwrap_or(1.0),
            availability_domain: inst
                .get("availabilityDomain")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            region: client.region.clone(),
            time_created: inst
                .get("timeCreated")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            public_ip,
            private_ip,
            ipv6,
            vnic_id,
        });
    }

    Ok(out)
}

pub async fn instance_action(client: &OciClient, instance_id: &str, action: &str) -> Result<Value> {
    let valid = ["START", "STOP", "SOFTSTOP", "RESET", "SOFTRESET"];
    let act = action.to_ascii_uppercase();
    anyhow::ensure!(
        valid.contains(&act.as_str()),
        "Invalid action '{}', expected one of {:?}",
        act,
        valid
    );
    let path = format!("/20160918/instances/{}?action={}", instance_id, act);
    client.post(&client.iaas_host(), &path, None).await
}

pub async fn resize_instance(
    client: &OciClient,
    instance_id: &str,
    ocpus: f64,
    memory_in_gbs: f64,
    display_name: Option<String>,
) -> Result<Value> {
    let mut body = json!({
        "shapeConfig": {
            "ocpus": ocpus,
            "memoryInGBs": memory_in_gbs
        }
    });
    if let Some(name) = display_name.filter(|s| !s.trim().is_empty()) {
        body["displayName"] = Value::String(name);
    }
    let path = format!("/20160918/instances/{}", instance_id);
    client.put(&client.iaas_host(), &path, &body).await
}

pub async fn terminate_instance(
    client: &OciClient,
    instance_id: &str,
    preserve_boot_volume: bool,
) -> Result<Value> {
    let path = format!(
        "/20160918/instances/{}?preserveBootVolume={}",
        instance_id, preserve_boot_volume
    );
    client.delete(&client.iaas_host(), &path).await
}

/// A shape this account can launch, with Oracle's own word on whether it is free.
#[derive(Debug, Clone, Serialize)]
pub struct ShapeInfo {
    pub shape: String,
    /// ALWAYS_FREE | LIMITED_FREE (free up to the monthly allowance) | PAID
    pub billing: String,
    pub processor: String,
    pub flex: bool,
    /// For flexible shapes the most the account may have, else what the machine has.
    pub max_ocpus: f64,
    pub max_memory_gb: f64,
    pub memory_per_ocpu: f64,
}

pub async fn list_shapes(client: &OciClient) -> Result<Vec<ShapeInfo>> {
    let (iaas, limits) = (client.iaas_host(), client.limits_host());
    let shapes_path = format!("/20160918/shapes?compartmentId={}", client.compartment_id());
    let limits_path = format!("/20190729/limitValues?compartmentId={}&serviceName=compute", client.account.tenancy);
    let (shapes, limits) = tokio::join!(client.get_all(&iaas, &shapes_path, 10), client.get_all(&limits, &limits_path, 10));
    Ok(usable_shapes(&shapes?, &limits.unwrap_or_default()))
}

/// Oracle repeats a shape per availability domain, and lists ones whose limit is 0.
fn usable_shapes(shapes: &[Value], limits: &[Value]) -> Vec<ShapeInfo> {
    let text = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let num = |v: Option<&Value>| v.and_then(Value::as_f64);
    // The tightest of the shape's quotas of one kind; None = not known.
    let limit = |quotas: &[&str], kind: &str| {
        quotas
            .iter()
            .filter(|q| q.contains(kind))
            .filter_map(|q| {
                let rows = limits.iter().filter(|l| text(l, "name") == **q);
                rows.filter_map(|l| num(l.get("value"))).reduce(f64::max)
            })
            .reduce(f64::min)
    };
    let mut out: Vec<ShapeInfo> = Vec::new();
    for v in shapes {
        let shape = text(v, "shape");
        if !shape.starts_with("VM.Standard") || out.iter().any(|o| o.shape == shape) {
            continue;
        }
        let quotas: Vec<&str> = v.get("quotaNames").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
        let (cores, mem) = (limit(&quotas, "core"), limit(&quotas, "memory"));
        if cores == Some(0.0) || mem == Some(0.0) {
            continue;
        }
        let (oo, mo) = (v.get("ocpuOptions").filter(|o| !o.is_null()), v.get("memoryOptions").filter(|o| !o.is_null()));
        let most = |shape_max: Option<f64>, limit: Option<f64>| shape_max.unwrap_or(1.0).min(limit.unwrap_or(f64::MAX));
        out.push(ShapeInfo {
            flex: oo.is_some(),
            max_ocpus: if oo.is_some() { most(num(oo.and_then(|o| o.get("max"))), cores) } else { num(v.get("ocpus")).unwrap_or(1.0) },
            max_memory_gb: if mo.is_some() { most(num(mo.and_then(|o| o.get("maxInGBs"))), mem) } else { num(v.get("memoryInGBs")).unwrap_or(1.0) },
            memory_per_ocpu: num(mo.and_then(|o| o.get("defaultPerOcpuInGBs"))).unwrap_or(1.0),
            billing: text(v, "billingType"),
            processor: text(v, "processorDescription"),
            shape,
        });
    }
    // Free ones first, then flexible ones.
    out.sort_by_key(|s| (s.billing == "PAID", !s.flex, s.shape.clone()));
    out
}

#[cfg(test)]
mod shape_tests {
    use super::*;

    #[test]
    fn shapes_are_capped_by_the_account_limits() {
        let a1 = json!({ "shape": "VM.Standard.A1.Flex", "billingType": "LIMITED_FREE", "quotaNames": ["standard-a1-memory-count", "standard-a1-core-count", "standard-a1-core-regional-count"],
            "ocpuOptions": { "min": 1.0, "max": 80.0 }, "memoryOptions": { "maxInGBs": 512.0, "defaultPerOcpuInGBs": 6.0 } });
        let shapes = [
            json!({ "shape": "VM.Standard.E4.Flex", "billingType": "PAID", "quotaNames": ["standard-e4-core-count"], "ocpuOptions": { "max": 114.0 }, "memoryOptions": { "maxInGBs": 1760.0, "defaultPerOcpuInGBs": 16.0 } }),
            json!({ "shape": "BM.Standard.A1.160", "billingType": "PAID" }),
            a1.clone(),
            a1,
            json!({ "shape": "VM.Standard.E2.1.Micro", "billingType": "ALWAYS_FREE", "ocpuOptions": null, "memoryOptions": null, "ocpus": 1.0, "memoryInGBs": 1.0, "quotaNames": ["standard-e2-micro-core-count"] }),
        ];
        let limits = [("standard-a1-core-count", 2), ("standard-a1-core-regional-count", 2), ("standard-a1-memory-count", 12), ("standard-e4-core-count", 0)]
            .map(|(n, v)| json!({ "name": n, "value": v }));
        let got: Vec<_> = usable_shapes(&shapes, &limits).into_iter().map(|s| (s.shape, s.flex, s.max_ocpus, s.max_memory_gb)).collect();
        assert_eq!(got, [("VM.Standard.A1.Flex".into(), true, 2.0, 12.0), ("VM.Standard.E2.1.Micro".to_string(), false, 1.0, 1.0)]);
        // Limits unreadable: offer everything the account is shown.
        assert_eq!(usable_shapes(&shapes, &[]).len(), 3);
    }
}

pub async fn list_images(
    client: &OciClient,
    shape: &str,
    os_filter: Option<&str>,
) -> Result<Vec<ImageInfo>> {
    let mut path = format!(
        "/20160918/images?compartmentId={}&shape={}&sortBy=TIMECREATED&sortOrder=DESC&limit=100",
        client.compartment_id(),
        shape
    );
    if let Some(os) = os_filter.filter(|s| !s.trim().is_empty()) {
        let encoded = os.replace(' ', "%20");
        path.push_str(&format!("&operatingSystem={}", encoded));
    }
    let val = client.get(&client.iaas_host(), &path).await?;
    let imgs = val
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .map(|v| ImageInfo {
            id: v
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            display_name: v
                .get("displayName")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            operating_system: v
                .get("operatingSystem")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            operating_system_version: v
                .get("operatingSystemVersion")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        })
        .collect();
    Ok(imgs)
}

pub async fn launch_instance_raw(client: &OciClient, payload: &Value) -> Result<OciResponse> {
    client
        .request(
            Method::POST,
            &client.iaas_host(),
            "/20160918/instances",
            Some(payload),
        )
        .await
}

pub async fn create_console_connection(
    client: &OciClient,
    instance_id: &str,
    ssh_public_key: &str,
) -> Result<Value> {
    let body = json!({
        "instanceId": instance_id,
        "publicKey": ssh_public_key.trim()
    });
    client
        .post(
            &client.iaas_host(),
            "/20160918/instanceConsoleConnections",
            Some(&body),
        )
        .await
}

#[derive(Debug, Clone, Deserialize)]
pub struct CreateInstanceReq {
    pub display_name: String,
    pub availability_domain: String,
    pub shape: String,
    #[serde(default)]
    pub ocpus: Option<f64>,
    #[serde(default)]
    pub memory_in_gbs: Option<f64>,
    pub image_id: String,
    #[serde(default)]
    pub subnet_id: Option<String>,
    #[serde(default = "d_bv")]
    pub boot_volume_gb: i64,
    #[serde(default)]
    pub boot_volume_vpus_per_gb: Option<i64>,
    #[serde(default)]
    pub ssh_public_key: Option<String>,
    /// Key of the SSH key library; "auto" = generate a new pair for this instance.
    #[serde(default)]
    pub ssh_key_id: Option<String>,
    #[serde(default)]
    pub cloud_init_script: Option<String>,
    #[serde(default = "d_true")]
    pub assign_public_ip: bool,
    /// Install the monitoring agent on first boot; needs a public panel URL.
    #[serde(default)]
    pub install_agent: bool,
    #[serde(default)]
    pub server_url: Option<String>,
}
fn d_bv() -> i64 {
    50
}
fn d_true() -> bool {
    true
}

/// Oracle turned the launch down, so no instance exists (unlike a timeout, which proves nothing).
#[derive(Debug)]
pub struct LaunchRejected(String);
impl std::fmt::Display for LaunchRejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for LaunchRejected {}

/// Single launch attempt. On capacity errors the caller should suggest the grabber.
pub async fn create_instance(client: &OciClient, req: &CreateInstanceReq, ssh_public_key: &str) -> Result<Value> {
    use base64::Engine as _;
    let subnet_id = match req.subnet_id.clone().filter(|s| !s.trim().is_empty()) {
        Some(s) => s,
        None => crate::oci::network::public_subnet(client).await.map_err(|e| LaunchRejected(format!("{:#}", e)))?,
    };
    let mut metadata = serde_json::Map::new();
    metadata.insert("ssh_authorized_keys".into(), json!(ssh_public_key.trim()));
    if let Some(sc) = req.cloud_init_script.as_deref().filter(|s| !s.trim().is_empty()) {
        metadata.insert("user_data".into(), json!(base64::engine::general_purpose::STANDARD.encode(sc.as_bytes())));
    }
    let mut source = json!({ "sourceType": "image", "imageId": req.image_id, "bootVolumeSizeInGBs": req.boot_volume_gb.max(47) });
    if let Some(v) = req.boot_volume_vpus_per_gb {
        source["bootVolumeVpusPerGB"] = json!(v);
    }
    let mut payload = json!({
        "availabilityDomain": req.availability_domain,
        "compartmentId": client.compartment_id(),
        "displayName": req.display_name,
        "shape": req.shape,
        "createVnicDetails": { "subnetId": subnet_id, "assignPublicIp": req.assign_public_ip },
        "sourceDetails": source,
        "metadata": metadata,
    });
    if req.shape.contains("Flex") {
        payload["shapeConfig"] = json!({ "ocpus": req.ocpus.unwrap_or(1.0), "memoryInGBs": req.memory_in_gbs.unwrap_or(6.0) });
    }
    let resp = launch_instance_raw(client, &payload).await?;
    if !resp.ok {
        let msg = resp.body.get("message").and_then(Value::as_str).unwrap_or("unknown error");
        let no_capacity = msg.to_ascii_lowercase().contains("capacity");
        let hint = if no_capacity { "（资源不足，建议改用抢机任务持续重试）" } else { "" };
        let text = format!("创建失败 HTTP {}: {}{}", resp.status, msg, hint);
        if no_capacity || (400..500).contains(&resp.status) {
            return Err(LaunchRejected(text).into());
        }
        anyhow::bail!(text);
    }
    Ok(resp.body)
}

/// OS names available for a shape in this region (for the create wizard).
pub async fn list_operating_systems(client: &OciClient, shape: &str) -> Result<Vec<String>> {
    let path = format!(
        "/20160918/images?compartmentId={}&shape={}&sortBy=TIMECREATED&sortOrder=DESC&limit=100",
        client.compartment_id(),
        shape
    );
    let list = client.get_all(&client.iaas_host(), &path, 10).await?;
    let mut os: Vec<String> = list
        .iter()
        .filter_map(|i| i.get("operatingSystem").and_then(Value::as_str).map(String::from))
        .collect();
    os.sort();
    os.dedup();
    Ok(os)
}

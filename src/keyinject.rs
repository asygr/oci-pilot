//! Getting back into a machine whose private key is lost: stop it, attach its boot volume to a
//! helper instance the panel can control, add a freshly generated public key, put the disk back
//! and boot. Data and public IP are kept; the machine is down for the few minutes in between.
//!
//! The volume moves reuse rescue mode (tasks.rs). Whatever goes wrong after the machine was
//! stopped, the disk is put back; if even that fails, the task keeps the volume IDs so that
//! 「结束救援」 in the task list can finish the job.
use crate::api::{ApiResult, AppState, RegionQ, client_in, find_account, save};
use crate::config::InstanceLogin;
use crate::logins::{self, LoginReq, Machine};
use crate::remote::{self, Ssh, tail};
use crate::tasks::{RescueParams, TaskView};
use anyhow::{Result, bail, ensure};
use axum::extract::{Path, Query, State};
use axum::routing::post;
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;
use std::time::Duration;

pub fn routes() -> Router<AppState> {
    Router::new().route("/accounts/{id}/instances/{inst_id}/key-inject", post(inject))
}

const LIST_DISKS: &str = r#"[ "$(id -u)" = 0 ] || { echo "需要 root"; exit 1; }
command -v lsblk >/dev/null || { echo "没有 lsblk"; exit 1; }
echo "OCIPILOT_DISKS= $(lsblk -dnro NAME,TYPE | awk '$2=="disk"{printf "%s ", $1}')"
"#;

/// Runs on the helper: find the disk that was not there before, mount its root filesystem and
/// append the key for root and every login user.
fn write_script(before: &str, public_key: &str) -> String {
    const BODY: &str = r#"set -u
M=$(mktemp -d /mnt/ocipilot.XXXXXX) || exit 1
VG=''
LC='devices/use_devicesfile=0'
cleanup() { umount "$M" 2>/dev/null; rmdir "$M" 2>/dev/null; [ -n "$VG" ] && vgchange --config "$LC" -an "$VG" >/dev/null 2>&1; sync; }
trap cleanup EXIT
D=''
for _ in $(seq 1 30); do
  for d in $(lsblk -dnro NAME,TYPE | awk '$2=="disk"{print $1}'); do
    case "$BEFORE" in *" $d "*) ;; *) D=$d ;; esac
  done
  [ -n "$D" ] && break
  sleep 3
done
[ -n "$D" ] || { echo "辅助机上没有出现新磁盘"; exit 1; }
sleep 3
PV=$(lsblk -nrpo NAME,FSTYPE "/dev/$D" | awk '$2=="LVM2_member"{print $1; exit}')
if [ -n "$PV" ]; then
  command -v vgs >/dev/null || { echo "目标系统用了 LVM，辅助机没有 lvm2 工具，请换一台 Oracle Linux 以外且装有 lvm2 的机器"; exit 1; }
  N=$(pvs --config "$LC" --noheadings -o vg_name "$PV" 2>/dev/null | tr -d ' ')
  [ "$(vgs --config "$LC" --noheadings -o vg_name 2>/dev/null | tr -d ' ' | grep -cx "$N")" = 1 ] || { echo "辅助机和目标机的 LVM 卷组同名（$N），请换一台 Ubuntu 机器做辅助机"; exit 1; }
  VG=$N
  vgchange --config "$LC" -ay "$VG" >/dev/null || { echo "激活 LVM 失败"; exit 1; }
  sleep 1
fi
R=''
while read -r p fs; do
  case "$fs" in ext2|ext3|ext4|btrfs) o=rw ;; xfs) o=rw,nouuid ;; *) continue ;; esac
  mount -t "$fs" -o "$o" "$p" "$M" 2>/dev/null || continue
  for r in "$M" "$M/@" "$M/root"; do
    if grep -q '^root:' "$r/etc/passwd" 2>/dev/null; then R=$r; break; fi
  done
  [ -n "$R" ] && break
  umount "$M"
done <<LIST
$(lsblk -nrpo NAME,FSTYPE "/dev/$D")
LIST
[ -n "$R" ] || { echo "在磁盘上没找到 Linux 系统分区"; exit 1; }
R_REAL=$(cd -P "$R" && pwd) || exit 1
n=0
while IFS=: read -r u _ uid gid _ home shell; do
  [ "$uid" = 0 ] || { [ "$uid" -ge 1000 ] && [ "$uid" -lt 60000 ]; } || continue
  case "$shell" in */nologin|*/false|'') continue ;; esac
  case "$home" in /*) ;; *) continue ;; esac
  case "$home" in *'/..'*|*'../'*) continue ;; esac
  h="$R$home"; s="$h/.ssh"; f="$s/authorized_keys"
  [ "$home" != / ] && [ -d "$h" ] || continue
  H_REAL=$(cd -P "$h" 2>/dev/null && pwd) || continue
  case "$H_REAL" in "$R_REAL"/*) ;; *) continue ;; esac
  if [ -L "$h" ] || [ -L "$s" ] || [ -L "$f" ]; then continue; fi
  if [ ! -d "$s" ]; then mkdir "$s" && chown "$uid:$gid" "$s" && chmod 700 "$s" || continue; fi
  if [ ! -e "$f" ]; then
    : > "$f" && chown "$uid:$gid" "$f" && chmod 600 "$f" || continue
    grep -q '^SELINUX=enforcing' "$R/etc/selinux/config" 2>/dev/null && : > "$R/.autorelabel"
  fi
  if ! grep -qF "$KEY" "$f"; then
    [ -s "$f" ] && [ -n "$(tail -c1 "$f")" ] && echo >> "$f"
    echo "$KEY" >> "$f" || continue
  fi
  n=$((n+1)); echo "已写入用户 $u"
done < "$R/etc/passwd"
[ "$n" -gt 0 ] || { echo "没有可以写入的用户"; exit 1; }
sync
umount "$M" || { echo "卸载磁盘失败"; exit 1; }
echo OCIPILOT_KEY_WRITTEN
"#;
    let safe_key = public_key.trim().replace(['\r', '\n'], "").replace('\'', "'\\''");
    format!("BEFORE='{}'\nKEY='{}'\n{}", before, safe_key, BODY)
}

/// Disk names from LIST_DISKS, padded with spaces.
fn disks(out: &str) -> Option<String> {
    let names = out.lines().find_map(|l| l.strip_prefix("OCIPILOT_DISKS="))?.trim();
    (!names.is_empty() && names.chars().all(|c| c.is_ascii_alphanumeric() || c == ' ')).then(|| format!(" {} ", names))
}

#[derive(Deserialize)]
struct InjectReq {
    helper_id: String,
    /// How to log in to the helper when it has no agent (default: what the panel knows).
    #[serde(default)]
    login: LoginReq,
    /// Install the agent afterwards; needs a public panel URL.
    #[serde(default)]
    install_agent: bool,
    #[serde(default)]
    server_url: Option<String>,
    /// Must equal the instance name: the machine is shut down for a few minutes.
    confirm: String,
}

async fn inject(State(st): State<AppState>, Path((id, iid)): Path<(String, String)>, Query(q): Query<RegionQ>, Json(r): Json<InjectReq>) -> ApiResult<TaskView> {
    Ok(Json(start(&st, &id, &iid, &q.region, r).await?))
}

async fn start(st: &AppState, id: &str, iid: &str, region: &Option<String>, r: InjectReq) -> Result<TaskView> {
    let acc = find_account(st, id).await?;
    let c = client_in(st, id, region).await?;
    let inst = crate::reinstall::instance(&c, iid).await?;
    ensure!(r.confirm.trim() == inst.display_name, "请输入实例名称「{}」确认关机", inst.display_name);
    ensure!(r.helper_id != iid, "辅助机不能是这台机器自己");
    let helper = crate::reinstall::instance(&c, &r.helper_id).await?;
    ensure!(helper.availability_domain == inst.availability_domain, "辅助机必须和这台机器在同一个可用域");
    crate::lifecycle::ensure_free(st, iid).await?;
    let cands = logins::candidates(&*st.config.read().await, &helper, &r.login)?;
    ensure!(
        !cands.is_empty() || crate::agent::hub().exec_agent_for(&helper.id, helper.public_ip.as_deref().unwrap_or("")).await.is_some(),
        "面板控制不了辅助机「{}」：它没有在线的 Agent，密钥库里也没有它的私钥",
        helper.display_name
    );
    let server = if r.install_agent { Some(crate::agent::public_server_url(r.server_url.as_deref())?) } else { None };

    let (target, helper_m) = (Machine::of(id, &inst), Machine::of(id, &helper));
    let rp = RescueParams {
        mode: "enter".into(),
        instance_id: iid.into(),
        instance_name: inst.display_name.clone(),
        helper_id: helper.id.clone(),
        helper_name: helper.display_name.clone(),
        boot_volume_id: None,
        attachment_id: None,
    };
    let st = st.clone();
    let tasks = st.tasks.clone();
    let region = c.region.clone();
    tasks
        .start_job("RESCUE_KEY", format!("写入新密钥 · {}", inst.display_name), &acc, region, serde_json::to_value(&rp)?, move |ctx| async move {
            // Everything that can be checked is checked while the machine is still running.
            let via = logins::reach(&ctx, &st, &helper_m, cands).await?;
            let out = remote::run_via(&via, LIST_DISKS, Duration::from_secs(60)).await?;
            let before = match disks(&out.text) {
                Some(d) if out.code == 0 => d,
                _ => bail!("辅助机检查没通过：{}", tail(&out.text, 300)),
            };
            let key = {
                let mut cfg = st.config.write().await;
                // A key the panel can log in with is as good as a new one.
                match crate::sshkeys::default_key(&cfg).filter(|k| !k.private_key.is_empty()).cloned() {
                    Some(k) => k,
                    None => {
                        let k = crate::sshkeys::generate(&format!("{} 的登录密钥 {}", target.name, chrono::Utc::now().format("%m%d-%H%M")))?;
                        cfg.ssh_keys.push(k.clone());
                        save(&st, &cfg).await?;
                        k
                    }
                }
            };
            ctx.log(format!("将写入密钥「{}」（私钥在密钥库里）", key.name)).await;

            crate::patrol::mark_manual(&target.instance_id);
            let written = async {
                ctx.rescue_enter(&c, &rp).await?;
                let out = remote::run_via(&via, &write_script(&before, &key.public_key), Duration::from_secs(240)).await?;
                ensure!(out.code == 0 && out.text.contains("OCIPILOT_KEY_WRITTEN"), "写入公钥没有成功：{}", tail(&out.text, 400));
                ctx.log(out.text.lines().filter(|l| l.starts_with("已写入")).collect::<Vec<_>>().join("，")).await;
                Ok::<_, anyhow::Error>(())
            }
            .await;
            if let Err(e) = &written {
                ctx.log(format!("⚠️ {:#}。先把系统盘装回去", e)).await;
            }
            if let Err(e) = ctx.rescue_restore(&c, &rp).await {
                bail!("系统盘没能自动装回：{:#}。请在这个任务上点「结束救援」继续", e);
            }
            written?;

            crate::patrol::mark_manual(&target.instance_id);
            ctx.log("等待开机…").await;
            let mut m = target.clone();
            for i in 0..40 {
                tokio::time::sleep(Duration::from_secs(15)).await;
                if i % 4 == 0
                    && let Ok(now) = crate::reinstall::instance(&c, &m.instance_id).await
                {
                    m.ip = now.public_ip.unwrap_or_default();
                }
                let ssh = Ssh { host: m.ip.clone(), port: 22, user: None, private_key: key.private_key.clone() };
                let Ok(o) = remote::ssh_run(&ssh, "echo OCIPILOT_LOGIN_OK\n", Duration::from_secs(45)).await else { continue };
                if o.code != 0 || !o.text.contains("OCIPILOT_LOGIN_OK") {
                    continue;
                }
                {
                    let mut cfg = st.config.write().await;
                    logins::bind(&mut cfg, InstanceLogin {
                        instance_id: m.instance_id.clone(),
                        account_id: m.account_id.clone(),
                        key_id: key.id.clone(),
                        user: o.user.clone(),
                        port: 22,
                        verified_at: chrono::Utc::now().to_rfc3339(),
                    });
                    save(&st, &cfg).await?;
                }
                ctx.log(format!("新密钥可以登录了：ssh {}@{}，已绑定到这台机器", o.user, m.ip)).await;
                if let Some(server) = &server
                    && crate::agent::hub().online_for(&m.instance_id, &m.ip).await.is_none()
                {
                    crate::reinstall::install_agent(&ctx, &st, &Ssh { user: Some(o.user.clone()), ..ssh }, server, &m).await?;
                }
                return Ok(json!({ "done": true, "ip": m.ip, "user": o.user, "key_id": key.id }));
            }
            bail!("公钥已写入，系统盘也装回了，但 10 分钟内用新密钥还登录不上（{}:22）。请确认安全列表放通了 22 端口，或在「连接」里换端口再试", m.ip)
        })
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scripts_parse_and_disks_are_read() {
        for s in [LIST_DISKS.to_string(), write_script(" sda ", "ssh-ed25519 AAAA oci-pilot")] {
            let out = std::process::Command::new("bash").args(["-n", "-c", &s]).output().unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        }
        assert_eq!(disks("x\nOCIPILOT_DISKS= sda sdb \n").as_deref(), Some(" sda sdb "));
        assert_eq!(disks("OCIPILOT_DISKS= \n"), None);
        assert_eq!(disks("OCIPILOT_DISKS= a';rm\n"), None);
    }

    /// Prints the script for a dry run against a loop device: cargo test -- --ignored --nocapture
    #[test]
    #[ignore]
    fn print_write_script() {
        println!("{}", write_script(" sda ", "ssh-ed25519 AAAATEST oci-pilot"));
    }
}

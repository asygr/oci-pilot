//! Running a root shell script on an instance: through its online agent when it has one,
//! otherwise over SSH with a private key (the panel's library key or one pasted for this job).
//!
//! SSH uses the system `ssh` client (openssh-client), key authentication only, no host key
//! pinning (cloud IPs get reused, and reinstalling a system changes the host key anyway).
use anyhow::{Context, Result, anyhow, bail};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::AsyncWriteExt;

/// How to reach a machine over SSH.
#[derive(Clone)]
pub struct Ssh {
    pub host: String,
    pub port: u16,
    /// None = try ubuntu, opc, then root (the usual Oracle images).
    pub user: Option<String>,
    pub private_key: String,
}

pub struct Output {
    pub user: String,
    pub code: i32,
    pub text: String,
}

/// Last `n` characters, for logs.
pub fn tail(s: &str, n: usize) -> String {
    let c: Vec<char> = s.trim().chars().collect();
    c[c.len().saturating_sub(n)..].iter().collect()
}

struct KeyFile(std::path::PathBuf);
impl Drop for KeyFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Run `script` with bash as root (sudo for non-root users). Errors only when no user could log in.
pub async fn ssh_run(ssh: &Ssh, script: &str, timeout: Duration) -> Result<Output> {
    if which("ssh").is_none() {
        bail!("面板所在的机器没有 ssh 命令，请先安装 openssh-client");
    }
    let key = KeyFile(crate::crypto::data_dir().join("tmp").join(format!("ssh-{}.key", uuid::Uuid::new_v4())));
    let mut pem = ssh.private_key.replace("\r\n", "\n");
    if !pem.ends_with('\n') {
        pem.push('\n');
    }
    crate::crypto::write_secret_file(&key.0, &pem)?;
    let users: Vec<String> = match &ssh.user {
        Some(u) if !u.trim().is_empty() => vec![u.trim().to_string()],
        _ => vec!["ubuntu".into(), "opc".into(), "root".into()],
    };
    let mut last = String::new();
    for user in users {
        let remote = if user == "root" { "bash -s" } else { "sudo -n bash -s" };
        let mut child = tokio::process::Command::new("ssh")
            .args(["-i"])
            .arg(&key.0)
            .args(["-p", &ssh.port.to_string()])
            .args(["-o", "StrictHostKeyChecking=no", "-o", "UserKnownHostsFile=/dev/null", "-o", "BatchMode=yes"])
            .args(["-o", "ConnectTimeout=12", "-o", "ServerAliveInterval=15", "-o", "LogLevel=ERROR", "-o", "IdentitiesOnly=yes"])
            .arg("--")
            .arg(format!("{}@{}", user, ssh.host))
            .arg(remote)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .context("启动 ssh 失败")?;
        if let Some(mut stdin) = child.stdin.take() {
            // Ignore BrokenPipe so an early auth failure (exit 255) still falls through to the next user.
            if let Err(e) = stdin.write_all(script.as_bytes()).await
                && e.kind() != std::io::ErrorKind::BrokenPipe
            {
                return Err(e.into());
            }
        }
        let out = tokio::time::timeout(timeout, child.wait_with_output())
            .await
            .map_err(|_| anyhow!("SSH 执行超时（>{}s）", timeout.as_secs()))??;
        let code = out.status.code().unwrap_or(-1);
        let stdout = String::from_utf8_lossy(&out.stdout).to_string();
        let stderr = String::from_utf8_lossy(&out.stderr).to_string();
        // 255 = ssh itself failed (refused, auth, unreachable): try the next user name.
        if code == 255 {
            last = stderr.trim().to_string();
            if last.contains("Permission denied") || last.contains("Please login as") {
                continue;
            }
            bail!("SSH 连接 {}:{} 失败：{}", ssh.host, ssh.port, tail(&last, 300));
        }
        if stderr.contains("sudo: a password is required") {
            bail!("用户 {} 需要密码才能 sudo，无法自动执行", user);
        }
        return Ok(Output { user, code, text: format!("{}{}", stdout, stderr) });
    }
    bail!("私钥登录被拒绝（试过 {}）：{}", ssh.user.clone().unwrap_or_else(|| "ubuntu / opc / root".into()), tail(&last, 200))
}

fn which(bin: &str) -> Option<std::path::PathBuf> {
    std::env::var_os("PATH")?.to_str()?.split(':').map(|d| std::path::Path::new(d).join(bin)).find(|p| p.is_file())
}

/// The key was refused, as opposed to the machine not answering.
pub fn is_rejected(e: &anyhow::Error) -> bool {
    let s = e.to_string();
    s.starts_with("私钥登录被拒绝") || s.contains("才能 sudo")
}

/// A working way to run root commands on a machine (see logins::reach).
pub enum Via {
    /// Agent id
    Agent(String),
    Ssh(Ssh),
}

impl Via {
    pub fn name(&self) -> &'static str {
        match self {
            Via::Agent(_) => "Agent",
            Via::Ssh(_) => "SSH",
        }
    }
}

pub async fn run_via(via: &Via, script: &str, timeout: Duration) -> Result<Output> {
    match via {
        Via::Agent(agent) => {
            // The agent runs `sh -c`; hand the script to bash with a random heredoc delimiter.
            let mark = format!("OCIPILOT_SCRIPT_{}", uuid::Uuid::new_v4().simple());
            let cmd = format!("bash <<'{mark}'\n{script}\n{mark}");
            let (code, out, err) = crate::agent::hub().exec(agent, &cmd, timeout.as_secs()).await?;
            Ok(Output { user: "root".into(), code, text: format!("{}{}", out, err) })
        }
        Via::Ssh(ssh) => ssh_run(ssh, script, timeout).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Needs a local sshd that accepts /root/.ssh/id_ed25519 for root: cargo test -- --ignored
    #[tokio::test]
    #[ignore]
    async fn ssh_falls_through_to_a_user_that_works() {
        let key = std::fs::read_to_string("/root/.ssh/id_ed25519").unwrap();
        let ssh = Ssh { host: "127.0.0.1".into(), port: 22, user: None, private_key: key };
        let out = ssh_run(&ssh, "id -un\necho \"shell=$BASH_VERSION\"\nexit 3\n", Duration::from_secs(30)).await.unwrap();
        assert_eq!(out.user, "root");
        assert_eq!(out.code, 3);
        assert!(out.text.starts_with("root\nshell=5"), "{}", out.text);
        let bad = Ssh { private_key: crate::sshkeys::generate("x").unwrap().private_key, user: Some("root".into()), ..ssh };
        assert!(ssh_run(&bad, "true", Duration::from_secs(30)).await.is_err());
    }

    #[test]
    fn tail_keeps_the_end() {
        assert_eq!(tail("  abcdef \n", 3), "def");
        assert_eq!(tail("ab", 10), "ab");
        assert_eq!(tail("中文日志", 2), "日志");
    }
}

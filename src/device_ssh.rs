//! Device-scoped SSH: homeconnect holds its own ed25519 keypair (NOT a GitHub
//! key). The public key is installed on the device during onboarding (into
//! `/tmp/authorized_keys` via `continue.sh`, restricted with `from=` to the
//! tailnet/LAN), so a compromise of this server only exposes SSH to the paired
//! comma(s) — not everything that trusts a GitHub account.
//!
//! Commands run as `comma@<addr>`, where `<addr>` is the device's tailnet IP
//! captured from the athena websocket connection.

use std::path::PathBuf;
use std::sync::LazyLock;
use std::time::Duration;

use tokio::process::Command;
use tokio::sync::watch;

use crate::error::{AppError, AppResult};
use crate::state::AppState;

const SSH_USER: &str = "comma";
const CMD_TIMEOUT: Duration = Duration::from_secs(30);
/// Pulls can move tens of MB (full-res camera) over a slow uplink, so a pull is
/// given up only when it stops making progress, or at a generous overall cap.
const PULL_STALL: Duration = Duration::from_secs(90);
const PULL_MAX: Duration = Duration::from_secs(1800);
/// How long pulls stay paused after a foreground command, so that a page's
/// follow-up commands don't have to fight them for the link again.
const HOLD_LINGER: Duration = Duration::from_secs(5);

/// Cap what one transfer keeps in flight at 64 KB. scp's default (64 requests of
/// up to 255 KB) queues ~16 MB per file, which on a slow uplink means round trips
/// of 10-20 s for everything else. Home Wi-Fi's few-ms round trip still allows
/// around 10 MB/s per transfer.
const SCP_WINDOW: &[&str] = &["-X", "nrequests=2", "-X", "buffer=32768"];

/// Number of foreground commands holding the link (including the linger).
/// Bulk pulls on a slow uplink push the round trip to several seconds, which
/// times out everything else, so pulls stop while this is above zero.
static HOLDS: LazyLock<watch::Sender<usize>> = LazyLock::new(|| watch::channel(0).0);

/// Pauses bulk pulls until `HOLD_LINGER` after it is dropped.
struct Hold;

impl Hold {
    fn new() -> Self {
        HOLDS.send_modify(|n| *n += 1);
        Hold
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        let release = || HOLDS.send_modify(|n| *n -= 1);
        match tokio::runtime::Handle::try_current() {
            Ok(rt) => {
                rt.spawn(async move {
                    tokio::time::sleep(HOLD_LINGER).await;
                    release();
                });
            }
            Err(_) => release(),
        }
    }
}

/// Wait until the link is (`true`) or isn't (`false`) held by a foreground command.
async fn wait_held(held: bool) {
    let mut rx = HOLDS.subscribe();
    // The sender is a static, so this can't fail.
    let _ = rx.wait_for(|n| (*n > 0) == held).await;
}

/// Shared ssh/scp hardening flags (no host-key prompt, no agent, key-only).
const SSH_OPTS: &[&str] = &[
    "-o", "IdentitiesOnly=yes",
    "-o", "StrictHostKeyChecking=accept-new",
    "-o", "UserKnownHostsFile=/dev/null",
    "-o", "BatchMode=yes",
    "-o", "ConnectTimeout=15",
    "-o", "LogLevel=ERROR",
];

fn key_path(state: &AppState) -> PathBuf {
    state.config.ssh_dir().join("id_ed25519")
}

/// Ensure the keypair exists (generate with ssh-keygen on first use), returning
/// the public key text (single line).
pub async fn ensure_keypair(state: &AppState) -> AppResult<String> {
    let dir = state.config.ssh_dir();
    tokio::fs::create_dir_all(&dir).await.map_err(|e| AppError::Other(e.into()))?;
    let key = key_path(state);
    let pubk = key.with_extension("pub");
    if !tokio::fs::try_exists(&pubk).await.unwrap_or(false) {
        let status = Command::new("ssh-keygen")
            .args(["-t", "ed25519", "-N", "", "-C", "homeconnect", "-f"])
            .arg(&key)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .await
            .map_err(|e| AppError::Other(anyhow::anyhow!("ssh-keygen: {e}")))?;
        if !status.success() {
            return Err(AppError::Other(anyhow::anyhow!("ssh-keygen failed")));
        }
    }
    let pub_text = tokio::fs::read_to_string(&pubk)
        .await
        .map_err(|e| AppError::Other(e.into()))?;
    Ok(pub_text.trim().to_string())
}

/// homeconnect's public key (ensuring it exists).
pub async fn public_key(state: &AppState) -> AppResult<String> {
    ensure_keypair(state).await
}

/// Run a command on the device, returning stdout. Errors on connect failure,
/// timeout, or non-zero exit. Bulk pulls pause while it runs.
pub async fn run(state: &AppState, addr: &str, command: &str) -> AppResult<String> {
    let _hold = Hold::new();
    run_background(state, addr, command).await
}

/// `run` for the sync's own housekeeping: doesn't pause the pulls.
pub async fn run_background(state: &AppState, addr: &str, command: &str) -> AppResult<String> {
    if addr.is_empty() {
        return Err(AppError::BadRequest("device address unknown (not seen online yet)".into()));
    }
    ensure_keypair(state).await?;
    let key = key_path(state);
    let target = format!("{SSH_USER}@{addr}");
    let mut cmd = Command::new("ssh");
    cmd.arg("-i").arg(&key).args(SSH_OPTS).arg(&target).arg(command);
    // Without this a timed-out ssh keeps running after we stop waiting for it.
    cmd.kill_on_drop(true);
    let out = tokio::time::timeout(CMD_TIMEOUT, cmd.stdin(std::process::Stdio::null()).output())
        .await
        .map_err(|_| AppError::Other(anyhow::anyhow!("ssh timed out")))?
        .map_err(|e| AppError::Other(anyhow::anyhow!("ssh spawn: {e}")))?;

    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).to_string())
    } else {
        let err = String::from_utf8_lossy(&out.stderr);
        Err(AppError::Other(anyhow::anyhow!(
            "ssh to {addr} failed: {}",
            err.trim()
        )))
    }
}

/// Copy a remote file off the device to a local path via `scp`. Binary-safe.
/// Steps aside for foreground commands (`run`): the transfer is dropped and
/// starts over once they're done. The caller supplies an absolute `remote`
/// path; `local` is created/overwritten.
pub async fn pull_file(
    state: &AppState,
    addr: &str,
    remote: &str,
    local: &std::path::Path,
) -> AppResult<()> {
    if addr.is_empty() {
        return Err(AppError::BadRequest("device address unknown (not seen online yet)".into()));
    }
    ensure_keypair(state).await?;
    let key = key_path(state);
    // scp treats `:` as a host separator, so the remote path must not contain one
    // (realdata paths don't). Pass it as `user@addr:/abs/path`.
    let source = format!("{SSH_USER}@{addr}:{remote}");

    let out = loop {
        wait_held(false).await;
        // A partial file from a dropped attempt must not count as progress.
        let _ = tokio::fs::remove_file(local).await;
        let mut cmd = Command::new("scp");
        cmd.arg("-i").arg(&key).args(SSH_OPTS).args(SCP_WINDOW).arg(&source).arg(local);
        cmd.stdin(std::process::Stdio::null()).kill_on_drop(true);
        tokio::select! {
            out = cmd.output() => {
                break out.map_err(|e| AppError::Other(anyhow::anyhow!("scp spawn: {e}")))?;
            }
            _ = wait_held(true) => continue,
            why = gave_up(local) => {
                return Err(AppError::Other(anyhow::anyhow!("scp {why}")));
            }
        }
    };

    if out.status.success() {
        Ok(())
    } else {
        let err = String::from_utf8_lossy(&out.stderr);
        Err(AppError::Other(anyhow::anyhow!(
            "scp {remote} from {addr} failed: {}",
            err.trim()
        )))
    }
}

/// Resolves when a transfer into `local` should be abandoned: the file hasn't
/// grown for `PULL_STALL`, or it has been going for `PULL_MAX`.
async fn gave_up(local: &std::path::Path) -> &'static str {
    let start = tokio::time::Instant::now();
    let (mut size, mut grew) = (0, start);
    loop {
        tokio::time::sleep(Duration::from_secs(2)).await;
        let now = tokio::time::Instant::now();
        let len = tokio::fs::metadata(local).await.map(|m| m.len()).unwrap_or(0);
        if len > size {
            (size, grew) = (len, now);
        }
        if now - grew >= PULL_STALL {
            return "stalled";
        }
        if now - start >= PULL_MAX {
            return "timed out";
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn holds_pause_pulls_and_linger() {
        wait_held(false).await; // nothing held: returns at once
        let (a, b) = (Hold::new(), Hold::new());
        wait_held(true).await;
        drop(a);
        tokio::time::sleep(HOLD_LINGER * 2).await;
        assert_eq!(*HOLDS.borrow(), 1, "the second command still holds");
        let t = tokio::time::Instant::now();
        drop(b);
        wait_held(false).await;
        assert!(t.elapsed() >= HOLD_LINGER);
    }
}

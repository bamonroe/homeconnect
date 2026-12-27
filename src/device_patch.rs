//! homeconnect's small patches to the sunnypilot checkout on the comma
//! (`/data/openpilot`), managed over the same SSH channel as `device_params`.
//!
//! Each patch is plain `git apply` input against the repo root, kept in
//! `device/patches/` (with its offline test in `device/tests/`, run by
//! `scripts/device-patch.sh test`) and embedded in the binary. A sunnypilot
//! update replaces the checkout and wipes every patch, so `on_connect`
//! re-checks them each time the device connects and records the result; the
//! owner re-applies from Settings → Device. Nothing here applies a patch on its
//! own: changing the device's code is always the owner's call.
//!
//! Status is `git apply --reverse --check` (applied) / `--check` (applies
//! cleanly, so not applied) / neither (`conflict`: the file changed under the
//! patch, which needs porting to the new release). Apply and revert need the
//! car off, and reboot it afterwards: openpilot's manager starts the patched
//! process once at boot and doesn't restart it on its own.

use base64::Engine;
use serde::Serialize;

use crate::db::now_millis;
use crate::device_ssh;
use crate::error::{AppError, AppResult};
use crate::state::AppState;

/// The sunnypilot checkout on the device (the repo root the patches apply to).
const REPO: &str = "/data/openpilot";

pub struct Patch {
    pub name: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    /// Repo-relative file the patch changes.
    pub target: &'static str,
    pub diff: &'static str,
}

pub const PATCHES: &[Patch] = &[
    Patch {
        name: "deleter-logs-last",
        title: "Keep logs longest when storage runs low",
        description: "When the comma runs low on space (under 10% or 5 GB free), its log deleter normally \
            removes whole drive segments, logs and all, oldest first. With this patch it deletes video first: \
            the full-size camera files, then the small preview video, oldest segment first. The logs \
            (rlog, qlog) that homeconnect pulls go only once no video is left.",
        target: "openpilot/system/loggerd/deleter.py",
        diff: include_str!("../device/patches/deleter-logs-last.patch"),
    },
    Patch {
        name: "hold-set-speed",
        title: "Reach the set speed on clear road",
        description: "Above about 35 mph the driving model often stops accelerating well below the cruise speed you \
            set, even on an empty road. With this patch the car keeps accelerating gently (up to 0.7 m/s²) towards the \
            set speed while the model is neither braking nor planning to slow down. The model's braking and stops, \
            following distance and slowing for curves still apply. Experimental: it changes how the car drives.",
        target: "openpilot/selfdrive/controls/lib/longitudinal_planner.py",
        diff: include_str!("../device/patches/hold-set-speed.patch"),
    },
];

pub fn find(name: &str) -> Option<&'static Patch> {
    PATCHES.iter().find(|p| p.name == name)
}

#[derive(Debug, Clone, Serialize)]
pub struct PatchStatus {
    pub name: String,
    pub title: String,
    pub description: String,
    pub target: String,
    /// `applied` | `not_applied` | `conflict` | `unknown` (never checked)
    pub state: String,
    pub git_commit: String,
    pub checked_at: Option<i64>,
}

/// Shell that feeds the embedded diff to git without a temp file. The diff is
/// base64'd, so nothing in it reaches the shell unquoted.
fn feed(p: &Patch) -> String {
    let b64 = base64::engine::general_purpose::STANDARD.encode(p.diff);
    format!("printf %s '{b64}' | base64 -d")
}

fn status_cmd() -> String {
    let mut cmd = format!("cd {REPO} && git rev-parse --short HEAD 2>/dev/null; echo");
    for p in PATCHES {
        let f = feed(p);
        cmd.push_str(&format!(
            "; if {f} | git apply --reverse --check - 2>/dev/null; then echo applied; \
             elif {f} | git apply --check - 2>/dev/null; then echo not_applied; \
             else echo conflict; fi"
        ));
    }
    cmd
}

/// Parse `status_cmd` output: the commit line, then one state per patch.
fn parse_status(out: &str) -> (String, Vec<String>) {
    let mut lines = out.lines().map(str::trim);
    let commit = lines.next().unwrap_or("").to_string();
    let states = lines.filter(|l| !l.is_empty()).map(str::to_string).collect();
    (commit, states)
}

/// Check every patch on the device now and record the result.
pub async fn check(state: &AppState, dongle: &str, addr: &str) -> AppResult<Vec<PatchStatus>> {
    let out = device_ssh::run(state, addr, &status_cmd()).await?;
    let (commit, states) = parse_status(&out);
    let now = now_millis();
    for (p, s) in PATCHES.iter().zip(states.iter()) {
        sqlx::query(
            "INSERT INTO device_patches (dongle_id, name, state, git_commit, checked_at) VALUES (?, ?, ?, ?, ?) \
             ON CONFLICT (dongle_id, name) DO UPDATE SET state = excluded.state, \
             git_commit = excluded.git_commit, checked_at = excluded.checked_at",
        )
        .bind(dongle)
        .bind(p.name)
        .bind(s)
        .bind(&commit)
        .bind(now)
        .execute(&state.pool)
        .await?;
    }
    stored(state, dongle).await
}

/// The last recorded state of every patch (works with the device offline).
pub async fn stored(state: &AppState, dongle: &str) -> AppResult<Vec<PatchStatus>> {
    let rows: Vec<(String, String, String, i64)> = sqlx::query_as(
        "SELECT name, state, git_commit, checked_at FROM device_patches WHERE dongle_id = ?",
    )
    .bind(dongle)
    .fetch_all(&state.pool)
    .await?;
    Ok(PATCHES
        .iter()
        .map(|p| {
            let row = rows.iter().find(|r| r.0 == p.name);
            PatchStatus {
                name: p.name.into(),
                title: p.title.into(),
                description: p.description.into(),
                target: p.target.into(),
                state: row.map_or("unknown".into(), |r| r.1.clone()),
                git_commit: row.map_or(String::new(), |r| r.2.clone()),
                checked_at: row.map(|r| r.3),
            }
        })
        .collect())
}

/// Apply (`revert = false`) or undo a patch on the device, then reboot it so
/// the patched process restarts. Refuses unless the car is off.
pub async fn set_applied(
    state: &AppState,
    dongle: &str,
    addr: &str,
    name: &str,
    revert: bool,
    reboot: bool,
) -> AppResult<Vec<PatchStatus>> {
    let p = find(name).ok_or_else(|| AppError::BadRequest("unknown patch".into()))?;
    crate::device_update::require_offroad(state, addr).await?;
    let flag = if revert { " --reverse" } else { "" };
    let f = feed(p);
    // --check first so a patch that no longer fits changes nothing.
    let cmd = format!("cd {REPO} && {f} | git apply{flag} --check - && {f} | git apply{flag} -");
    device_ssh::run(state, addr, &cmd).await.map_err(|e| {
        AppError::BadRequest(format!(
            "could not {} {name}: {e}",
            if revert { "revert" } else { "apply" }
        ))
    })?;
    tracing::info!(%dongle, patch = name, revert, "device patch changed");
    let status = check(state, dongle, addr).await?;
    if reboot {
        crate::device_update::reboot(state, addr).await?;
    }
    Ok(status)
}

/// On connect: re-check every patch (a software update replaces the checkout,
/// wiping them) and log any that are no longer applied. Never re-applies.
pub async fn on_connect(state: &AppState, dongle: &str) {
    let Ok(Some(d)) = crate::access::load_device(state, dongle).await else { return };
    if d.last_addr.is_empty() {
        return;
    }
    let before = stored(state, dongle).await.unwrap_or_default();
    match check(state, dongle, &d.last_addr).await {
        Ok(now) => {
            for s in now.iter().filter(|s| s.state != "applied") {
                let was = before.iter().find(|b| b.name == s.name).map(|b| b.state.as_str());
                tracing::warn!(%dongle, patch = %s.name, state = %s.state, was = ?was, commit = %s.git_commit,
                    "device patch not applied");
            }
        }
        Err(e) => tracing::warn!(%dongle, error = %e, "device patch check failed"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patches_are_wellformed() {
        for p in PATCHES {
            assert!(p.diff.starts_with(&format!("diff --git a/{t} b/{t}\n", t = p.target)), "{}", p.name);
            assert!(!p.name.contains(|c: char| !c.is_ascii_alphanumeric() && c != '-'));
        }
    }

    #[test]
    fn parses_status_output() {
        let (commit, states) = parse_status("2ee18a8\n\nnot_applied\n");
        assert_eq!(commit, "2ee18a8");
        assert_eq!(states, vec!["not_applied"]);
        // No git checkout: empty commit line, state still read.
        let (commit, states) = parse_status("\n\nconflict\n");
        assert_eq!(commit, "");
        assert_eq!(states, vec!["conflict"]);
    }

    /// The status/apply shell really drives git: run it against the pinned
    /// stock file when git is on hand (it is in the dev image).
    #[test]
    fn status_script_detects_states() {
        if std::process::Command::new("git").arg("--version").output().is_err() {
            return;
        }
        for (i, (p, commit)) in PATCHES.iter().zip(["2ee18a8", "42be489"]).enumerate() {
            let dir = tempfile::tempdir().unwrap();
            let repo = dir.path();
            let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("device/patches/base").join(commit).join(p.target);
            let dst = repo.join(p.target);
            std::fs::create_dir_all(dst.parent().unwrap()).unwrap();
            std::fs::copy(&base, &dst).unwrap();
            let sh = |cmd: &str| {
                let cmd = cmd.replace(REPO, repo.to_str().unwrap());
                let out = std::process::Command::new("sh").arg("-c").arg(&cmd).output().unwrap();
                String::from_utf8_lossy(&out.stdout).to_string()
            };
            let state = || parse_status(&sh(&status_cmd())).1[i].clone();
            std::process::Command::new("git").arg("init").arg("-q").arg(repo).status().unwrap();
            assert_eq!(state(), "not_applied", "{}", p.name);
            let f = feed(p);
            sh(&format!("cd {REPO} && {f} | git apply - && echo ok"));
            assert_eq!(state(), "applied", "{}", p.name);
            std::fs::write(&dst, "# replaced by a new release\n").unwrap();
            assert_eq!(state(), "conflict", "{}", p.name);
        }
    }
}

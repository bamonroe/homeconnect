//! A small in-memory work queue for SSH-pull sync. Producers (the connect
//! trigger, the periodic loop, manual requests) enqueue the per-file work a scan
//! found; a pool of background workers drains it. This decouples the slow part
//! (pulling tens of MB over scp) from the request that asked for it, so the UI
//! never blocks — and lets the header show how much is queued.

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{Mutex, Notify};

/// One file to pull/reconcile for a segment.
#[derive(Clone)]
pub struct QueueItem {
    pub dongle: String,
    pub addr: String,
    pub ts: String,
    pub seg: i64,
    pub file: String,
    pub key: String,
}

#[derive(Default)]
struct Inner {
    pending: Vec<QueueItem>,
    pending_keys: HashSet<String>,
    /// key -> (route ts, file), for the items currently being processed.
    active: HashMap<String, (String, String)>,
    /// Which pending item goes next (see `Policy`).
    policy: Policy,
}

/// The order the queue hands out work. `types` ranks data types (`qlog`,
/// `qcamera`, ...), most wanted first; a type not listed goes last. By type
/// (the default), every file of the first type goes before any of the second,
/// newest drive first within a type. `by_drive` instead finishes one drive
/// (newest first) before starting the next, using the type rank within it.
#[derive(Clone, Default, Debug, PartialEq)]
pub struct Policy {
    pub types: Vec<String>,
    pub by_drive: bool,
}

/// The data type of a segment file (`qlog`, `qcamera`, `fcamera`, ...).
fn type_of(file: &str) -> &str {
    file.split('.').next().unwrap_or(file)
}

impl Policy {
    fn rank(&self, file: &str) -> usize {
        let t = type_of(file);
        self.types.iter().position(|x| x == t).unwrap_or(self.types.len())
    }

    /// Smaller sorts first. Route names (`{counter:08x}--{random}`) sort in
    /// recording order, so `Reverse(ts)` is newest first.
    fn key<'a>(&self, it: &'a QueueItem) -> (usize, Reverse<&'a str>, i64, usize) {
        let rank = self.rank(&it.file);
        if self.by_drive {
            (0, Reverse(it.ts.as_str()), it.seg, rank)
        } else {
            (rank, Reverse(it.ts.as_str()), it.seg, 0)
        }
    }
}

/// Cloneable handle to the shared queue.
#[derive(Clone, Default)]
pub struct SyncQueue {
    inner: Arc<Mutex<Inner>>,
    notify: Arc<Notify>,
}

impl SyncQueue {
    /// Add items that aren't already queued or in flight (deduped by blob key).
    /// Returns how many were newly enqueued.
    pub async fn enqueue(&self, items: Vec<QueueItem>) -> usize {
        let mut added = 0;
        {
            let mut s = self.inner.lock().await;
            for it in items {
                if s.pending_keys.contains(&it.key) || s.active.contains_key(&it.key) {
                    continue;
                }
                s.pending_keys.insert(it.key.clone());
                s.pending.push(it);
                added += 1;
            }
        }
        if added > 0 {
            self.notify.notify_waiters();
        }
        added
    }

    /// Take the next item, awaiting until one is available. The 1s timeout makes
    /// the wait self-healing against any missed notification.
    pub async fn next(&self) -> QueueItem {
        loop {
            {
                let mut s = self.inner.lock().await;
                let best = s
                    .pending
                    .iter()
                    .enumerate()
                    .min_by_key(|(_, it)| s.policy.key(it))
                    .map(|(i, _)| i);
                if let Some(it) = best.map(|i| s.pending.swap_remove(i)) {
                    s.pending_keys.remove(&it.key);
                    s.active.insert(it.key.clone(), (it.ts.clone(), it.file.clone()));
                    return it;
                }
            }
            let _ = tokio::time::timeout(Duration::from_secs(1), self.notify.notified()).await;
        }
    }

    /// Change the order work is handed out in; applies to what's already queued.
    pub async fn set_policy(&self, policy: Policy) {
        self.inner.lock().await.policy = policy;
    }

    /// Is any file of this type (`qcamera`, ...) still queued or in flight?
    pub async fn has_type(&self, ty: &str) -> bool {
        let s = self.inner.lock().await;
        s.pending.iter().any(|it| type_of(&it.file) == ty)
            || s.active.values().any(|(_, f)| type_of(f) == ty)
    }

    /// Mark an item done (success or failure).
    pub async fn done(&self, key: &str) {
        self.inner.lock().await.active.remove(key);
    }

    /// `(drives, files)` currently queued or in flight — for the UI counter.
    pub async fn stats(&self) -> (usize, usize) {
        let s = self.inner.lock().await;
        let mut drives: HashSet<&str> = HashSet::new();
        for it in &s.pending {
            drives.insert(it.ts.as_str());
        }
        for (ts, _) in s.active.values() {
            drives.insert(ts.as_str());
        }
        (drives.len(), s.pending.len() + s.active.len())
    }

    /// The queue contents for the detail page: `(ts, file, in_flight)`, in-flight
    /// items first, then pending in the order they'll be pulled.
    pub async fn detail(&self) -> Vec<(String, String, bool)> {
        let s = self.inner.lock().await;
        let mut out: Vec<(String, String, bool)> = Vec::new();
        for (ts, file) in s.active.values() {
            out.push((ts.clone(), file.clone(), true));
        }
        let mut pending: Vec<&QueueItem> = s.pending.iter().collect();
        pending.sort_by_key(|it| s.policy.key(it));
        for it in pending {
            out.push((it.ts.clone(), it.file.clone(), false));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(ts: &str, file: &str) -> QueueItem {
        QueueItem {
            dongle: "d".into(),
            addr: "a".into(),
            ts: ts.into(),
            seg: 0,
            file: file.into(),
            key: format!("{ts}-{file}"),
        }
    }

    #[tokio::test]
    async fn enqueue_dedups_and_counts() {
        let q = SyncQueue::default();
        let added = q
            .enqueue(vec![item("r1", "qcamera.ts"), item("r1", "fcamera.hevc"), item("r2", "qcamera.ts")])
            .await;
        assert_eq!(added, 3);
        assert_eq!(q.enqueue(vec![item("r1", "qcamera.ts")]).await, 0, "dup key ignored");
        assert_eq!(q.stats().await, (2, 3), "2 drives, 3 files");

        // next() moves an item to in-flight; it's still counted until done().
        let it = q.next().await;
        assert_eq!(q.stats().await.1, 3);
        q.done(&it.key).await;
        assert_eq!(q.stats().await.1, 2);
    }

    fn seg(ts: &str, seg: i64, file: &str) -> QueueItem {
        QueueItem { seg, key: format!("{ts}-{seg}-{file}"), ..item(ts, file) }
    }

    async fn drain(q: &SyncQueue) -> Vec<String> {
        let mut out = Vec::new();
        while q.stats().await.1 > 0 {
            let it = q.next().await;
            out.push(format!("{}/{}/{}", it.ts, it.seg, it.file));
            q.done(&it.key).await;
        }
        out
    }

    fn batch() -> Vec<QueueItem> {
        vec![
            seg("00000001--a", 0, "fcamera.hevc"),
            seg("00000001--a", 0, "qcamera.ts"),
            seg("00000001--a", 0, "qlog.zst"),
            seg("00000002--b", 1, "qcamera.ts"),
            seg("00000002--b", 0, "qcamera.ts"),
            seg("00000002--b", 0, "qlog.zst"),
        ]
    }

    #[tokio::test]
    async fn by_type_takes_each_type_across_drives_first() {
        let q = SyncQueue::default();
        let types = ["qlog", "qcamera", "fcamera"].map(String::from).to_vec();
        q.set_policy(Policy { types, by_drive: false }).await;
        q.enqueue(batch()).await;
        assert_eq!(
            drain(&q).await,
            [
                "00000002--b/0/qlog.zst",
                "00000001--a/0/qlog.zst",
                "00000002--b/0/qcamera.ts",
                "00000002--b/1/qcamera.ts",
                "00000001--a/0/qcamera.ts",
                "00000001--a/0/fcamera.hevc",
            ]
        );
    }

    #[tokio::test]
    async fn by_drive_finishes_the_newest_drive_first() {
        let q = SyncQueue::default();
        let types = ["qlog", "qcamera", "fcamera"].map(String::from).to_vec();
        q.set_policy(Policy { types, by_drive: true }).await;
        q.enqueue(batch()).await;
        assert_eq!(
            drain(&q).await,
            [
                "00000002--b/0/qlog.zst",
                "00000002--b/0/qcamera.ts",
                "00000002--b/1/qcamera.ts",
                "00000001--a/0/qlog.zst",
                "00000001--a/0/qcamera.ts",
                "00000001--a/0/fcamera.hevc",
            ]
        );
    }

    #[tokio::test]
    async fn unlisted_types_go_last_and_has_type_tracks_them() {
        let q = SyncQueue::default();
        q.set_policy(Policy { types: vec!["fcamera".into()], by_drive: false }).await;
        q.enqueue(batch()).await;
        assert!(q.has_type("qcamera").await);
        let first = q.next().await;
        assert_eq!(first.file, "fcamera.hevc");
        q.done(&first.key).await;
        assert!(!q.has_type("fcamera").await);
    }
}

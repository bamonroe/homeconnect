//! Device sync over SSH. The openpilot uploader can't be repointed at us (it's a
//! forkserver-spawned process that never inherits `continue.sh`'s `API_HOST` —
//! see CLAUDE.md), so instead of waiting to be pushed to, homeconnect **pulls**:
//! it SSHes to the device, lists `/data/media/0/realdata`, and reconciles each
//! segment file against the DB, fetching what's missing and parsing what's on
//! disk but not yet registered.
//!
//! The diff keys on **DB registration**, not blob presence: a qlog blob can be on
//! disk (e.g. a legacy manual import) yet never parsed into a route — so we still
//! register it (from the on-disk blob, no re-pull). Default (background) tier =
//! `qlog` + `qcamera`; full-res cameras + `rlog` are pulled on demand per route.

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use serde::Serialize;

use crate::device_ssh;
use crate::error::AppResult;
use crate::ingest::{ingest_segment_file, register_segment_file};
use crate::models::Device;
use crate::state::AppState;
use crate::storage::blob_key;
use crate::sync_queue::QueueItem;

const REALDATA_DIR: &str = "/data/media/0/realdata";
/// settings-table key for the runtime on/off toggle.
const ENABLED_KEY: &str = "sync_enabled";
/// settings-table key for the runtime loop interval (seconds; 0 = loop off).
const INTERVAL_KEY: &str = "sync_interval";
/// Don't let the loop run hotter than this, whatever the configured interval.
const MIN_INTERVAL_SECS: u64 = 10;
/// settings-table key for the default set of data types to sync.
const TYPES_KEY: &str = "sync_types";
/// settings-table key for the "delete device copy after a safe pull" toggle.
const AUTOPRUNE_KEY: &str = "device_autoprune";
/// settings-table key for the on-the-road profile toggle.
const ROAD_KEY: &str = "sync_road";
/// settings-table key for the types synced on the road (comma list; empty =
/// qlog only).
const ROAD_TYPES_KEY: &str = "sync_road_types";
/// settings-table key for the home Wi-Fi names (JSON array of SSIDs).
const HOME_NETS_KEY: &str = "sync_home_networks";
/// settings-table key for the hotspot Wi-Fi names (JSON array of SSIDs).
const HOTSPOT_NETS_KEY: &str = "sync_hotspot_networks";
/// settings-table key for the pull order: the data types, most wanted first
/// (comma list).
const PRIORITY_KEY: &str = "sync_priority";
/// settings-table key for pulling drive by drive instead of type by type.
const BY_DRIVE_KEY: &str = "sync_by_drive";
/// The default pull order: what makes a drive browsable first (the log, then
/// the road video with audio), the big full-res cameras last.
const DEFAULT_PRIORITY: [&str; 6] = ["qlog", "qcamera", "rlog", "fcamera", "ecamera", "dcamera"];
/// The selectable data types (qlog is always synced — the route needs it — so it
/// isn't listed here).
pub const OPTIONAL_TYPES: [&str; 5] = ["qcamera", "fcamera", "dcamera", "ecamera", "rlog"];
/// Bounded parallel work — enough to amortise scp connection setup without
/// hammering the device or the sqlite writer.
const SYNC_CONCURRENCY: usize = 4;

/// What to scan/enqueue in one `scan` call.
#[derive(Clone, Default)]
pub struct SyncOpts {
    /// `None` → resolve types per route (the route's override, else the global
    /// default). `Some(list)` → force these types for all matched files (an
    /// explicit pull). `qlog` is always pulled regardless.
    pub types: Option<Vec<String>>,
    /// Limit to a single route (the `{ts}` portion); `None` = all routes.
    pub route: Option<String>,
}

/// What the DB already knows about a segment, used to decide if a remote file
/// still needs work.
#[derive(Default, Clone)]
struct Reg {
    qcam: bool,
    fcam: bool,
    dcam: bool,
    ecam: bool,
    rlog: bool,
    qlog_parsed: bool,
}

/// Is automatic sync (connect trigger + periodic loop) currently enabled? Runtime
/// toggle in the settings table; falls back to `HC_SYNC_ENABLED` (default on)
/// when unset. The manual `POST /sync` endpoint ignores this — it's an explicit
/// user action.
pub async fn is_enabled(state: &AppState) -> bool {
    match crate::settings::get(state, ENABLED_KEY).await {
        Some(s) => s == "1" || s.eq_ignore_ascii_case("true"),
        None => state.config.sync_enabled,
    }
}

/// Set the runtime on/off toggle.
pub async fn set_enabled(state: &AppState, on: bool) -> AppResult<()> {
    crate::settings::set(state, ENABLED_KEY, if on { "1" } else { "0" }).await
}

/// The periodic loop interval in seconds (0 = loop off). Runtime setting,
/// falling back to `HC_SYNC_INTERVAL_SECS` when unset.
pub async fn get_interval(state: &AppState) -> u64 {
    match crate::settings::get(state, INTERVAL_KEY).await {
        Some(s) => s.parse().unwrap_or(state.config.sync_interval_secs),
        None => state.config.sync_interval_secs,
    }
}

/// Set the loop interval (seconds; 0 disables the loop).
pub async fn set_interval(state: &AppState, secs: u64) -> AppResult<()> {
    crate::settings::set(state, INTERVAL_KEY, &secs.to_string()).await
}

/// Is auto-prune on? When set, a file's device copy is deleted right after it's
/// safely pulled + stored (reclaims device space; only ever deletes what we hold).
/// Runtime setting, falling back to `HC_DEVICE_AUTOPRUNE` (default off).
pub async fn is_autoprune_enabled(state: &AppState) -> bool {
    match crate::settings::get(state, AUTOPRUNE_KEY).await {
        Some(s) => s == "1" || s.eq_ignore_ascii_case("true"),
        None => state.config.device_autoprune,
    }
}

/// Set the auto-prune toggle.
pub async fn set_autoprune(state: &AppState, on: bool) -> AppResult<()> {
    crate::settings::set(state, AUTOPRUNE_KEY, if on { "1" } else { "0" }).await
}

/// Every selectable data type (full set), for the "Pull full-res" / sync-all path.
pub fn all_types() -> Vec<String> {
    OPTIONAL_TYPES.iter().map(|s| s.to_string()).collect()
}

/// The default set of data types automatic sync pulls. Runtime setting; falls
/// back to `HC_SYNC_FULLRES` (all types) vs just `qcamera` when unset.
pub async fn get_sync_types(state: &AppState) -> Vec<String> {
    match crate::settings::get(state, TYPES_KEY).await {
        Some(s) => s.split(',').filter(|x| !x.is_empty()).map(str::to_string).collect(),
        None if state.config.sync_fullres => all_types(),
        None => vec!["qcamera".to_string()],
    }
}

/// Set the default sync types (unknown tokens are dropped; order normalised).
pub async fn set_sync_types(state: &AppState, types: &[String]) -> AppResult<()> {
    crate::settings::set(state, TYPES_KEY, &clean_types(types).join(",")).await
}

/// The pull order: every data type (qlog included), most wanted first. A saved
/// list is cleaned (unknown and duplicate tokens dropped) and any type it
/// leaves out is appended in the default order.
pub async fn get_priority(state: &AppState) -> Vec<String> {
    let saved = crate::settings::get(state, PRIORITY_KEY).await.unwrap_or_default();
    clean_priority(saved.split(',').map(str::trim))
}

fn clean_priority<'a>(tokens: impl Iterator<Item = &'a str>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for t in tokens.chain(DEFAULT_PRIORITY) {
        if DEFAULT_PRIORITY.contains(&t) && !out.iter().any(|x| x == t) {
            out.push(t.to_string());
        }
    }
    out
}

/// Pull drive by drive (newest first) rather than type by type? Off by default.
pub async fn is_by_drive(state: &AppState) -> bool {
    matches!(crate::settings::get(state, BY_DRIVE_KEY).await.as_deref(), Some("1") | Some("true"))
}

/// Save the pull order and/or the by-drive switch, and apply them to the queue
/// at once (including what's already queued).
pub async fn set_priority(state: &AppState, order: Option<&[String]>, by_drive: Option<bool>) -> AppResult<()> {
    if let Some(order) = order {
        let clean = clean_priority(order.iter().map(String::as_str));
        crate::settings::set(state, PRIORITY_KEY, &clean.join(",")).await?;
    }
    if let Some(on) = by_drive {
        crate::settings::set(state, BY_DRIVE_KEY, if on { "1" } else { "0" }).await?;
    }
    apply_priority(state).await;
    Ok(())
}

/// Load the saved pull order into the queue.
pub async fn apply_priority(state: &AppState) {
    let policy = crate::sync_queue::Policy {
        types: get_priority(state).await,
        by_drive: is_by_drive(state).await,
    };
    state.sync_queue.set_policy(policy).await;
}

/// Is the on-the-road profile on? Off by default: every network then gets the
/// normal sync types.
pub async fn is_road_enabled(state: &AppState) -> bool {
    matches!(crate::settings::get(state, ROAD_KEY).await.as_deref(), Some("1") | Some("true"))
}

pub async fn set_road_enabled(state: &AppState, on: bool) -> AppResult<()> {
    crate::settings::set(state, ROAD_KEY, if on { "1" } else { "0" }).await
}

/// The data types synced while the device is on the road (qlog is always
/// pulled on top). Defaults to none, i.e. the driving log only.
pub async fn get_road_types(state: &AppState) -> Vec<String> {
    crate::settings::get(state, ROAD_TYPES_KEY)
        .await
        .map(|s| s.split(',').filter(|x| !x.is_empty()).map(str::to_string).collect())
        .unwrap_or_default()
}

pub async fn set_road_types(state: &AppState, types: &[String]) -> AppResult<()> {
    crate::settings::set(state, ROAD_TYPES_KEY, &clean_types(types).join(",")).await
}

/// Wi-Fi names (SSIDs) that count as home. When any are listed, every other
/// network counts as on the road.
pub async fn get_home_networks(state: &AppState) -> Vec<String> {
    get_ssids(state, HOME_NETS_KEY).await
}

pub async fn set_home_networks(state: &AppState, nets: &[String]) -> AppResult<()> {
    set_ssids(state, HOME_NETS_KEY, nets).await
}

/// Wi-Fi names (SSIDs) that always count as on the road: phone hotspots.
pub async fn get_hotspot_networks(state: &AppState) -> Vec<String> {
    get_ssids(state, HOTSPOT_NETS_KEY).await
}

pub async fn set_hotspot_networks(state: &AppState, nets: &[String]) -> AppResult<()> {
    set_ssids(state, HOTSPOT_NETS_KEY, nets).await
}

/// A list of SSIDs, stored as JSON because an SSID can contain commas.
async fn get_ssids(state: &AppState, key: &str) -> Vec<String> {
    crate::settings::get(state, key)
        .await
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

/// Save a list of SSIDs, trimmed, without blanks or duplicates.
async fn set_ssids(state: &AppState, key: &str, nets: &[String]) -> AppResult<()> {
    let mut clean: Vec<String> = Vec::new();
    for n in nets.iter().map(|n| n.trim()).filter(|n| !n.is_empty()) {
        if !clean.iter().any(|c| c == n) {
            clean.push(n.to_string());
        }
    }
    let json = serde_json::to_string(&clean).map_err(|e| crate::error::AppError::Other(e.into()))?;
    crate::settings::set(state, key, &json).await
}

/// What the device's network looked like at its last scan.
#[derive(Clone, Serialize)]
pub struct NetSeen {
    /// Wi-Fi name, empty when not on Wi-Fi (or the device couldn't say).
    pub ssid: String,
    /// openpilot's `NetworkMetered` param.
    pub metered: bool,
    /// Whether the on-the-road profile applied.
    pub road: bool,
    /// Unix seconds.
    pub at: i64,
}

fn seen_map() -> &'static Mutex<HashMap<String, NetSeen>> {
    static M: OnceLock<Mutex<HashMap<String, NetSeen>>> = OnceLock::new();
    M.get_or_init(|| Mutex::new(HashMap::new()))
}

/// The network each device was on at its last scan (dongle → state), since
/// this server started.
pub fn networks_seen() -> HashMap<String, NetSeen> {
    seen_map().lock().map(|m| m.clone()).unwrap_or_default()
}

/// Remember a device's network, logging when it switches profile.
fn note_network(dongle: &str, seen: NetSeen) {
    let Ok(mut m) = seen_map().lock() else { return };
    let prev = m.get(dongle).map(|p| p.road);
    if prev != Some(seen.road) {
        tracing::info!(
            %dongle, ssid = %seen.ssid, metered = seen.metered,
            "devsync: {} profile", if seen.road { "on-the-road" } else { "home" }
        );
    }
    m.insert(dongle.to_string(), seen);
}

/// The network lines `scan` asks for ahead of its file listing:
/// `HC_METERED=<0|1>` and `HC_SSID=<name>`.
fn parse_network(listing: &str) -> (bool, String) {
    let mut metered = false;
    let mut ssid = String::new();
    for line in listing.lines() {
        if let Some(v) = line.strip_prefix("HC_METERED=") {
            metered = v.trim() == "1";
        } else if let Some(v) = line.strip_prefix("HC_SSID=") {
            ssid = v.trim_end_matches('\r').to_string();
        }
    }
    (metered, ssid)
}

/// Does the on-the-road profile apply? Only when it's turned on, and then when:
/// the device says its connection is metered; it isn't on Wi-Fi (its own
/// cellular modem, or no answer); it's on a listed hotspot; or home networks
/// are listed and it isn't on one of them. With no home list, any Wi-Fi that
/// isn't a listed hotspot gets the normal types.
fn is_road(enabled: bool, metered: bool, ssid: &str, home: &[String], hotspots: &[String]) -> bool {
    enabled
        && (metered
            || ssid.is_empty()
            || hotspots.iter().any(|h| h == ssid)
            || (!home.is_empty() && !home.iter().any(|h| h == ssid)))
}

/// Normalise a requested type list to the known optional types (order preserved).
fn clean_types(types: &[String]) -> Vec<String> {
    OPTIONAL_TYPES
        .iter()
        .copied()
        .filter(|t| types.iter().any(|x| x == t))
        .map(str::to_string)
        .collect()
}

/// A route's per-drive override of the synced types: `None` = inherit the global
/// default; `Some(list)` = an explicit choice (possibly empty = qlog only).
pub async fn get_route_override(state: &AppState, fullname: &str) -> Option<Vec<String>> {
    let row: Option<Option<String>> =
        sqlx::query_scalar::<_, Option<String>>("SELECT sync_types FROM routes WHERE fullname = ?")
            .bind(fullname)
            .fetch_optional(&state.pool)
            .await
            .ok()
            .flatten();
    match row {
        // Row exists with a non-NULL value → explicit override.
        Some(Some(s)) => Some(s.split(',').filter(|x| !x.is_empty()).map(str::to_string).collect()),
        // No row, or NULL → inherit the global default.
        _ => None,
    }
}

/// The effective synced types for a route: its override, else the global default.
pub async fn effective_route_types(state: &AppState, fullname: &str) -> Vec<String> {
    match get_route_override(state, fullname).await {
        Some(t) => t,
        None => get_sync_types(state).await,
    }
}

/// Set (`Some`) or clear (`None` → inherit default) a route's type override.
pub async fn set_route_override(
    state: &AppState,
    fullname: &str,
    types: Option<&[String]>,
) -> AppResult<()> {
    let value: Option<String> = types.map(|t| clean_types(t).join(","));
    sqlx::query("UPDATE routes SET sync_types = ? WHERE fullname = ?")
        .bind(value)
        .bind(fullname)
        .execute(&state.pool)
        .await?;
    Ok(())
}

/// Load every route's override for a dongle, keyed by the route's `{ts}` — used by
/// `scan` to resolve per-route types without a query per file.
async fn load_route_overrides(
    state: &AppState,
    dongle: &str,
) -> AppResult<HashMap<String, Option<Vec<String>>>> {
    let rows: Vec<(String, Option<String>)> =
        sqlx::query_as("SELECT fullname, sync_types FROM routes WHERE device_dongle_id = ?")
            .bind(dongle)
            .fetch_all(&state.pool)
            .await?;
    Ok(rows
        .into_iter()
        .filter_map(|(fullname, st)| {
            let ts = fullname.split_once('|').map(|(_, t)| t.to_string())?;
            let ov = st.map(|s| s.split(',').filter(|x| !x.is_empty()).map(str::to_string).collect());
            Some((ts, ov))
        })
        .collect())
}

/// Spawn the pool of background workers that drain the sync queue. Each pulls (or
/// reconciles from disk) one file at a time; together they bound concurrency.
pub fn spawn_workers(state: AppState) {
    {
        let state = state.clone();
        tokio::spawn(async move { apply_priority(&state).await });
    }
    for _ in 0..SYNC_CONCURRENCY {
        let state = state.clone();
        tokio::spawn(async move {
            loop {
                let item = state.sync_queue.next().await;
                let key = item.key.clone();
                let ty = item.file.split('.').next().unwrap_or_default().to_string();
                process_item(&state, item).await;
                state.sync_queue.done(&key).await;
                // If that drained the queue, or finished the last file of a
                // camera (pulling type by type, the road video is all in while
                // the full-res cameras are still coming), kick the movie builder
                // now instead of waiting for its next interval.
                let (_, files) = state.sync_queue.stats().await;
                let camera_done = ty.ends_with("camera") && !state.sync_queue.has_type(&ty).await;
                if files == 0 || camera_done {
                    state.movie_queue.request_sweep();
                }
            }
        });
    }
}

/// Enqueue a default-tier scan for one device, in response to an event (the
/// device's athena socket connecting). Guarded so reconnect flaps don't re-scan.
pub async fn trigger(state: &AppState, dongle: &str) {
    if !is_enabled(state).await {
        return;
    }
    if !state.athena.try_begin_sync(dongle).await {
        return; // a scan for this dongle is already running
    }
    let device = match crate::access::load_device(state, dongle).await {
        Ok(Some(d)) => d,
        _ => {
            state.athena.end_sync(dongle).await;
            return;
        }
    };
    let opts = SyncOpts { types: None, route: None };
    match scan(state, &device, opts).await {
        Ok(n) if n > 0 => tracing::info!(dongle = %dongle, "devsync (on connect): queued {n} files"),
        Ok(_) => {}
        Err(e) => tracing::warn!(dongle = %dongle, "devsync (on connect): {e}"),
    }
    state.athena.end_sync(dongle).await;
}

/// Spawn the periodic loop: every `HC_SYNC_INTERVAL_SECS` (default 60), pull from
/// any device that's currently online. It complements the connect trigger (see
/// `trigger`), which gives instant pulls on reconnect; the loop catches a device
/// that stays continuously connected. A pass over an idle, up-to-date device is
/// one cheap `find` + diff. Set the interval to 0 to disable the loop (rely on
/// the connect trigger alone). The first tick fires immediately.
pub fn spawn(state: AppState) {
    // The loop re-reads both the on/off toggle (per `sync_all`) and the interval
    // each cycle, so both can be changed from the UI without a restart.
    // `HC_SYNC_ENABLED`/`HC_SYNC_INTERVAL_SECS` only seed the defaults.
    tracing::info!("devsync: sync on connect + periodic loop (toggle + interval set at runtime)");
    tokio::spawn(async move {
        loop {
            let secs = get_interval(&state).await;
            if secs == 0 {
                // Loop off (connect trigger still active); poll for re-enable.
                tokio::time::sleep(Duration::from_secs(60)).await;
                continue;
            }
            if let Err(e) = sync_all(&state).await {
                tracing::warn!("devsync pass error: {e}");
            }
            tokio::time::sleep(Duration::from_secs(secs.max(MIN_INTERVAL_SECS))).await;
        }
    });
}

/// One background pass over every device that is **currently online** (per
/// athena's 10s liveness) and has an address. Gating on `online` is what keeps a
/// short interval cheap: we never fire a 10s SSH timeout at a device that's
/// driven away — only `find` over the tunnel of one that's actually connected.
async fn sync_all(state: &AppState) -> AppResult<()> {
    if !is_enabled(state).await {
        return Ok(());
    }
    let devices: Vec<Device> =
        sqlx::query_as::<_, Device>("SELECT * FROM devices WHERE last_addr != '' AND online = 1")
            .fetch_all(&state.pool)
            .await?;
    for d in devices {
        // Share the connect-trigger's in-flight guard so the two never overlap.
        if !state.athena.try_begin_sync(&d.dongle_id).await {
            continue;
        }
        let opts = SyncOpts { types: None, route: None };
        match scan(state, &d, opts).await {
            Ok(n) if n > 0 => {
                tracing::info!(dongle = %d.dongle_id, "devsync (backstop): queued {n} files")
            }
            Ok(_) => {}
            Err(e) => tracing::warn!(dongle = %d.dongle_id, "devsync (backstop): {e}"),
        }
        state.athena.end_sync(&d.dongle_id).await;
    }
    Ok(())
}

/// List the device's realdata, diff against what the DB already has registered,
/// and **enqueue** the wanted, missing files (the workers do the actual pulling,
/// so callers never block on the transfer). Returns how many files were enqueued.
pub async fn scan(state: &AppState, device: &Device, opts: SyncOpts) -> AppResult<usize> {
    let addr = device.last_addr.clone();
    if addr.is_empty() {
        return Err(crate::error::AppError::BadRequest(
            "device address unknown (not seen online yet)".into(),
        ));
    }

    // One round-trip: the device's network (for the on-the-road profile), then
    // every segment file on it. AGNOS 20 dropped `iwgetid`, so fall back to
    // NetworkManager's cached scan (`--rescan no`: no new scan, ~0.2 s); its terse
    // output escapes `:` in SSIDs as `\:`.
    let cmd = format!(
        "printf 'HC_METERED=%s\\n' \"$(cat /data/params/d/NetworkMetered 2>/dev/null)\"; \
         printf 'HC_SSID=%s\\n' \"$(iwgetid -r 2>/dev/null || nmcli -t -f active,ssid dev wifi list --rescan no 2>/dev/null \
           | sed -n 's/^yes://p' | head -1 | sed 's/\\\\:/:/g')\"; \
         find {REALDATA_DIR} -maxdepth 2 -type f 2>/dev/null"
    );
    let listing = device_ssh::run_background(state, &addr, &cmd).await?;
    let (metered, ssid) = parse_network(&listing);
    let road = is_road(
        is_road_enabled(state).await,
        metered,
        &ssid,
        &get_home_networks(state).await,
        &get_hotspot_networks(state).await,
    );
    note_network(&device.dongle_id, NetSeen { ssid, metered, road, at: crate::db::now_secs() });

    // What's already registered (so we only enqueue what still needs work).
    let reg = load_registration(state, &device.dongle_id).await?;

    // Type resolution: a forced list (explicit pull), or per-route (the route's
    // override, else the global default) so a drive the user trimmed in Manage
    // data isn't re-pulled. On the road the default is the road set, and an
    // override is cut down to it, so nothing big goes over a metered link
    // unless explicitly asked for.
    let forced = opts.types.as_ref();
    let road_types = if road { get_road_types(state).await } else { Vec::new() };
    let global = match (forced, road) {
        (Some(_), _) => Vec::new(),
        (None, true) => road_types.clone(),
        (None, false) => get_sync_types(state).await,
    };
    let overrides: HashMap<String, Option<Vec<String>>> = if forced.is_none() {
        let mut o = load_route_overrides(state, &device.dongle_id).await?;
        if road {
            for list in o.values_mut().flatten() {
                list.retain(|t| road_types.contains(t));
            }
        }
        o
    } else {
        HashMap::new()
    };

    // Segments still being recorded: pulling one would store a truncated file
    // for good (blobs are write-once), and autoprune would then delete the file
    // loggerd is still writing.
    let locked = locked_segments(&listing);

    let mut items: Vec<QueueItem> = Vec::new();
    for line in listing.lines() {
        let Some((ts, seg, file)) = parse_remote_path(line.trim()) else {
            continue;
        };
        if locked.contains(&(ts.clone(), seg)) {
            continue;
        }
        if let Some(route) = &opts.route {
            if &ts != route {
                continue;
            }
        }
        let types: &[String] = match forced {
            Some(t) => t,
            None => overrides
                .get(&ts)
                .and_then(|o| o.as_ref())
                .map(Vec::as_slice)
                .unwrap_or(global.as_slice()),
        };
        if !wanted(&file, types) {
            continue;
        }
        let canonical = format!("{}|{}--{}", device.dongle_id, ts, seg);
        if registered(reg.get(&canonical), &file) {
            continue;
        }
        let key = blob_key(&device.dongle_id, &ts, seg, &file);
        items.push(QueueItem {
            dongle: device.dongle_id.clone(),
            addr: addr.clone(),
            ts,
            seg,
            file,
            key,
        });
    }
    Ok(state.sync_queue.enqueue(items).await)
}

/// Process one queued file: if its blob is already on disk, just register it into
/// the DB (parse the qlog / set the URL — no re-pull); otherwise scp it, store it,
/// and ingest it. Failures are logged; the next scan re-enqueues them.
async fn process_item(state: &AppState, item: QueueItem) {
    let QueueItem { dongle, addr, ts, seg, file, key } = item;

    if state.blobs.exists(&key).await {
        // On disk but not registered — reconcile without touching the network.
        let body = if file.contains("qlog") {
            match state.blobs.get(&key).await {
                Ok(b) => b,
                Err(e) => {
                    tracing::warn!("devsync read blob {key}: {e}");
                    return;
                }
            }
        } else {
            Vec::new() // non-qlog registration only needs the URL, not the bytes
        };
        if let Err(e) = register_segment_file(state, &dongle, &ts, seg, &file, &body).await {
            tracing::warn!("devsync register {key}: {e}");
        } else {
            maybe_prune(state, &addr, &dongle, &ts, seg, &file, &key).await;
        }
        return;
    }

    let remote = format!("{REALDATA_DIR}/{ts}--{seg}/{file}");
    let tmp_dir = state.config.data_dir.join("tmp");
    if let Err(e) = tokio::fs::create_dir_all(&tmp_dir).await {
        tracing::warn!("devsync tmp dir: {e}");
        return;
    }
    let local = tmp_dir.join(&key);

    let res = async {
        device_ssh::pull_file(state, &addr, &remote, &local)
            .await
            .map_err(|e| e.to_string())?;
        let bytes = tokio::fs::read(&local).await.map_err(|e| format!("read tmp: {e}"))?;
        ingest_segment_file(state, &dongle, &ts, seg, &file, &bytes)
            .await
            .map_err(|e| format!("ingest: {e}"))?;
        Ok::<(), String>(())
    }
    .await;

    let _ = tokio::fs::remove_file(&local).await;
    match res {
        Ok(()) => maybe_prune(state, &addr, &dongle, &ts, seg, &file, &key).await,
        Err(e) => tracing::warn!("devsync pull {key}: {e}"),
    }
}

/// Load each segment's registration state for a dongle.
async fn load_registration(state: &AppState, dongle: &str) -> AppResult<HashMap<String, Reg>> {
    let rows: Vec<(String, String, String, String, String, String, String)> = sqlx::query_as(
        "SELECT canonical_name, qcam_url, fcam_url, dcam_url, ecam_url, rlog_url, qlog_url \
         FROM segments WHERE canonical_route_name LIKE ?",
    )
    .bind(format!("{dongle}|%"))
    .fetch_all(&state.pool)
    .await?;

    Ok(rows
        .into_iter()
        .map(|(name, qcam, fcam, dcam, ecam, rlog, qlog)| {
            (
                name,
                Reg {
                    qcam: !qcam.is_empty(),
                    fcam: !fcam.is_empty(),
                    dcam: !dcam.is_empty(),
                    ecam: !ecam.is_empty(),
                    rlog: !rlog.is_empty(),
                    // `ingest::register_segment_file` sets `qlog_url` after parsing
                    // — a GPS-independent "this qlog was parsed" marker.
                    qlog_parsed: !qlog.is_empty(),
                },
            )
        })
        .collect())
}

/// Is this remote file already registered in the DB (so we can skip it)?
fn registered(reg: Option<&Reg>, file: &str) -> bool {
    let Some(r) = reg else { return false };
    if file.contains("qlog") {
        r.qlog_parsed
    } else if file.contains("qcamera") {
        r.qcam
    } else if file.contains("fcamera") {
        r.fcam
    } else if file.contains("dcamera") {
        r.dcam
    } else if file.contains("ecamera") {
        r.ecam
    } else if file.contains("rlog") {
        r.rlog
    } else {
        true // unknown file type → nothing to do
    }
}

/// Parse a remote realdata file path into `(ts, segment, filename)`.
/// `/data/media/0/realdata/00000009--f3d1ef15b7--5/qcamera.ts`
///   → (`00000009--f3d1ef15b7`, 5, `qcamera.ts`). Non-segment paths (e.g. the
/// `boot/` dir) return `None`.
fn parse_remote_path(path: &str) -> Option<(String, i64, String)> {
    let rest = path.strip_prefix(REALDATA_DIR)?.trim_start_matches('/');
    let (dir, file) = rest.split_once('/')?;
    // dir = "<ts>--<seg>"; split the final "--<seg>" off the right.
    let (ts, seg) = dir.rsplit_once("--")?;
    let seg: i64 = seg.parse().ok()?;
    if ts.is_empty() || file.is_empty() {
        return None;
    }
    Some((ts.to_string(), seg, file.to_string()))
}

/// Delete specific segment files for one route off the **device** over SSH.
/// `files` is a list of `(segment, filename)`. Only the device copies are touched
/// (the caller manages the server's blobs separately). Returns how many of the
/// requested files actually existed and were removed. Requires the device online.
pub async fn delete_on_device(
    state: &AppState,
    device: &Device,
    ts: &str,
    files: &[(i64, String)],
) -> AppResult<usize> {
    if device.last_addr.is_empty() {
        return Err(crate::error::AppError::BadRequest(
            "device address unknown (not seen online yet)".into(),
        ));
    }
    if !safe_component(ts) {
        return Err(crate::error::AppError::BadRequest("bad route id".into()));
    }
    // Build absolute remote paths, skipping anything with shell-unsafe characters.
    let paths: Vec<String> = files
        .iter()
        .filter(|(_, name)| safe_component(name))
        .map(|(seg, name)| format!("{REALDATA_DIR}/{ts}--{seg}/{name}"))
        .collect();
    if paths.is_empty() {
        return Ok(0);
    }
    // Per path: if it exists, remove it and echo it (so we count only what was
    // really there). Trailing `true` keeps the overall exit status 0 even when the
    // last file was already gone (so `run` doesn't treat it as a failure).
    let script = paths
        .iter()
        .map(|p| format!("[ -e '{p}' ] && rm -f '{p}' && echo '{p}'"))
        .collect::<Vec<_>>()
        .join("; ");
    let out = device_ssh::run(state, &device.last_addr, &format!("{script}; true")).await?;
    let removed = out.lines().filter(|l| !l.trim().is_empty()).count();
    tracing::info!(dongle = %device.dongle_id, %ts, removed, "devsync: deleted files on device");
    Ok(removed)
}

/// A path component is safe to embed in a single-quoted shell word iff it's a plain
/// `[A-Za-z0-9._-]` token (no quotes/metacharacters). realdata ids/filenames always are.
fn safe_component(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// If auto-prune is on and we now hold the blob, delete the device's copy of this
/// one file to reclaim space. Best-effort: a failure just leaves it for next time.
/// Never deletes a file we don't already have stored.
async fn maybe_prune(state: &AppState, addr: &str, dongle: &str, ts: &str, seg: i64, file: &str, key: &str) {
    if !is_autoprune_enabled(state).await || !state.blobs.exists(key).await || !safe_component(file) {
        return;
    }
    let remote = format!("{REALDATA_DIR}/{ts}--{seg}/{file}");
    match device_ssh::run_background(state, addr, &format!("rm -f '{remote}'")).await {
        Ok(_) => tracing::debug!(%dongle, %ts, seg, %file, "autoprune: removed device copy"),
        Err(e) => tracing::warn!(%dongle, %ts, seg, %file, "autoprune: {e}"),
    }
}

/// Segments the device is still recording. loggerd creates `rlog.lock` in a
/// segment's directory when it opens the segment and removes it when it rotates
/// to the next one or the drive ends (openpilot's own uploader skips any
/// directory holding a `.lock` file for the same reason).
fn locked_segments(listing: &str) -> HashSet<(String, i64)> {
    listing
        .lines()
        .filter_map(|l| parse_remote_path(l.trim()))
        .filter(|(_, _, file)| file.ends_with(".lock"))
        .map(|(ts, seg, _)| (ts, seg))
        .collect()
}

/// Map a filename to its optional data-type token (`None` for qlog/unknown).
fn file_type(file: &str) -> Option<&'static str> {
    OPTIONAL_TYPES.iter().copied().find(|t| file.contains(t))
}

/// Should this file be pulled, given the selected types? `qlog` is always pulled
/// (the route can't exist without it); everything else must be in `types`.
fn wanted(file: &str, types: &[String]) -> bool {
    if file.contains("qlog") {
        return true;
    }
    file_type(file).is_some_and(|t| types.iter().any(|x| x == t))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_segment_paths() {
        assert_eq!(
            parse_remote_path("/data/media/0/realdata/00000009--f3d1ef15b7--5/qcamera.ts"),
            Some(("00000009--f3d1ef15b7".into(), 5, "qcamera.ts".into()))
        );
        assert_eq!(
            parse_remote_path("/data/media/0/realdata/00000009--f3d1ef15b7--12/qlog.zst"),
            Some(("00000009--f3d1ef15b7".into(), 12, "qlog.zst".into()))
        );
    }

    #[test]
    fn skips_segments_still_recording() {
        let listing = "/data/media/0/realdata/0000022d--aa--0/qlog.zst\n\
                       /data/media/0/realdata/0000022d--aa--1/rlog.lock\n\
                       /data/media/0/realdata/0000022d--aa--1/qlog.zst\n";
        let locked = locked_segments(listing);
        assert!(locked.contains(&("0000022d--aa".to_string(), 1)));
        assert!(!locked.contains(&("0000022d--aa".to_string(), 0)));
        assert_eq!(locked.len(), 1);
    }

    #[test]
    fn reads_network_lines() {
        let l = "HC_METERED=1\nHC_SSID=Pixel hotspot, 5G\n/data/media/0/realdata/a--b--0/qlog.zst\n";
        assert_eq!(parse_network(l), (true, "Pixel hotspot, 5G".to_string()));
        assert_eq!(parse_network("HC_METERED=\nHC_SSID=\n"), (false, String::new()));
        assert_eq!(parse_network(""), (false, String::new()));
    }

    #[test]
    fn road_profile_rules() {
        let home = vec!["conch".to_string()];
        let hot = vec!["Bamorang".to_string()];
        // Off: never the road profile.
        assert!(!is_road(false, true, "Bamorang", &home, &hot));
        // Metered always counts, even on a home network.
        assert!(is_road(true, true, "conch", &home, &[]));
        // Not on Wi-Fi (the device's own modem) is always the road.
        assert!(is_road(true, false, "", &[], &[]));
        // No lists: every Wi-Fi gets the normal types.
        assert!(!is_road(true, false, "Parents", &[], &[]));
        // A listed hotspot is the road; other Wi-Fi isn't.
        assert!(is_road(true, false, "Bamorang", &[], &hot));
        assert!(!is_road(true, false, "Parents", &[], &hot));
        // Home list set: anything not on it is the road.
        assert!(!is_road(true, false, "conch", &home, &[]));
        assert!(is_road(true, false, "Parents", &home, &[]));
    }

    #[test]
    fn priority_is_cleaned_and_completed() {
        let got = clean_priority(["fcamera", "bogus", "qlog", "fcamera", ""].into_iter());
        assert_eq!(got, ["fcamera", "qlog", "qcamera", "rlog", "ecamera", "dcamera"]);
        assert_eq!(clean_priority(std::iter::empty()), DEFAULT_PRIORITY);
    }

    #[test]
    fn rejects_non_segment_paths() {
        assert_eq!(parse_remote_path("/data/media/0/realdata/boot/somefile.bz2"), None);
        assert_eq!(parse_remote_path("/etc/passwd"), None);
        assert_eq!(parse_remote_path("/data/media/0/realdata/00000009--abc--x/qlog.zst"), None);
    }

    #[test]
    fn type_filter() {
        let default: Vec<String> = vec!["qcamera".into()];
        let all = all_types();
        // qlog always pulled, regardless of selected types.
        assert!(wanted("qlog.zst", &[]));
        assert!(wanted("qcamera.ts", &default));
        assert!(!wanted("fcamera.hevc", &default));
        assert!(!wanted("rlog.zst", &default));
        // full set pulls everything.
        for f in ["qcamera.ts", "fcamera.hevc", "dcamera.hevc", "ecamera.hevc", "rlog.zst"] {
            assert!(wanted(f, &all), "{f} should be wanted with all types");
        }
        assert!(!wanted("random.txt", &all));
        assert_eq!(file_type("dcamera.hevc"), Some("dcamera"));
        assert_eq!(file_type("qlog.zst"), None);
    }

    #[test]
    fn safe_components() {
        // realdata ids and filenames are plain tokens.
        assert!(safe_component("00000009--f3d1ef15b7"));
        assert!(safe_component("qcamera.ts"));
        assert!(safe_component("qlog.zst"));
        // shell-dangerous or empty strings are rejected (no single-quote escape).
        assert!(!safe_component(""));
        assert!(!safe_component("a'; rm -rf /"));
        assert!(!safe_component("a b"));
        assert!(!safe_component("$(whoami)"));
        assert!(!safe_component("../etc"));
    }

    #[test]
    fn registration_gate() {
        // Unknown segment → always needs work.
        assert!(!registered(None, "qlog.zst"));
        let r = Reg { qcam: true, qlog_parsed: false, ..Default::default() };
        assert!(registered(Some(&r), "qcamera.ts")); // qcam already set → skip
        assert!(!registered(Some(&r), "qlog.zst")); // qlog not parsed → do it
        let r2 = Reg { qlog_parsed: true, fcam: false, ..Default::default() };
        assert!(registered(Some(&r2), "qlog.zst"));
        assert!(!registered(Some(&r2), "fcamera.hevc"));
    }
}

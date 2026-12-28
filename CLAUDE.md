# CLAUDE.md — homeconnect developer guide

Everything needed to continue developing homeconnect. Read alongside
[README.md](./README.md) (user-facing) and the design notes below.

## What this is

A from-scratch, home-first reimplementation of comma connect (see README). The
**device-facing API is a fixed contract** — the comma speaks comma's protocol and
can't be changed, so those endpoints must match exactly. Everything else is ours.
(The interim Konik / RtZ reference deploys have been retired; for device behavior
questions, diff against the upstream commaai/connect + openpilot sources.)

## Commits

**Commit autonomously — no confirmation needed.** Just commit (and push) when work
is in a good state; don't ask first.

**Commit atomically.** Each commit is one self-contained, logical change with a
clear message — not a grab-bag. Build + tests should pass at every commit, so any
commit can be reverted or bisected on its own. Prefer several focused commits over
one sweeping one when a change spans independent concerns.

**Commit often, atomically, and push to the remote just as often.** Commit and
push frequently as work progresses — never let uncommitted work sit in the working
tree. The moment a logical piece is done and building, commit it atomically and
push it to the remote. Uncommitted changes are lost if a session ends, so pushing
promptly is how the work is kept safe, not just tidy.

## Build / test / run — use the containers

The host lacks `capnp`, `ffmpeg`, and `node`, and we want root-free builds, so
**all building and testing happens in Docker.** Two compose files, two projects:

- **`docker-compose.dev.yml`** (project `homeconnect-dev`, container
  `homeconnect-dev`): the toolchain (`Dockerfile.dev` = rust + capnproto + node +
  ffmpeg), repo bind-mounted at `/work`, cargo caches in `/work/.dev/`, no port.
  ```sh
  docker compose -f docker-compose.dev.yml up -d
  docker compose -f docker-compose.dev.yml exec app cargo build
  docker compose -f docker-compose.dev.yml exec app cargo test            # full suite
  docker compose -f docker-compose.dev.yml exec app cargo test --test m5_transcode
  docker compose -f docker-compose.dev.yml exec --workdir /work/web app npm run build
  ```
- **`docker-compose.yml`** (project `homeconnect`, container `homeconnect-server`):
  the production service — lean multi-stage `Dockerfile` (release binary + built
  SPA + ffmpeg), `restart: unless-stopped`, binds `127.0.0.1:8099`, data on the
  bulk disk, secrets from `.env`.
  ```sh
  docker compose build && docker compose up -d
  docker compose logs -f
  ```

> The two compose files have distinct top-level `name:` so they don't clobber
> each other (both define a service named `app`). The host also has an unrelated
> **distrobox** named `homeconnect` — hence the prod container is `homeconnect-server`.

**Deploy a change:** rebuild the SPA (if `web/` changed), then
`docker compose build && docker compose up -d`. Migrations are embedded in the
binary via `sqlx::migrate!`, so the runtime image needs no migrations dir and no
DB at build time (queries are runtime `query_as`/`query`, not the compile-checked
macros).

## Module layout (`src/`)

| File | Responsibility |
|---|---|
| `lib.rs` | `build_state()`, the axum `router()`, all route wiring |
| `main.rs` | bootstrap, tracing, CLI subcommands (`create-user`, `reparse`, `reparse-rlog`, `ev-inspect`, `qlog-inspect`), spawns workers |
| `config.rs` | `Config` from `HC_*` env (bind, data dir, public URL, jwt secret, web dir, retention, `vaapi_device`, sync/movie/autoprune seeds) |
| `state.rs` | `AppState { config, pool, blobs, athena, sync_queue, movie_queue }` |
| `db.rs` | SQLite pool (WAL), `migrate!`, `now_millis/now_secs` |
| `models.rs` | `User`, `Device` `FromRow` structs (booleans are `i64`) |
| `error.rs` | `AppError` → HTTP; `AppResult<T>` |
| `auth.rs` | JWT issue/verify (HS512 user, ES256/RS256 device), Argon2, the `Auth` + `AuthUser` extractors |
| `access.rs` | `can_view_device/dongle/route` + `load_device` authorization helpers |
| `storage.rs` | filesystem blob store; key = `{dongle}_{ts}--{seg}--{file}`, sharded by sha256 |
| `ingest.rs` | `connectincoming` PUT handlers; qlog→parse, everything else→register URL |
| `parse.rs` | qlog decode (capnp) → routes/segments + coords/events/telemetry (incl. MADS lateral/longitudinal engagement + driver monitoring: face/distracted/awareness + the `radarState` lead car `lead_d`/`lead_v`)/sprite + per-drive stats (incl. following distance, mig 0012: `follow_*`/`close_*`/`min_gap`, time headway at ≥ `FOLLOW_MIN_MS`, split by openpilot longitudinal); `extract_model` builds `model.json` (modelV2 path/lanes/lead from the rlog) for the overlay/top-down; `extract_ev` builds `ev.json` (EV pack power/current/voltage/SoC + motor force, 0.5 s averages) and per-segment `ev_kwh_out/ev_kwh_regen/ev_seconds/ev_meters` (mig 0011, summed onto routes) — both via `parse_rlog_and_store`, one decompress per rlog; haversine; route aggregation; `reparse_all` |
| `cereal/mod.rs` | generated capnp bindings (built by `build.rs` from `vendor/cereal`) |
| `athena.rs` | device websocket: `ConnectionManager`, 10s ping, online/offline, stale reaper |
| `serve.rs` | `connectdata` blob serving with HTTP Range (206); transcode + audio serving |
| `transcode.rs` | HEVC→H.264 (VAAPI qp28 or CPU libx264 veryfast/crf23, CPU fallback), audio extract, disk-cached, semaphore-bounded; runtime device selection (`list/current/set_device`); `ffprobe` duration; `clean_cache_tmp` (orphaned `.tmp.ts`/`.part` sweep at startup) |
| `movie.rs` | Per-drive stitched "movie" artifacts: all of a camera's segments concatenated (ffmpeg `concat:` protocol — raw HEVC + TS byte-concatenate cleanly, no temp) and encoded **once** into a single seekable H.264 MP4 with qcamera's audio muxed in. qcamera is re-encoded to constant 20fps too (a stream copy is variable-rate across segment joins → browsers ignore playbackRate); HEVC cams encoded (same VAAPI/CPU choice as transcode). Route-level blob `{dongle}_{ts}--movie--{cam}.mp4`; `movies` table (mig 0008) tracks freshness (built `seg_count`). `spawn` runs a `sweep` that builds any drive fully covered by a camera but missing/stale — eager, background. On/off + interval + encode settings (resolution `movie_scale` native/854/640, quality `movie_crf` → x264 crf and VAAPI `qp=crf+5`, `movie_preset`) are runtime settings (enable/interval seeded from `HC_MOVIE_ENABLED`/`HC_MOVIE_INTERVAL_SECS`), re-read each cycle/build and honored mid-sweep; `reencode_all` (POST `/v1/admin/encoding/reencode`) clears non-disabled movies so they rebuild with new settings — a **separate loop** from devsync, not gated by the sync toggle. The interval sleep wakes early via `MovieQueue::request_sweep`, which the devsync workers call when the pull queue drains (`stats().files == 0`) — so a freshly-synced drive starts encoding within seconds instead of waiting a full interval. `MovieQueue` (in `AppState`) tracks live progress for the header badge (`/v1/movies/queue`). `status` powers the UI; `delete` drops a movie+row (used for rebuild + when source segments are deleted); `disable` deletes the blob and sets `movies.disabled=1` so a user-deleted movie isn't auto-rebuilt (Manage data → Delete/Rebuild via `POST /v1/route/{fullname}/movie/{cam}` `{action}`). Empty/0-byte sources are skipped and unbuildable attempts marked (`movies.bytes=0`) so they aren't retried |
| `subs.rs` | Per-drive **subtitles**: concatenates the qcamera audio (same `av_lead` silence pad as `movie.rs`, so cue times match the movie timeline), slices it into 5-minute 16 kHz mono WAV chunks, POSTs each to a whisper.cpp server (`/inference`, `response_format=vtt`), shifts + merges the cues, and stores one route-level blob `{dongle}_{ts}--subs--en.vtt`. `subs` table (mig 0010) tracks freshness/disable exactly like `movies`. Background `spawn` loop sweeps drives whose audio covers the whole drive; runtime toggle + server URL in Settings (`subs_enabled`, `whisper_url`, seeded from `HC_SUBS_ENABLED`/`HC_WHISPER_URL`). Served at `GET /v1/route/{fullname}/subs.vtt` (public-route aware, so share links keep captions); status/delete/rebuild at `GET/POST /v1/route/{fullname}/subs`; admin `GET/POST /v1/admin/subs` + `POST /v1/admin/subs/rebuild` |
| `retention.rs` | hourly **per-type** prune: each of `storage::DATA_TYPES` has `Limits {days, max_drives, max_gb}` (settings key `retention_types`, JSON), plus a whole-store `max_gb` (`retain_gb`) that only takes the oldest drives' **videos**. Never deletes a drive: `purge_types` (shared with Manage data's server delete) removes a type's segment blobs, clears its URL column, drops a camera's transcode cache + movie, re-aggregates, and pins the route's sync types so devsync doesn't re-pull it. Unset `retention_types` seeds the video types from the legacy `retain_days`/`retain_max_drives` (logs unlimited). `type_bytes` reports usage per type |
| `ignore.rs` | "ignore rules" (DNF: OR of AND-conditions on per-drive `miles`/`minutes`) stored in `settings.ignore_rules`; `is_ignored` filters trivial drives out of the Drives list (`routes_segments` adds an `ignored` flag) + Stats (`my_stats`/`my_paths` skip them). **The only drive filter** — the old hardcoded GPS-less-stub filter (`start_time > 0`) was removed; stubs are 0-mile, so the default rule (`miles < 0.1`, applied when unset) hides them. Editable/removable in Settings (saving `[]` = off). Reversible, nothing deleted |
| `api/users.rs` | login, `/v1/me`, self password change (`POST /v1/me/password`, verifies current); admin user management — `GET/POST /v1/admin/users` (list/create), `POST /v1/admin/users/{identity}` (toggle `is_admin`/email), `POST .../password` (admin reset), `DELETE .../{identity}` (delete: unclaims devices + drops shares first for FKs); the `create_user_row` CLI helper. Guard rails: never remove/delete the last admin, no self-delete. The `is_admin` flag is the whole permission model |
| `api/v1.rs` | `upload_url(s)`, device info/location/stats, `my_devices`/`unpaired_devices`/`claim`, `my_stats`/`my_paths` (all-time + all-drives map), `routes_segments`, `camera_m3u8` (qcamera + transcoded cams + audio), `route_movies`/`movie_queue`/`route_movie_action`. **Public sharing:** `set_route_public` (`POST /v1/route/{fullname}/public`, owner/admin/shared) toggles `routes.is_public`; `route_info` (`GET …/info`) returns one drive's metadata. `route_info`/`route_movies`/`camera_m3u8` take `Option<Auth>` via `allow_route_view` — open when the route is public (login-free share links, no `sig` on the playlist), else owner/admin/shared. Raw media already gated by `serve.rs` public-route check |
| `api/v2.rs` | `pilotauth` (register), `pilotpair` |
| `api/settings.rs` | admin: retention, transcode-device, drive-sync (toggle/interval/types/autoprune), movie-encoding (toggle/interval/quality + re-encode-all), road-camera calibration (`cam-calib`), drive `ignore-rules` — GET/POST + retention run-now |
| `api/manage.rs` | per-route download (streamed stored zip) + delete selected types off the server and/or the device (`target`) |
| `api/onboard.rs` | serves the host-templated `onboard.sh` (repoint + device-scoped SSH key). `--restore <code>` puts a device backup back after a reflash (tailscale node state from the code; settings + model follow over SSH on reconnect). Optional `--tailscale <authkey>` installs the tailscale static binaries (arm64), registers once with the authkey, writes a persistent `up.sh`/`boot.sh` (no authkey stored) and adds a `# homeconnect-tailscale` boot line to `continue.sh`. Login server templated from `HC_TAILNET_LOGIN_SERVER` (headscale); the authkey is a runtime arg, never baked into the public script |
| `api/devsync.rs` | `POST /v1/devices/{d}/sync` — manual SSH-pull trigger (`?full=&route=`); `/v1/sync/queue` stats; `GET/POST /v1/route/{fullname}/sync` per-drive type override |
| `device_ssh.rs` | homeconnect's device-scoped ed25519 keypair; `run` (command) + `pull_file` (scp) over key-only SSH to `comma@<last_addr>` |
| `device_params.rs` | curated allowlist of openpilot params; read/validated-write over SSH (`is_writable`); local write-through cache (`device_params` table): edits are instant + offline, flushed on connect |
| `api/device_params.rs` | `GET/POST /v1/devices/{d}/params` — read/set allowlisted device settings; `GET/POST /v1/devices/{d}/model` — read/switch the sunnypilot driving model (owner/admin) |
| `device_backup.rs` | Backups of the comma's personal state (mig 0013/0014): `capture` reads over SSH in one round trip every param the *running* build flags `BACKUP` in its own `params_keys.h` (+ `EXTRA_KEYS`, minus `SKIP_KEYS`: the model catalog and learned `LiveDelay`), the active model by name, and `continue.sh` / the device key / tailscale `up.sh` + node state. `store` dedupes on a content hash that leaves out the tailscale state (it drifts; the newest row just carries the latest copy); automatic kinds keep 30. Taken on athena connect (hourly at most), before update install/branch, before a restore, and on demand. `plan`/`restore` write only keys the running build still flags BACKUP (others reported as skipped), reset keys unset at backup time, re-pick the model by name from the new catalog, and reboot only after the model download (a reboot clears the pending `ModelManager_DownloadRef`). **After a reflash:** `issue_code` → `onboard.sh --restore <code>` redeems it at `GET /v1/restore/{code}` for the tailscale node state (same tailnet node, no authkey); redeeming arms `on_connect` to restore settings + model on the next connect. Runbook: `docs/upgrade-reflash.md` |
| `api/device_backup.rs` | `GET/POST /v1/devices/{d}/backups`, `GET/DELETE …/backups/{id}`, `POST …/{id}/restore` (`{reboot, preview}`), `POST …/{id}/restore-code`; public `GET /v1/restore/{code}` |
| `device_update.rs` | openpilot software updates over SSH, mirroring the device's Settings → Software screen: `status` (version/branch/staged update, read live), `check` (`SIGUSR1` to `updated`), `download` (`SIGHUP`), `install` (set `DoReboot`), `reboot` (standalone — `DisableUpdates` is only read at `updated` startup, so enabling updates needs one), `set_branch` (validated against the device's own `UpdaterAvailableBranches`), `set_updates_enabled` (`DisableUpdates`). **Every mutating action re-reads `IsOffroad` and refuses unless the car is off.** `pgrep`/`pkill -f` patterns are bracketed (`[s]ystem.updated.updated`) — unbracketed, they match our own SSH shell and the kill signals itself |
| `api/device_update.rs` | `GET/POST /v1/devices/{d}/update` — status + `check`/`download`/`install`/`reboot`/`branch`/`updates` actions (owner/admin, device online) |
| `device_patch.rs` | homeconnect's patches to the device's sunnypilot checkout (`/data/openpilot`): plain `git apply` diffs in `device/patches/` (embedded via `include_str!`), each written against a stock file pinned under `device/patches/base/<commit>/`, with an offline test in `device/tests/` run by `scripts/device-patch.sh test` (applies to the pinned file, reverse-checks, runs the python test in a container). State = `git apply --reverse --check` → `applied`, `--check` → `not_applied`, neither → `conflict` (the file changed; port it). `on_connect` re-checks every patch and records it in `device_patches` (mig 0015), since a sunnypilot update replaces the checkout; it **never re-applies** — changing the device's code is the owner's call. `set_applied` (apply/revert) needs the car off and reboots (manager starts the deleter once at boot). Current patch: `deleter-logs-last` (low-storage deleter removes video first — fcamera/ecamera/dcamera, then qcamera, oldest segment first — and whole segments only when no video is left, so pulled logs survive). Ported to v2026.003.000 (`openpilot/system/loggerd/deleter.py`; only `deleter_thread` is patched, upstream's test-only `deleter_step` is left stock). Came from the comma4 project. Second patch: `hold-set-speed` (v2026.003.000 commit 42be489, `selfdrive/controls/lib/longitudinal_planner.py`): v2026.003 always lets the driving model's acceleration cap speed, and every model tried idles below the set speed; above ~35 mph the patch lifts the model's request to at most 0.7 / 0.35 / 0.25 m/s² (aggressive / standard / relaxed personality), easing off in proportion to the speed still to gain (~6 mph out), while it neither brakes (−0.1…−0.3 fade) nor plans to slow within 10 s. The lead MPC, cruise law, curve control and `shouldStop` are untouched. **Before installing a planner change, run `device/tests/on_device_planner_smoke.py` on the comma** (real capnp types; an `int()` on the personality enum passed the stubbed tests and crashed plannerd on the road). Replay any planner variant against logged drives with `tools/model-eval` `planner_extract` → `planner_replay` (stock reproduces the logged `aTarget`) |
| `api/device_patch.rs` | `GET /v1/devices/{d}/patches` (live check when online, else last recorded), `POST …/patches` `{name, action: apply|revert, reboot?}` (owner/admin, online, car off) |
| `model_select.rs` | sunnypilot driving-model selection over SSH: read `ModelManager_ActiveBundle` (current) + `ModelManager_ModelsCache` (catalog; snake_case) live; switch by writing the bundle's `ref` to `ModelManager_DownloadRef` (v2026.003+; the index also goes to the older `ModelManager_DownloadIndex`), device downloads+activates; revert = remove ActiveBundle. Online-only |
| `devsync.rs` | SSH-pull: `trigger` (on device connect) + optional periodic `spawn`; list `/data/media/0/realdata`, diff vs DB registration, pull/parse missing (qlog+qcamera default; full-res on demand) → `ingest::{ingest,register}_segment_file` |
| `web/` | Svelte 5 + Vite SPA: Login, Drives (Sync now), Drive (HUD overlay, movable panes — drag a pane's header to swap, resize from the corner, half/full toggle, layout saved to `hc_drive_panes`; camera switch, speed, synced audio, Pull full-res; **Share** button → public login-free link `?share={fullname}`, opening the Drive in `readonly` mode that hides Sync/Manage-data/Calibrate), AddDevice, ManageData, Settings, Stats, Queues (encoding + sync queues; header badges link here), Account (every user: change own password; admins also get add/remove users, toggle admin, reset passwords) |

## The fixed device contract (must stay exact)

- **Auth.** Device JWTs are **ES256/RS256**, verified against the device's stored
  `public_key` PEM; the token `identity` is the `dongle_id`. User/server JWTs are
  **HS512** (base64 secret). Token sources, in order: `?sig=`, cookie `jwt`,
  `Authorization: JWT <tok>`, `?access_token=`.
- **`POST /v2/pilotauth`** — query params `imei, imei2, serial, public_key,
  register_token`; verify the device-signed `register_token` ({`register:true`})
  against `public_key`; `dongle_id = sha256(imei+imei2+serial+public_key)[:16]`;
  upsert device; return `{dongle_id, access_token:""}`. **Deterministic** — the
  same inputs reproduce comma.ai's dongle.
- **`GET /v1.4/{dongle}/upload_url`** + **`POST /v1/{dongle}/upload_urls`** — issue
  HS512 upload tokens; URL path transform `…--N--file` → `…/N/file`.
- **`PUT /connectincoming/{dongle}/{ts}/{seg}/{file}`** (+ `/boot`, `/crash`) —
  store to blob; qlog triggers parse; others just register their segment URL.
- **Athena `GET /ws/v2/{dongle}`** (and `/ws/{dongle}`) — device-JWT; ping every
  10s; pong/any frame refreshes `last_athena_ping` (unix **seconds**) + `online`.
  On connect it also fires `devsync::trigger` (the event-driven drive pull).
- Browse (our local user JWT): `/v1/me`, `/v1/me/devices`, `/v1/devices/{d}/routes_segments`,
  `/connectdata/...` (Range), `/v1/route/{fullname}/{cam}.m3u8` (qcamera | fcamera | dcamera |
  ecamera | audio), `/v1/transcode/...` (on-demand H.264), `/v1/audio/...` (extracted track),
  `/v1/route/{fullname}/download?types=` + `POST .../delete`, and admin `/v1/admin/{retention,transcode}`.
  Artifacts served from the blob store: `coords.json`, `events.json`, `telemetry.json`, `sprite.jpg`.

## Gotchas (learned the hard way)

- **capnp** needs the `capnp` compiler binary at build time (in the images, not
  the host). Schemas are vendored under `vendor/cereal/`; `build.rs` runs capnpc
  into `OUT_DIR`, included via `src/cereal/mod.rs`.
- **jsonwebtoken 10** requires a crypto backend feature — we use `rust_crypto` +
  `use_pem` (pure Rust, no C). Reading claims unverified is done by base64-decoding
  the payload (the lib wants a key even with verification "disabled").
- **axum 0.8**: path params are `{name}` (not `:name`); `FromRequestParts` uses
  native async (no `#[async_trait]`); `Option<Auth>` needs `OptionalFromRequestParts`.
- **sqlx 0.9** only accepts `&'static str` for `query()` — no dynamic SQL strings
  (use a static-SQL match or `AssertSqlSafe`).
- **Truncated qlogs**: the **last** segment of a drive often has an incomplete
  zstd/bz2 frame. `parse::decompress` streams and keeps what decoded (don't use
  all-or-nothing `decode_all`).
- **argon2** is pinned to stable **0.5** (0.6 is an RC); enable feature `std` for OsRng.
- **JWT secret rotation** invalidates user logins (re-login) but **not** device
  auth (ES256, verified against stored key).
- The device **caches its dongle** and won't re-run `pilotauth` when the server
  changes — clear `/data/params/d/DongleId` (what `onboard.sh` does) to force
  re-registration so the new server learns its public key.
- **Derived-data time base**: each segment's qlog opens with `initData` carrying
  the **route-start** mono, so `mono - route_base` is already route-relative —
  anchor coords/events/telemetry to that (do *not* add a per-segment `N*60`
  offset, which double-counts). This matches the video timeline.
- **Transcode HLS continuity**: each segment is transcoded independently, so set
  `-output_ts_offset N*60` per segment or the player sees overlapping 0-based
  clips and can't seek (reports ~1 min total).
- **Transcode size**: the on-demand cache was ~5× bloated by `-preset ultrafast`
  (and VAAPI `-qp 24`). `veryfast`/`qp28` cut it with no visible quality loss.
  Real-world full-res road footage is ~12 MB/min at this quality (busy scenes);
  the driver cam (static interior) compresses far better. Don't trust a single
  "easy" segment as representative — measure on a real drive.
- **Movie audio sync**: the comma's mic starts ~2-3s after the camera on the
  **first** segment of a drive (later segments are aligned to ~ms). Concatenating
  the qcamera audio separately drops that lead-in, shifting the whole muxed track
  early by that gap (constant, not growing). `movie::build` probes the first
  segment's audio-vs-video start gap (`av_lead`) and prepends it as silence via
  `-af adelay=<ms>` so the track realigns. `-itsoffset` was tried first but
  interacts nonlinearly with the qcamera input's own A/V normalization (the
  qcamera.ts carries video too) — `adelay` is deterministic. The qcamera "Road"
  movie takes both A/V from the one qcamera input, so that intrinsic gap stays
  aligned without `adelay`.
  **The gap can exceed ffmpeg's probe window.** On many drives the mic starts
  10-15 s in, past the default 5 s / 5 MB probe: the audio stream then has no
  channels, ffprobe reports it starting *with* the video (lead 0, so the movie
  audio plays ~15 s early), and an audio-only extract fails outright ("Output
  file does not contain any stream", which is what broke subtitles on those
  drives). Every ffmpeg/ffprobe that opens qcamera audio passes
  `transcode::AUDIO_PROBE` right before its `-i`; `av_lead` probes the first two
  segments as one input and clamps to 60 s.
- **Movie playbackRate (CFR)**: a movie must be **constant-frame-rate** or browsers
  ignore `<video>.playbackRate` (the speed toggles silently do nothing). The HEVC
  cams are encoded at `-r 20` (CFR) so they're fine; the qcamera movie was once a
  stream copy, but concatenating qcamera.ts segments yields irregular timestamps =
  VFR (`avg_frame_rate` a weird ratio vs a clean `20/1`), which broke speed on the
  Road video — so qcamera is now re-encoded `-vsync cfr -r 20` like the others.
  Check with `ffprobe … avg_frame_rate` when playbackRate misbehaves.
- **Movies vs HLS**: a drive plays as dozens of 1-min clips via HLS, with audio
  (qcamera-only) layered over the silent full-res cams by a JS sync hack. A
  `movie.rs` artifact stitches+encodes the whole drive once into one MP4 **with
  audio muxed in**, so the Drive view plays it via a plain `<video src>` (native
  seek + audio, no hack) when ready and falls back to HLS otherwise. Movies build
  only when a camera fully covers the drive (no mid-drive gaps), so the continuous
  movie timeline lines up with the route-relative model/telemetry `t`.
- **Engagement is two independent axes on sunnypilot (MADS).** Lateral (steering)
  runs independently of longitudinal (gas/brake), so reading only one misses the
  other — a steering-only assist shows nothing if you key on longitudinal alone.
  - **Longitudinal** = `SelfdriveState.enabled` (NOT `cruiseState.enabled`, the
    car's stock cruise, always off on openpilot-longitudinal cars) → Telem `long`.
  - **Lateral** = `selfdriveStateSP.mads.active` (sunnypilot MADS, in `custom.capnp`;
    the SP event is in the qlog at the same rate as `selfdriveState`) → Telem `lat`.
  - Telem `engaged` = `lat || long` (any openpilot control); the HUD chip shows
    "openpilot", "· steer" (lateral only) or "· cruise" (longitudinal only), and
    trip stats (engaged_meters/seconds, disengage count) count either.
  `emit_state_change` is called from BOTH the `SelfdriveState` and
  `SelfdriveStateSP` handlers so a lateral-only engage/disengage still emits a
  timeline event. Telemetry emission is gated until the first state event of a
  segment so there's no boundary flicker.
- **VAAPI**: prod compose passes `/dev/dri` + `group_add` (host `render` gid); the
  image ships mesa + intel VAAPI drivers. Device is runtime-selectable (settings
  table key `transcode_device`); GPU failures fall back to CPU per-transcode. An
  entry-level discrete GPU can be slower than a modern iGPU — measure.
- **Whisper hallucinates on silence.** Most drives have no talking at all, and a
  bare whisper run fills the silence with looped filler ("Thanks for watching…").
  The speech_services whisper container already defaults to Silero VAD +
  `--suppress-nst`, which is why an empty transcript comes back as a bare
  `WEBVTT` header — that's the correct result for a quiet drive, not a failure.
  Audio is chunked (5 min) rather than uploaded whole: a 40-minute drive is a
  ~75 MB WAV in one request.
- **The whisper/denoise services are a separate compose project.** No shared
  docker network, so prod reaches them over `host.docker.internal` (added via
  `extra_hosts: host-gateway`) at the published port, not by service name.
- **After parser changes**, re-run `<bin> reparse` (or `docker compose run --rm app
  reparse`) to regenerate artifacts for already-uploaded drives.
- **The device uploader can't be repointed at us — so we PULL.** `API_HOST` is a
  pure env var (`os.getenv('API_HOST', …)` in openpilot `common/api/comma_connect.py`),
  but the uploader is a `multiprocessing`/forkserver-spawned `PythonProcess` whose
  environment is stripped — `/proc/<uploader>/environ` has none of `API_HOST`,
  `DONGLE_ID`, even `PYTHONPATH` (athenad, a `subprocess.Popen` daemon, gets them,
  which is why the device shows **online** but never uploads). `continue.sh`'s
  export therefore can't reach it. `devsync` sidesteps this by pulling drives over
  SSH instead of waiting to be pushed to.
- **realdata → canonical mapping (free):** the device stores segments as
  `/data/media/0/realdata/<ts>--<seg>/` (e.g. `00000009--f3d1ef15b7--5`). That dir
  name is *already* `{ts}--{seg}`, so `devsync` reuses the on-disk route id verbatim
  as the `timestamp` and the pulled files slot into the same `routes`/`segments`
  rows an HTTP upload would create — no separate naming scheme.
- **Never pull a segment that's still recording.** loggerd keeps an `rlog.lock`
  in the segment directory until it rotates to the next segment (openpilot's own
  uploader skips any directory holding a `.lock`), and `scan` does the same.
  Pulling one early stores a truncated file for good (blobs are write-once) and
  autoprune would `rm` the file loggerd is still writing. This matters whenever
  the device is online while driving (pulling out of the driveway on home Wi-Fi,
  or a phone hotspot).
- **`ingest::ingest_segment_file`** is the single ingest core shared by the HTTP
  upload handler and `devsync`. `store` 403-guards an existing blob, so re-pulls are
  idempotent (devsync also pre-checks `blobs.exists` in its diff).

## Tests

Integration tests in `tests/` drive the real router in-process (lib+bin split).
They use synthetic ES256 devices (openssl) and synthetic/real cereal qlogs:
`m1_e2e`, `m1_athena`, `m2_parse` (incl. telemetry), `m3_browse` (incl. audio.m3u8),
`m4_spa`, `m5_transcode`, `m6_retention`, `m7_devsync` (shared ingest core +
idempotency; `devsync.rs` also has inline unit tests for the realdata path parser
and tier filter), `m_pairing`, `m_onboard`, `m_manage` (zip download + delete),
`m_transcode_device`, `m_sync_road` (on-the-road profile settings round trip), `m_sync_priority` (pull order round trip + live queue reorder; `sync_queue.rs` has inline ordering tests), `m10_follow` (radarState lead → telemetry, following
stats, stale-lead drop, speed floor), `m9_ev` (EV decode, energy totals in either rlog/qlog
order, non-IONIQ gating), `m_patches` (device patch status/access; `device_patch.rs` runs the status shell against the pinned stock file), `m_backup` (backup dedupe + owner-only API; `device_backup.rs` has inline tests for the capture parser, restore plan, model lookup and the restore bundle), `m_subs` (subtitle status/serve/delete + public-share
access; `subs.rs` has inline unit tests for the VTT parse/shift/render round trip).
Run the full suite before deploying.

## Adding things

- **A migration:** add `migrations/000N_*.sql` (idempotent `CREATE TABLE IF NOT
  EXISTS …`); it's embedded and runs on next start.
- **A device/browse endpoint:** handler in the relevant `api/` module → wire in
  `lib.rs::router` → add an integration test.
- **A new derived artifact** from qlogs: extend `parse::accumulate` + write it in
  `parse_and_store` with a `blob_key(...)` (like `telemetry.json`); serve via the
  existing `connectdata` path; then `reparse` to backfill.

## Live deployment notes (this instance)

- Served at `http://hc.bam` via Caddy → `127.0.0.1:8099` (the old
  `homeconnect.bam` is kept as a Caddy alias until the paired comma's
  `continue.sh` is repointed at `hc.bam`, then it can be dropped).
- The real comma (dongle `296b3ca364aef806`, ES256 key) is cut over; SSH is
  `comma@<device-ip>` with `~/.ssh/bazzite_ed25519`; its `/data/continue.sh`
  exports `API_HOST/ATHENA_HOST/MAPS_HOST` (Konik backup at `continue.sh.konik`).
- Onboarding for additional/less-technical users: the `onboard.sh` one-liner +
  one-click **Claim**. `onboard.sh` also installs homeconnect's **device-scoped**
  ed25519 key (NOT a GitHub key) into `/tmp/authorized_keys` via `continue.sh`,
  `from=`-restricted to the tailnet/LAN — so a server compromise only exposes SSH
  to the paired comma(s). This is the SSH foothold `devsync` (and, later, device
  settings) rides on. We still avoid a *GitHub-wide* key / interactive SSH client
  in the browser — the scoped key is the deliberate, narrow exception.
- GPUs here: `renderD128` = Intel HD 530 (iGPU, fastest VAAPI ~2.5s/segment),
  `renderD129` = AMD RX 550 (~13s, slower — entry-level encoder). `HC_VAAPI_DEVICE`
  default is the AMD node; switch in Settings if desired.
- **Sync = SSH pull** (`devsync`): two triggers, both cheap. (1) `devsync::trigger`
  fires when the device's athena socket connects (wifi/tailnet-primary, so it drops
  on drive-away and reconnects at home → instant pull). (2) `spawn` runs every
  `HC_SYNC_INTERVAL_SECS` (default 60) over devices that are **`online = 1`** (the
  flag athena maintains from 10s pings) — so a short interval never fires a 10s SSH
  timeout at a device that's away; an idle up-to-date pass is one `find` + diff.
  Set the interval to `0` for connect-trigger only. Pulls qlog+qcamera; full-res on
  demand ("Pull full-res" in the Drive view, or `POST /v1/devices/{d}/sync?full=true&route=<ts>`).
  Automatic sync is **runtime-configurable** at Settings → Automatic drive sync:
  on/off (`devsync::is_enabled`/`set_enabled`, `settings` key `sync_enabled`) and
  loop interval (`devsync::get_interval`/`set_interval`, key `sync_interval`, `0` =
  loop off), both seeded from `HC_SYNC_ENABLED`/`HC_SYNC_INTERVAL_SECS`. The loop
  re-reads both each cycle (no restart needed); both triggers self-gate on the
  toggle; the manual `POST /sync` endpoint ignores it. **Which data types** sync by
  default is also runtime (`devsync::get_sync_types`/`set_sync_types`, key
  `sync_types`, seeded from `HC_SYNC_FULLRES`; `qlog` is always pulled). Per drive,
  the Drive view has **Sync** (default types for that route) + **Pull full-res**
  (`?full=true` → `devsync::all_types()`). **Per-route override**: `routes.sync_types`
  (NULL = inherit the global default) lets a drive sync a different set; `scan`
  resolves types per route, so a drive trimmed in Manage data isn't re-pulled —
  **deleting data sets the override** (effective minus deleted) so it stays gone.
  Edit it in Manage data → "Auto-sync for this drive" (`GET/POST /v1/route/{fullname}/sync`). The device's `continue.sh` still exports
  `API_HOST` etc. for athena/registration — only the *uploader* is bypassed. An
  in-flight guard in `ConnectionManager` keeps the two triggers from overlapping.
  **Pull order**: the queue (`sync_queue.rs`) isn't FIFO; it hands out work by a
  `Policy` set from Settings → Sync order (`devsync::get_priority`/`set_priority`,
  keys `sync_priority` = ranked comma list of every type incl. `qlog`, and
  `sync_by_drive`). By type (default `qlog,qcamera,rlog,fcamera,ecamera,dcamera`):
  every file of the first type, newest drive first, before any of the next.
  By drive: finish the newest drive, type rank within it. Route names
  (`{counter:08x}--…`) sort chronologically, so `Reverse(ts)` = newest. Changing
  it reorders what's already queued; workers kick the movie sweep when a
  camera type's last queued file lands, not only when the queue drains.
  **On-the-road profile** (for live sync over a phone hotspot): `scan` prefixes
  its `find` with `HC_METERED=` (the device's `NetworkMetered` param, which
  hardwared writes from `deviceState.networkMetered`; NetworkManager only guesses
  it, from the Android hotspot DHCP hint) and `HC_SSID=` (`iwgetid -r`), so
  detection costs no extra round trip. With `sync_road` on, `is_road` is true
  when metered, when the SSID is empty (the device's own modem, or no answer),
  when it's in `sync_hotspot_networks`, or when `sync_home_networks` is non-empty
  and the SSID isn't in it (both JSON arrays; SSIDs may hold commas). So with no
  home list, every Wi-Fi but a listed hotspot syncs normally. Then the default types are `sync_road_types` (empty = qlog only) and
  each per-route override is intersected with them; a forced pull (`Pull
  full-res`) is unaffected. The tailnet address can't tell home from away (it's
  the same IP). `networks_seen()` (in-memory, since start) feeds the Settings
  panel via `/v1/admin/sync`. Data per minute of driving: qlog 0.55 MB, rlog
  15.7 MB, qcamera 2.7 MB, each `.hevc` 37.5 MB. The stock uploader still runs and
  sends qlogs (plus qcamera when the network isn't metered) to comma.
- **Device settings** (`device_params`): Settings → Device reads/writes a curated
  allowlist of openpilot params (`RecordFront`, `ExperimentalMode`,
  `LongitudinalPersonality`, …) over SSH — athena has no `setParam`. Params are
  0600 files in `/data/params/d`; writes use openpilot's atomic temp-file +
  `flock`'d rename. Only allowlisted keys with valid values are writable
  (`is_writable`); read-only `Info` keys (DongleId, GitBranch) are display-only.
  **`SshEnabled` is deliberately `Info` (read-only):** it start/stops the whole
  sshd service on the device (via `/usr/comma/set_ssh.sh` + an immediate
  `ssh-param-watcher.path` unit; ssh.service is disabled-at-boot), and SSH is the
  channel homeconnect uses — turning it off would lock homeconnect out with no
  remote way back. Toggle SSH on the device screen, not here.
  Specs are `Bool`/`Int`(min,max,step)/`Enum`(options)/`Info`, grouped, mirroring
  sunnypilot's `selfdrive/ui/sunnypilot/layouts/settings/`. **Caveat:** some
  sunnypilot sliders store a `value_map`'d value, not the slider index — model
  those as `Enum`s of the exact valid values (e.g. MaxTimeOffroad, OnroadScreenOffTimer).
  Add a setting = one `Spec` in `device_params::SPECS` (use `b`/`e`/`int_`/`info`).
  **Conditionals:** wrap a spec in `dep(spec, "ControllingKey", &["enabling","values"])`
  to mark it active only when another param has an enabling value (mirrors
  sunnypilot's grey-outs, e.g. the brightness *delay* needs brightness ≠ Auto, the
  blinker sub-options need `BlinkerPauseLateralControl`); the UI dims/disables it.
  Car-capability gates (e.g. `has_longitudinal_control`) aren't params, so those
  aren't modeled. **Cache model:** the Device page reads/writes a local cache
  (`device_params` table, migration 0005) so it's instant and editable offline.
  An edit sets the cached value `pending=1`; `flush` writes pending values to the
  device over SSH (right after the edit if online, else on next connect via
  `on_connect`), and `refresh` reads actuals back without clobbering pending. The
  athena connect handler calls `device_params::on_connect` (flush + refresh).
- **Device delete + auto-prune** (reclaim the comma's storage over the same SSH
  channel). Manual: Manage data → **Delete from device** removes the selected
  types' files for that drive off `/data/media/0/realdata/<ts>--<seg>/` (the
  device must be online; `devsync::delete_on_device` builds single-quoted,
  `safe_component`-validated paths and `rm -f`s them, counting what existed).
  `POST /v1/route/{fullname}/delete` now takes `target: "server" | "device" |
  "both"` (default `server`; server delete is unchanged). Auto: Settings →
  Automatic drive sync → **Reclaim device storage** toggle
  (`devsync::is_autoprune_enabled`/`set_autoprune`, key `device_autoprune`, seeded
  from `HC_DEVICE_AUTOPRUNE`, default off) — `process_item` deletes a file's device
  copy right after it's pulled + stored, gated on `blobs.exists` so it **never**
  deletes anything we don't already hold (files not in the synced type set stay on
  the device). Caveat: don't expect auto-prune to reclaim the 14 GB of hevc unless
  full-res is in the synced set; by default only qlog+qcamera are pulled (and thus
  prunable).
- **EV telemetry is decoded from the rlog** (`parse::extract_ev`). The fields are
  undecoded bus-1 CAN found by the 2026-11-26 comma4 research
  (`/side_hustle/comma4/docs/regen-telemetry.md`), with provisional scales: pack
  power `0x250:20` s16le ×4 W, current `0x2fa:8` s16le ×0.1 A, voltage `0x235:13`
  u16le ×0.1 V, state of charge `0x25a:12` u16le & 0x7fff (raw; the mapping to the
  dash % is unresolved), motor force `0xda:12` s16le ×3.85 N at the wheels.
  Positive = discharge. **Gated on the `carParams` fingerprint** (`EV_FINGERPRINTS`,
  IONIQ 5 only) since other cars reuse those addresses for other things. Energy
  integrates power sample-and-hold, skipping gaps over 1 s; distance comes from
  `carState.vEgo`, so mi/kWh only covers segments with an rlog. On the 124-mile
  `00000201` drive it gives 3.31 mi/kWh against the dash's 3.3–3.5. Peaks reach
  ±120 kW, close to the 131 kW an s16 holds at 4 W per count, so hard launches
  may clip if the field is really wider. Not in the qlog (only ~3 CAN frames a
  minute). An rlog ingested before its qlog writes `ev.json` but has no segment row
  yet; `parse_and_store` re-applies the totals from `ev.json`. `0x4D8`
  (`CLUSTER_INFO`) is *not* the state of charge. Backfill: `reparse-rlog`; check
  one file: `ev-inspect <path>`.
- **Following distance comes from `radarState.leadOne`**, which is in the qlog at
  4 Hz, so a plain `reparse` backfills it. On the IONIQ 5 the lead is the vision
  model's (`radar = false`), not a radar track. `status = false` with all-zero
  fields means no lead (empty road). A lead older than 1 s is dropped, and the
  stats only count at or above 8 m/s and for gaps up to 3 s (`FOLLOW_MAX_GAP_S`;
  a car further up the road isn't being followed, and including it pushed the
  openpilot mean to ~2.5 s against its ~1.45 s setting), because the time headway (distance ÷ own
  speed) blows up in stop-and-go. Check a qlog's message mix with
  `qlog-inspect <path>`. `Live`
  view (WebRTC + remote control) is intentionally out of scope for security.

## Project page on Buddy

This project has an interactive web page, `buddy_index.html` in the project folder,
served through the Buddy agent harness at **http://buddy.bam** (under this room's space
and name; the top page lists every room). The whole project folder is served there, so
the page's relative links are plain project paths. It is the easiest way for the owner
to view content: when they want to read, look at or download something — a document,
report, table or summary — link it from `buddy_index.html` by its path in the project
(`docs/spec.pdf`); nothing needs copying. Rooms on this project share the page, so add
your own section or page and link it rather than rewriting what others added. Scripts
run; the shared look is `/_buddy/page.css` and `/_buddy/page.js`. Design:
`/services/buddy/docs/pages.md`.

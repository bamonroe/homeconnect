# homeconnect

A self-hosted, **home-first** server for [comma.ai](https://comma.ai) devices —
a from-scratch alternative to comma connect for people running a handful of
devices on their own hardware, not a fleet.

It speaks the comma device protocol exactly (so your comma works with zero app
changes — just repoint it), but everything behind that is redesigned for a home:
a **single Rust binary + SQLite + files on disk**, local logins, and no fleet
plumbing. It **does less** (no GitHub OAuth, no Postgres/Redis/object store) and
**more** (in-browser playback of the **driver and full-res cameras** via on-the-fly
transcoding, plus log **retention**) than the fleet-oriented stacks.

## Features

- **Drop-in device support** — implements comma's contract (`pilotauth`, athena
  websocket, `upload_url`, `connectincoming`, …). Point the device at this server
  and it registers and stays online.
- **Drive sync over SSH (pull, not push)** — openpilot's uploader can't actually
  be repointed at a self-hosted server (its `API_HOST` env var never reaches the
  forkserver-spawned uploader process), so homeconnect **pulls** instead: it SSHes
  to the device over a **bespoke, tailnet/LAN-restricted key** (installed by
  `onboard.sh`, not a GitHub key) and fetches new segments. The pull fires when the
  device's athena websocket connects (e.g. drives home and rejoins wifi), and a
  light 60s loop re-checks any device that's **currently online** (reachability is
  free — athena already tracks it — so the loop never probes a device that's driven
  away). `qlog`+`qcamera` sync automatically; full-res is pulled on demand per drive.
- **Sync order** — with a backlog, pull type by type (all the driving logs first,
  then the road video, … full-res last; newest drive first within each) or drive
  by drive. Reorder the types in Settings → Automatic drive sync; it applies to
  what's already queued.
- **On-the-road sync profile** — put the device on a phone's hotspot and drives
  sync live, without video going over mobile data. With the profile on, a listed
  hotspot, the device's own SIM (no Wi-Fi), or a metered connection syncs only a
  small set (by default just the driving log; the raw log is optional at about
  1 GB per hour of driving). Every other Wi-Fi syncs normally, unless you list
  home networks, which makes everything else count as on the road. Skipped files
  stay on the device and sync on the next normal Wi-Fi. Settings →
  Automatic drive sync shows which network the device is on and which profile
  applies. Segments still being recorded are never pulled.
- **Drive browsing** — trips parsed from `qlog`s into routes/segments with GPS
  path, mileage, engage/disengage events, and thumbnail sprites.
- **In-browser playback** — qcamera HLS plus **on-demand HEVC→H.264 transcoding**
  so the **road, wide, and driver** full-res cameras all play in a normal browser
  (cached after first view). Optional **GPU acceleration** (VAAPI) with a
  CPU fallback, and a runtime **device selector** (CPU / any detected GPU).
- **Telemetry HUD + model overlay** — a HUD synced to playback shows **speed, gear,
  turn signals, brake, openpilot engagement and the lead car's distance and time
  gap** — distinguishing **sunnypilot MADS
  lateral (steering) vs longitudinal (cruise)** assist. A calibrated **model overlay**
  draws openpilot's path / lanes / lead *on* the road video, plus a **top-down**
  bird's-eye view, both from `modelV2`.
- **Trip stats & autonomy** — per-drive and all-time **Stats** page: autonomy %,
  disengagements, avg/max speed, drive time, device health, following distance
  (time gap to the car ahead, openpilot vs you, share under 1 s), and an
  all-drives map colored by autonomy.
- **Map + movable panes** — MapLibre route path with a marker that tracks playback;
  the video / map / timeline / top-down / events panes are **draggable, resizable
  tiles** (layout saved); 0.5×–8× playback speed and an audio **volume boost**.
- **Split audio** — the qcamera mic track is extracted to a separate file and
  played in sync over the (silent) full-res/driver cameras, without re-muxing.
- **Stitched movies** — once a drive is fully synced, each camera's one-minute
  segments are concatenated and encoded in the background into a single seekable
  MP4 with the audio muxed in. The Drive view plays that directly (native seek +
  sound, no HLS or sync tricks) when it's ready, and it's offered as a clean
  "watchable" download alongside the raw backup.
- **Export a clip** — in the Drive view a Clip control cuts a time range
  (`mm:ss`–`mm:ss`, up to 10 minutes) out of the selected camera's stitched movie
  and downloads it as a standalone MP4, re-encoded so the cut is frame-accurate
  (`GET /v1/route/{fullname}/clip?cam=&start=&end=`; needs that camera's movie).
- **Manage data** — per drive, download selected file types as a (stored) zip, or
  delete them off the server **and/or off the comma device** (over SSH) to reclaim
  the device's storage. Auto-prune (Settings) can delete each device copy right
  after it's safely pulled here — it only ever removes files the server already holds.
- **Device settings** — read and change a curated, safe allowlist of openpilot
  params (record driver cam / mic, experimental mode, following distance, …) and
  **switch the sunnypilot driving model**, from the browser over SSH — a start on
  replacing sunnylink.
- **Local accounts** — username/password (Argon2), server-issued JWTs. No OAuth.
- **Retention** — per data type (each camera, qlog, rlog): auto-prune by age /
  per-device count / size, plus a total-storage cap that only removes videos.
  Drives and their stats are never deleted, and logs are kept forever by default.
- **Ignore rules** — a reversible filter (OR of AND-conditions on a drive's miles /
  minutes) to hide trivial/junk drives from the list and Stats; nothing is deleted.
- **Easy onboarding** — a served `onboard.sh` repoints a device in one command;
  unpaired devices are then claimed with a click.
- **Device backups** — the comma's sunnypilot settings, driving model and
  homeconnect setup are backed up automatically; restore them after an update, or
  onto a reflashed comma with one onboarding command
  ([docs/upgrade-reflash.md](docs/upgrade-reflash.md)).

## Architecture

```
            ┌──────────────────────── homeconnect (one binary) ───────────────────────┐
 comma ──►  │ axum HTTP/WS  ·  SQLite (WAL, sqlx)  ·  filesystem blob store            │
 browser ►  │ workers: athena keepalive · SSH drive-sync · qlog parser · movie encoder · retention │
            │ serves the built Svelte SPA at /                                          │
            └───────────────────────────────────────────────────────────────────────────┘
```

- **One process, one origin.** The binary serves the API, the device endpoints,
  the media, *and* the SPA — no CORS, no second service.
- **SQLite** via `sqlx` (runtime queries; migrations embedded in the binary).
- **Filesystem blob store** under the data dir — replaces an object store entirely.
- **Cereal/capnp** qlog parsing (schemas vendored under `vendor/cereal`).
- **ffmpeg** (CLI) for HEVC→H.264 transcoding and audio extraction (VAAPI or CPU).
- **Svelte + Vite** SPA (`web/`), MapLibre for maps, hls.js for video.

Stack: axum 0.8, tokio, sqlx 0.9 (SQLite), jsonwebtoken 10, argon2, capnp 0.26,
zstd/bzip2, image, zip; Svelte 5 + Vite + MapLibre + hls.js.

## Quick start

Requires Docker (with Compose). The production image bundles the release binary,
the built SPA, and ffmpeg.

```sh
# 1. Set a secret (any random base64). Kept out of git and the image.
echo "HC_JWT_SECRET=$(head -c 32 /dev/urandom | base64)" >  .env
echo "HC_PUBLIC_URL=http://hc.bam"                         >> .env   # how device+browser reach you

# 2. Build and run (data persists in the mounted volume).
docker compose build
docker compose up -d

# 3. Create your first (admin) user.
docker compose run --rm app create-user <username> <password> [email]
```

Edit the volume path in `docker-compose.yml` (`/data/storage/homeconnect:/data`)
to wherever you want SQLite + blobs to live, and put a reverse proxy
(e.g. Caddy) in front mapping your hostname to `127.0.0.1:8099`. Then open
`HC_PUBLIC_URL` and log in.

### Onboard a device

In the SPA, **+ Add device** shows a one-liner to run on the comma (or over SSH):

```sh
ssh comma@<device-ip> 'curl -fsSL http://hc.bam/onboard.sh | bash -s -- --reboot'
```

`onboard.sh` repoints openpilot at this server (patching `/data/continue.sh`,
which survives openpilot updates), installs homeconnect's tailnet/LAN-restricted
SSH key for drive sync, and clears the cached dongle so it re-registers. After it
reboots and registers, **Claim** it in the UI. (A device-signed pairing token via
`pilotpair` is also supported.) Drives then sync automatically over SSH, or via
**Sync now** in the UI.

To also put the device on your tailnet, pass `--tailscale <authkey>` (and, if you
self-host, set `HC_TAILNET_LOGIN_SERVER` so the script targets your coordination
server). It downloads the tailscale client, registers once with the key, and brings
the tunnel up on every boot:

```sh
ssh comma@<device-ip> 'curl -fsSL http://hc.bam/onboard.sh | bash -s -- --tailscale <authkey> --reboot'
```

The authkey is only used to register; it is never stored on the device or baked
into the (publicly served) script.

After a **reflash**, `--restore <code>` (from Device → Backups → After a reflash…)
puts a backup back instead: the comma rejoins the tailnet as the same node, and
its settings and driving model are restored once it reconnects. See
[docs/upgrade-reflash.md](docs/upgrade-reflash.md).

## Configuration

All via env (`.env` for secrets):

| Var | Default | Meaning |
|---|---|---|
| `HC_BIND` | `0.0.0.0:8099` | listen address |
| `HC_DATA_DIR` | `./data` | SQLite + blobs + transcode cache |
| `HC_PUBLIC_URL` | `http://localhost:8099` | base URL baked into media/upload/onboard URLs |
| `HC_JWT_SECRET` | dev placeholder | **set this** — base64 HMAC secret for user JWTs |
| `HC_WEB_DIR` | `./web/dist` | built SPA directory |
| `HC_VAAPI_DEVICE` | (unset → CPU) | default DRM render node for GPU transcoding, e.g. `/dev/dri/renderD128` |
| `HC_RETAIN_DAYS` | `30` | initial video age limit in days (0 = unlimited); logs unaffected |
| `HC_RETAIN_DRIVES` | `30` | initial video limit, drives per device (0 = unlimited) |
| `HC_RETAIN_GB` | `100` | total storage GB; above it the oldest videos go (0 = unlimited) |
| `HC_SYNC_ENABLED` | `true` | default for the runtime sync toggle (Settings → Automatic drive sync) |
| `HC_SYNC_INTERVAL_SECS` | `60` | default for the runtime interval (Settings); `0` = connect-trigger only |
| `HC_SYNC_FULLRES` | `false` | seeds the default synced data types (on → all cameras + rlog; off → Road only). Editable at Settings → Automatic drive sync |
| `HC_DEVICE_AUTOPRUNE` | `false` | seeds the runtime "delete device copy after a safe pull" toggle (Settings → Automatic drive sync → Reclaim device storage). Only deletes files already stored here |
| `HC_MOVIE_ENABLED` | `true` | seeds the runtime movie-encoding on/off toggle (Settings → Movie encoding) |
| `HC_MOVIE_INTERVAL_SECS` | `120` | seeds the runtime interval the encoder sweeps for newly-complete drives (Settings → Movie encoding) |

Retention and the transcode device are overridable at runtime from the admin
**Settings** page (the env values are just defaults).

### GPU transcoding (optional)

To offload full-res/driver transcoding to a GPU via VAAPI, give the container the
DRM devices and the host `render` group, then point `HC_VAAPI_DEVICE` at a render
node (see `docker-compose.yml`):

```yaml
    devices: [ "/dev/dri:/dev/dri" ]
    group_add: [ "989" ]   # host 'render' group gid (check: getent group render)
```

The image ships both the Mesa (AMD) and Intel VAAPI drivers; the **Settings →
Transcoding device** dropdown lists every detected GPU plus CPU, and any GPU
failure falls back to CPU per-transcode. Note that a low-end discrete card can be
*slower* than a modern iGPU's fixed-function encoder — pick by measuring.

## Roadmap / ideas

More can be mined from the qlog data we already collect. Rough priority:

**Quick wins (data already in hand)**
- [x] Trip stats + **autonomy %** — per-drive + all-time **Stats** page, autonomy, disengagements/100 mi, avg/max speed, drive time.
- [x] **Hard-event highlights** — hard braking/acceleration flagged (speed derivative), counted per drive + marked on the timeline graph.
- [x] Speed/accel **graph along the scrubber** — speed over the drive with engaged shading, hard-event marks, click-to-seek.

**Higher value, moderate effort (verify the message is in the qlog first)**
- [x] **Disengagement reasons** — each disengage tagged by the driver input at the transition (gas / brake / steering override, or manual). (Richer `onroadEvents` reasons still possible.)
- [x] **Driver attention** — distracted intervals marked on the timeline graph and a HUD "distracted" chip, from `driverMonitoringState` (face detection / distraction / awareness).
- [x] **Lead car / following distance** — the lead car from `radarState` (in the qlog at 4 Hz): a HUD "lead 32 m · 1.8 s" chip, a following-gap strip under the drive graph, and per-drive + all-time mean gap and share under 1 s, split openpilot vs driver. Counted above 18 mph with the car ahead within 3 s.
- [x] **Device health** — peak temp, free space, memory per drive (`DeviceState`), on the drive stats strip.

**All-drives map** — [x] every drive's GPS path on one map, colored by autonomy (Stats page).

**Flashy / bigger projects**
- [x] **Top-down model view** — `modelV2` path / lane lines / road edges / lead in a bird's-eye canvas synced to playback (parsed from the rlog → `model.json`).
- [x] openpilot-style **overlay on the road camera** — the same data drawn *on* the video, via a one-time per-camera calibration (pinhole + equidistant-fisheye intrinsics, saved and reused for every drive).
- [x] **All-drives heatmap** — every trip's GPS on one map (Stats page).

**EV telemetry (now feasible)**
- [x] **Battery energy and regen** per drive: kWh used, kWh recovered by regen, and mi/kWh on the Drive stats strip and the Stats page, plus a battery-power trace (discharge vs regen) in the drive graph. Decoded from bus-1 CAN in the **rlog** that the openpilot DBC doesn't define, using the comma4 research's provisional scales; on a 124-mile drive it matches the dash's 3.3–3.5 mi/kWh. IONIQ 5 only for now.
- [ ] State of charge %, pack voltage/current and motor force in the UI (already in `ev.json`; the SoC-to-dash-% mapping is unresolved), and a friction-braking estimate.

**Storage**
- [x] **Per-type retention** — each video type and each log has its own age / count / size limits (Settings → Retention policy). Pruning removes only that type; the drive's logs, telemetry and DB rows stay, and logs default to forever.

**Intentionally out of scope**
- Live view / remote control (WebRTC + steering/throttle) — security blast radius.

## Development

See [CLAUDE.md](./CLAUDE.md) for the full developer guide (build/test workflow,
module layout, the device contract, and gotchas). In short: build/test happen in
a toolchain container because the host needs capnp/ffmpeg/node —

```sh
docker compose -f docker-compose.dev.yml up -d
docker compose -f docker-compose.dev.yml exec app cargo test
docker compose -f docker-compose.dev.yml exec --workdir /work/web app npm run build
```

## Attribution & license

homeconnect is released under the [MIT License](./LICENSE).

The Cap'n Proto schemas under `vendor/cereal/` are from
[commaai/cereal](https://github.com/commaai/cereal) and retain their original
(MIT) license.

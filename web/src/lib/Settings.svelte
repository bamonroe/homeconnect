<script>
  import { api } from './api.js';
  import { TYPE_LABELS } from './format.js';

  let cfg = $state(null);
  let error = $state('');
  let msg = $state('');
  let busy = $state(false);
  let tc = $state(null); // { current, devices: [{value,label,encodes}] }
  let sync = $state(null); // { enabled, interval_secs, types:[], all_types:[] }
  let encode = $state(null); // { enabled, interval_secs }
  let subs = $state(null); // { enabled, whisper_url, reachable, transcribed }
  let denoise = $state(null); // { enabled, denoise_url, reachable }
  let ignoreRules = $state([]); // [{ conditions: [{field, op, value}] }]
  let ignoreMsg = $state('');

  async function load() {
    error = '';
    try {
      // Fetch concurrently — one round trip instead of several sequential ones.
      const [c, t, s, e, ir, sb, dn] = await Promise.all([
        api.retention(), api.transcode(), api.syncSettings(), api.encodingSettings(), api.ignoreRules(),
        api.subsSettings(), api.denoiseSettings(),
      ]);
      cfg = c; tc = t; sync = s; homeText = (s.home_networks || []).join('\n'); hotText = (s.hotspot_networks || []).join('\n'); encode = e; ignoreRules = ir.rules || []; subs = sb; denoise = dn;
    } catch (e) {
      error = e.message;
    }
  }

  async function toggleSync(e) {
    const on = e.currentTarget.checked;
    busy = true; error = ''; msg = '';
    try {
      await api.setSync({ enabled: on });
      sync.enabled = on;
      msg = on ? 'Automatic sync turned on.' : 'Automatic sync turned off.';
    } catch (err) {
      error = err.message;
      e.currentTarget.checked = !on; // revert on failure
    } finally {
      busy = false;
    }
  }

  async function toggleAutoprune(e) {
    const on = e.currentTarget.checked;
    busy = true; error = ''; msg = '';
    try {
      await api.setSync({ autoprune: on });
      sync.autoprune = on;
      msg = on ? 'Device copies will be deleted after sync.' : 'Device copies will be kept.';
    } catch (err) {
      error = err.message;
      e.currentTarget.checked = !on; // revert on failure
    } finally {
      busy = false;
    }
  }

  function onType(t, e) {
    sync.types = e.currentTarget.checked
      ? [...sync.types, t]
      : sync.types.filter((x) => x !== t);
  }

  async function saveTypes() {
    busy = true; error = ''; msg = '';
    try {
      const r = await api.setSync({ types: sync.types });
      sync.types = r.types;
      msg = 'Default sync data saved.';
    } catch (err) {
      error = err.message;
    } finally {
      busy = false;
    }
  }

  // Pull order: move a type up/down (saved at once, and applied to what's queued).
  function moveType(i, d) {
    const order = [...sync.priority];
    const j = i + d;
    if (j < 0 || j >= order.length) return;
    [order[i], order[j]] = [order[j], order[i]];
    patchSync({ priority: order }, 'Sync order saved.');
  }
  const setByDrive = (on) =>
    patchSync({ by_drive: on }, on ? 'Syncing drive by drive.' : 'Syncing type by type.');

  // On-the-road profile: a smaller set of files over a phone hotspot.
  let homeText = $state('');
  let hotText = $state('');

  async function patchSync(patch, okMsg) {
    busy = true; error = ''; msg = '';
    try {
      const r = await api.setSync(patch);
      sync = r;
      homeText = (r.home_networks || []).join('\n');
      hotText = (r.hotspot_networks || []).join('\n');
      msg = okMsg;
      return true;
    } catch (err) {
      error = err.message;
      return false;
    } finally {
      busy = false;
    }
  }

  async function toggleRoad(e) {
    const on = e.currentTarget.checked;
    if (!(await patchSync({ road_enabled: on }, on ? 'On-the-road profile on.' : 'On-the-road profile off.'))) {
      e.currentTarget.checked = !on;
    }
  }

  function onRoadType(t, e) {
    sync.road_types = e.currentTarget.checked
      ? [...sync.road_types, t]
      : sync.road_types.filter((x) => x !== t);
  }

  const saveRoadTypes = () => patchSync({ road_types: sync.road_types }, 'On-the-road data saved.');

  const lines = (t) => t.split('\n').map((x) => x.trim()).filter(Boolean);
  const saveNets = () =>
    patchSync({ home_networks: lines(homeText), hotspot_networks: lines(hotText) }, 'Networks saved.');

  function addHotspot(ssid) {
    const list = lines(hotText);
    if (!list.includes(ssid)) list.push(ssid);
    hotText = list.join('\n');
    saveNets();
  }

  function ago(secs) {
    const d = Math.max(0, Math.round(Date.now() / 1000 - secs));
    if (d < 90) return `${d} s ago`;
    if (d < 5400) return `${Math.round(d / 60)} min ago`;
    return `${Math.round(d / 3600)} h ago`;
  }

  async function saveInterval() {
    busy = true; error = ''; msg = '';
    try {
      const r = await api.setSync({ interval_secs: Math.max(0, Number(sync.interval_secs) || 0) });
      sync.interval_secs = r.interval_secs;
      msg = r.interval_secs === 0
        ? 'Periodic check off — sync now only runs when the device connects.'
        : `Periodic check set to every ${r.interval_secs}s.`;
    } catch (err) {
      error = err.message;
    } finally {
      busy = false;
    }
  }

  async function toggleEncoding(e) {
    const on = e.currentTarget.checked;
    busy = true; error = ''; msg = '';
    try {
      await api.setEncoding({ enabled: on });
      encode.enabled = on;
      msg = on ? 'Movie encoding turned on.' : 'Movie encoding turned off.';
    } catch (err) {
      error = err.message;
      e.currentTarget.checked = !on; // revert on failure
    } finally {
      busy = false;
    }
  }

  async function saveEncodeInterval() {
    busy = true; error = ''; msg = '';
    try {
      const r = await api.setEncoding({ interval_secs: Math.max(0, Number(encode.interval_secs) || 0) });
      encode.interval_secs = r.interval_secs;
      msg = `Encoder checks for new movies every ${r.interval_secs}s.`;
    } catch (err) {
      error = err.message;
    } finally {
      busy = false;
    }
  }

  const SCALE_LABELS = { native: 'Full (1344×760)', '854': '854×480', '640': '640×360' };
  async function saveEncodeQuality() {
    busy = true; error = ''; msg = '';
    try {
      const r = await api.setEncoding({
        scale: encode.scale, crf: Math.max(16, Math.min(35, Number(encode.crf) || 23)), preset: encode.preset,
      });
      encode = { ...encode, ...r };
      msg = 'Encode settings saved. Use “Re-encode all” to apply them to existing movies.';
    } catch (err) {
      error = err.message;
    } finally {
      busy = false;
    }
  }
  function addRule() { ignoreRules = [...ignoreRules, { conditions: [{ field: 'minutes', op: 'lt', value: 1 }] }]; }
  function removeRule(ri) { ignoreRules = ignoreRules.filter((_, i) => i !== ri); }
  function addCond(ri) { ignoreRules[ri].conditions = [...ignoreRules[ri].conditions, { field: 'miles', op: 'lt', value: 0.2 }]; ignoreRules = [...ignoreRules]; }
  function removeCond(ri, ci) { ignoreRules[ri].conditions = ignoreRules[ri].conditions.filter((_, i) => i !== ci); ignoreRules = [...ignoreRules]; }
  async function saveIgnore() {
    busy = true; error = ''; msg = ''; ignoreMsg = '';
    try {
      // drop empty rules; coerce values to numbers
      const rules = ignoreRules
        .map((r) => ({ conditions: r.conditions.map((c) => ({ field: c.field, op: c.op, value: Number(c.value) || 0 })) }))
        .filter((r) => r.conditions.length);
      const res = await api.setIgnoreRules(rules);
      ignoreRules = res.rules || [];
      ignoreMsg = 'Ignore rules saved.';
    } catch (e) {
      ignoreMsg = e.message;
    } finally {
      busy = false;
    }
  }

  async function toggleSubs(e) {
    const on = e.currentTarget.checked;
    busy = true; error = ''; msg = '';
    try {
      subs = await api.setSubsSettings({ enabled: on });
      msg = on ? 'Subtitle transcription turned on.' : 'Subtitle transcription turned off.';
    } catch (err) {
      error = err.message;
      e.currentTarget.checked = !on;
    } finally {
      busy = false;
    }
  }

  async function toggleDenoise(e) {
    const on = e.currentTarget.checked;
    busy = true; error = ''; msg = '';
    try {
      denoise = await api.setDenoiseSettings({ enabled: on });
      msg = on
        ? 'Noise reduction turned on — re-encode a movie to hear it.'
        : 'Noise reduction turned off.';
    } catch (err) {
      error = err.message;
      e.currentTarget.checked = !on;
    } finally {
      busy = false;
    }
  }

  async function saveDenoiseUrl() {
    busy = true; error = ''; msg = '';
    try {
      // '' means "no limit" — send an explicit null so the server clears it.
      const raw = String(denoise.atten_db ?? '').trim();
      denoise = await api.setDenoiseSettings({
        denoise_url: denoise.denoise_url,
        atten_db: raw === '' ? null : Number(raw),
      });
      msg = denoise.reachable ? 'Denoise server saved and reachable.' : 'Saved, but the denoise server did not answer.';
    } catch (err) {
      error = err.message;
    } finally {
      busy = false;
    }
  }

  async function saveWhisperUrl() {
    busy = true; error = ''; msg = '';
    try {
      subs = await api.setSubsSettings({ whisper_url: subs.whisper_url });
      msg = subs.reachable ? 'Whisper server saved and reachable.' : 'Saved, but the whisper server did not answer.';
    } catch (err) {
      error = err.message;
    } finally {
      busy = false;
    }
  }

  async function rebuildSubs() {
    if (!confirm('Re-transcribe every drive? Existing transcripts are regenerated in the background (deleted ones stay deleted).')) return;
    busy = true; error = ''; msg = '';
    try {
      const r = await api.rebuildSubs();
      msg = `Re-transcribing ${r.cleared} drive${r.cleared === 1 ? '' : 's'}.`;
    } catch (err) {
      error = err.message;
    } finally {
      busy = false;
    }
  }

  async function reencodeAll() {
    if (!confirm('Re-encode every movie with the current settings? Existing movies are rebuilt in the background (deleted ones stay deleted).')) return;
    busy = true; error = ''; msg = '';
    try {
      const r = await api.reencodeMovies();
      msg = `Re-encoding ${r.cleared} movie${r.cleared === 1 ? '' : 's'} — watch the Encoding badge.`;
    } catch (err) {
      error = err.message;
    } finally {
      busy = false;
    }
  }

  async function saveTranscode() {
    busy = true; error = ''; msg = '';
    try {
      await api.setTranscode(tc.current);
      msg = 'Transcode device saved.';
    } catch (e) {
      error = e.message;
    } finally {
      busy = false;
    }
  }

  // Retention: data types in display order (logs last).
  const RET_TYPES = ['qcamera', 'fcamera', 'dcamera', 'ecamera', 'qlog', 'rlog'];
  const gb = (b) => (b / 1e9).toFixed(b >= 1e9 ? 1 : 2);

  async function save() {
    busy = true; error = ''; msg = '';
    try {
      const types = {};
      for (const t of RET_TYPES) {
        const l = cfg.types[t];
        types[t] = { days: Number(l.days), max_drives: Number(l.max_drives), max_gb: Number(l.max_gb) };
      }
      await api.setRetention({ max_gb: Number(cfg.max_gb), types });
      msg = 'Saved.';
      await load();
    } catch (e) {
      error = e.message;
    } finally {
      busy = false;
    }
  }

  async function runNow() {
    busy = true; error = ''; msg = '';
    try {
      const r = await api.runRetention();
      msg = r.pruned
        ? `Cleanup ran — ${r.pruned} item(s) from ${r.drives} drive(s), ${gb(r.freed_bytes)} GB freed.`
        : 'Cleanup ran — nothing to remove.';
      await load();
    } catch (e) {
      error = e.message;
    } finally {
      busy = false;
    }
  }

  $effect(() => { load(); });
</script>

<div class="page">
  <div class="bar">
    <h2>Settings</h2>
  </div>

  {#if error}<p class="error">{error}</p>{/if}
  {#if msg}<p class="ok">{msg}</p>{/if}

  {#if !cfg}
    <p class="muted">Loading…</p>
  {:else}
    <div class="card">
      <h3>Storage</h3>
      <div class="stat">
        <span>{cfg.storage_gb.toFixed(2)} GB used</span>
        <span class="muted">· {cfg.route_count} drives stored</span>
      </div>
    </div>

    {#if sync}
      <div class="card">
        <h3>Automatic drive sync</h3>
        <p class="muted small">
          Pull new drives off the device over SSH automatically (when it connects, and every
          minute while it's online). Turn off to stop automatic pulls — you can still use
          <strong>Sync now</strong> and <strong>Pull full-res</strong> on demand.
        </p>
        <label class="toggle">
          <input type="checkbox" checked={sync.enabled} disabled={busy} onchange={toggleSync} />
          <span>{sync.enabled ? 'On' : 'Off'}</span>
        </label>
        <label>Re-check online device every (seconds) — 0 = only when it connects
          <input type="number" min="0" step="10" bind:value={sync.interval_secs} disabled={busy} />
        </label>
        <div class="actions">
          <button disabled={busy} onclick={saveInterval}>Save interval</button>
        </div>

        <h4>Data synced by default</h4>
        <p class="muted small">
          Which files automatic sync pulls. The driving log (telemetry, map, events) is always
          synced; the cameras and raw log are large — leave the full-res ones off to save space
          and pull them per drive on demand.
        </p>
        <div class="checks">
          {#each sync.all_types as t}
            <label class="toggle">
              <input type="checkbox" checked={sync.types.includes(t)} disabled={busy}
                onchange={(e) => onType(t, e)} />
              <span>{TYPE_LABELS[t] ?? t}</span>
            </label>
          {/each}
        </div>
        <div class="actions">
          <button disabled={busy} onclick={saveTypes}>Save default data</button>
        </div>

        <h4>Sync order</h4>
        <p class="muted small">
          Which files are pulled first when there's a backlog. Changes apply straight away,
          including to what's already queued.
        </p>
        <label class="toggle">
          <input type="radio" name="sync-order" checked={!sync.by_drive} disabled={busy}
            onchange={() => setByDrive(false)} />
          <span>Type by type — all of the first type, across every drive, before the next (newest drive first)</span>
        </label>
        <label class="toggle">
          <input type="radio" name="sync-order" checked={sync.by_drive} disabled={busy}
            onchange={() => setByDrive(true)} />
          <span>Drive by drive — finish the newest drive before starting the next, in this type order</span>
        </label>
        <ol class="order">
          {#each sync.priority as t, i}
            <li>
              <span>{TYPE_LABELS[t] ?? t}</span>
              <button class="mini" disabled={busy || i === 0} onclick={() => moveType(i, -1)} aria-label="Move {t} up">↑</button>
              <button class="mini" disabled={busy || i === sync.priority.length - 1} onclick={() => moveType(i, 1)} aria-label="Move {t} down">↓</button>
            </li>
          {/each}
        </ol>
        <p class="muted small">Only types that are being synced are pulled; the rest of the list just sets their place.</p>

        <h4>On the road (phone hotspot)</h4>
        <p class="muted small">
          Sync only a small set of files while the device is on mobile data, so live syncing
          over a phone's hotspot doesn't pull video over it. That's when it's on a hotspot
          listed below, on its own SIM (no Wi-Fi), or on a connection the device reports as
          metered. Every other Wi-Fi gets the default data above. Skipped files stay on the
          device and sync on the next normal Wi-Fi. <strong>Pull full-res</strong> still
          pulls everything when you ask for it.
        </p>
        <label class="toggle">
          <input type="checkbox" checked={sync.road_enabled} disabled={busy} onchange={toggleRoad} />
          <span>{sync.road_enabled ? 'Use the on-the-road profile when away' : 'Off — every network syncs the default data'}</span>
        </label>
        {#each Object.entries(sync.networks || {}) as [dongle, n]}
          <p class="small netnow">
            Device {dongle.slice(0, 6)}… is on
            {#if n.ssid}Wi-Fi <strong>{n.ssid}</strong>{:else}no Wi-Fi{/if}{n.metered ? ' (metered)' : ''}
            — <strong>{n.road ? 'on-the-road' : 'home'}</strong> profile, checked {ago(n.at)}.
            {#if n.ssid && !sync.hotspot_networks.includes(n.ssid)}
              <button class="link" disabled={busy} onclick={() => addHotspot(n.ssid)}>Mark “{n.ssid}” as a hotspot</button>
            {/if}
          </p>
        {/each}
        {#if sync.road_enabled}
          <p class="muted small">On the road, also sync (the driving log always syncs; the raw log is about 1 GB per hour of driving):</p>
          <div class="checks">
            {#each sync.all_types as t}
              <label class="toggle">
                <input type="checkbox" checked={sync.road_types.includes(t)} disabled={busy}
                  onchange={(e) => onRoadType(t, e)} />
                <span>{TYPE_LABELS[t] ?? t}</span>
              </label>
            {/each}
          </div>
          <div class="actions">
            <button disabled={busy} onclick={saveRoadTypes}>Save on-the-road data</button>
          </div>
          <label>Hotspot networks, one per line — always on-the-road
            <textarea rows="2" bind:value={hotText} disabled={busy} placeholder="e.g. My phone"></textarea>
          </label>
          <label>Home networks, one per line — optional and stricter: if any are listed, every
            other Wi-Fi counts as on-the-road too
            <textarea rows="2" bind:value={homeText} disabled={busy} placeholder="Leave empty to trust every other Wi-Fi"></textarea>
          </label>
          <div class="actions">
            <button disabled={busy} onclick={saveNets}>Save networks</button>
          </div>
        {/if}

        <h4>Reclaim device storage</h4>
        <p class="muted small">
          After a file is safely pulled and stored here, delete the device's copy to free its
          storage. Only ever deletes files this server already holds — never anything unsynced.
        </p>
        <label class="toggle">
          <input type="checkbox" checked={sync.autoprune} disabled={busy} onchange={toggleAutoprune} />
          <span>{sync.autoprune ? 'Auto-delete device copies after sync' : 'Keep device copies (device rotates its own storage)'}</span>
        </label>
      </div>
    {/if}

    {#if encode}
      <div class="card">
        <h3>Movie encoding</h3>
        <p class="muted small">
          Stitch each fully-synced drive's segments into one watchable MP4 (with audio) in the
          background. Turn off to pause all encoding; the builder checks for new drives on the
          interval below. Runs independently of drive sync.
        </p>
        <label class="toggle">
          <input type="checkbox" checked={encode.enabled} disabled={busy} onchange={toggleEncoding} />
          <span>{encode.enabled ? 'On' : 'Off'}</span>
        </label>
        <label>Check for new drives to encode every (seconds)
          <input type="number" min="30" step="10" bind:value={encode.interval_secs} disabled={busy} />
        </label>
        <div class="actions">
          <button disabled={busy} onclick={saveEncodeInterval}>Save interval</button>
        </div>

        <h4>Encode quality</h4>
        <p class="muted small">
          How the full-res cameras are encoded (the Road movie is a fast stream copy, unaffected).
          Lower quality number = better &amp; bigger; full-res road footage is ~12 MB/min at 23.
        </p>
        <label>Resolution
          <select bind:value={encode.scale} disabled={busy}>
            {#each encode.scale_options ?? ['native'] as s}
              <option value={s}>{SCALE_LABELS[s] ?? s}</option>
            {/each}
          </select>
        </label>
        <label>Quality (CRF, 16–35; lower = better)
          <input type="number" min="16" max="35" step="1" bind:value={encode.crf} disabled={busy} />
        </label>
        <label>CPU preset
          <select bind:value={encode.preset} disabled={busy}>
            {#each encode.preset_options ?? ['veryfast'] as p}
              <option value={p}>{p}</option>
            {/each}
          </select>
        </label>
        <div class="actions">
          <button disabled={busy} onclick={saveEncodeQuality}>Save quality</button>
          <button class="ghost" disabled={busy} onclick={reencodeAll}>Re-encode all movies</button>
        </div>
      </div>
    {/if}

    {#if denoise}
      <div class="card">
        <h3>Noise reduction</h3>
        <p class="muted small">
          Clean up a drive's audio before it's muxed into the movie — the microphone is mostly
          road, wind and fan noise. Applies when a movie is encoded, so existing movies keep the
          audio they were built with; use <b>Re-encode all movies</b> above to redo them.
        </p>
        <label class="toggle">
          <input type="checkbox" checked={denoise.enabled} disabled={busy} onchange={toggleDenoise} />
          <span>{denoise.enabled ? 'On' : 'Off'}</span>
        </label>
        <label>Denoise server URL
          <input type="text" bind:value={denoise.denoise_url} disabled={busy} placeholder="http://127.0.0.1:8573" />
        </label>
        <p class="muted small">
          {denoise.reachable ? '✓ Reachable.' : '✕ Not answering — check the URL and that the container is up.'}
        </p>
        <label>Strength (attenuation limit, dB)
          <input type="number" min="0" max="100" step="1" bind:value={denoise.atten_db}
                 disabled={busy} placeholder="full" />
        </label>
        <p class="muted small">
          The most noise the model is allowed to subtract. Blank = full strength, which can
          scrub the speech along with the road noise; a lower number is gentler and keeps more
          of the original. Try 12–20 dB if voices sound hollow or over-processed.
        </p>
        <div class="actions">
          <button disabled={busy} onclick={saveDenoiseUrl}>Save server</button>
        </div>
      </div>
    {/if}

    {#if subs}
      <div class="card">
        <h3>Subtitles</h3>
        <p class="muted small">
          Transcribe each fully-synced drive's audio with a whisper server and attach it to the
          drive's video as a subtitle track (the <b>CC</b> button in the Drive view). Only drives
          whose audio covers the whole drive are transcribed, so the cue times line up with the
          movie. Most drives are silent — that just means no cues.
        </p>
        <label class="toggle">
          <input type="checkbox" checked={subs.enabled} disabled={busy} onchange={toggleSubs} />
          <span>{subs.enabled ? 'On' : 'Off'}</span>
        </label>
        <label>Whisper server URL
          <input type="text" bind:value={subs.whisper_url} disabled={busy} placeholder="http://127.0.0.1:8571" />
        </label>
        <p class="muted small">
          {subs.reachable ? '✓ Reachable.' : '✕ Not answering — check the URL and that the container is up.'}
          {subs.transcribed} drive{subs.transcribed === 1 ? '' : 's'} transcribed so far.
        </p>
        <div class="actions">
          <button disabled={busy} onclick={saveWhisperUrl}>Save server</button>
          <button class="ghost" disabled={busy} onclick={rebuildSubs}>Re-transcribe all</button>
        </div>
      </div>
    {/if}

    <div class="card">
      <h3>Ignore rules</h3>
      <p class="muted small">
        Hide trivial drives from the Drives list and the Stats totals. A drive is ignored if it
        matches <b>any</b> rule, and a rule matches when <b>all</b> of its conditions are true.
        Nothing is deleted — clearing the rules brings every drive back.
      </p>
      {#each ignoreRules as rule, ri}
        {#if ri > 0}<div class="oror">OR</div>{/if}
        <div class="rule">
          {#each rule.conditions as c, ci}
            {#if ci > 0}<span class="andlbl">and</span>{/if}
            <span class="cond">
              <select bind:value={c.field} disabled={busy}>
                <option value="miles">miles</option>
                <option value="minutes">minutes</option>
              </select>
              <select bind:value={c.op} disabled={busy}>
                <option value="lt">&lt;</option>
                <option value="le">≤</option>
                <option value="gt">&gt;</option>
                <option value="ge">≥</option>
              </select>
              <input type="number" step="0.1" min="0" bind:value={c.value} disabled={busy} />
              <button class="x" title="Remove condition" onclick={() => removeCond(ri, ci)}>✕</button>
            </span>
          {/each}
          <button class="ghost xs" disabled={busy} onclick={() => addCond(ri)}>+ and</button>
          <button class="ghost xs" disabled={busy} onclick={() => removeRule(ri)}>remove rule</button>
        </div>
      {/each}
      <div class="actions">
        <button class="ghost" disabled={busy} onclick={addRule}>+ Add rule</button>
        <button disabled={busy} onclick={saveIgnore}>Save rules</button>
        {#if ignoreMsg}<span class="muted small">{ignoreMsg}</span>{/if}
      </div>
    </div>

    {#if tc}
      <div class="card">
        <h3>Transcoding device</h3>
        <p class="muted small">
          Which device decodes/encodes the full-res &amp; driver cameras. A capable GPU is faster
          and frees the CPU when the server is busy; CPU always works as a fallback.
        </p>
        <label>Device
          <select bind:value={tc.current}>
            {#each tc.devices as d}
              <option value={d.value} disabled={!d.encodes}>
                {d.label}{d.encodes ? '' : ' — no H.264 encode'}
              </option>
            {/each}
          </select>
        </label>
        <div class="actions">
          <button disabled={busy} onclick={saveTranscode}>Save device</button>
        </div>
      </div>
    {/if}

    <div class="card">
      <h3>Retention policy</h3>
      <p class="muted small">
        Each data type is pruned on its own; a drive and its stats, map and
        timeline are never deleted. 0 = keep forever. Logs are small and worth
        keeping.
      </p>
      <table class="ret">
        <thead>
          <tr><th>Type</th><th>Stored</th><th>Days</th><th>Drives</th><th>GB</th></tr>
        </thead>
        <tbody>
          {#each RET_TYPES as t}
            <tr>
              <td>{TYPE_LABELS[t] || t}</td>
              <td class="num">{gb(cfg.type_bytes?.[t] || 0)} GB</td>
              <td><input type="number" min="0" bind:value={cfg.types[t].days} aria-label="{t} days" /></td>
              <td><input type="number" min="0" bind:value={cfg.types[t].max_drives} aria-label="{t} max drives" /></td>
              <td><input type="number" min="0" step="0.1" bind:value={cfg.types[t].max_gb} aria-label="{t} max GB" /></td>
            </tr>
          {/each}
        </tbody>
      </table>
      <p class="muted small">
        Days: keep it on drives newer than this. Drives: keep it on the newest N
        drives per device. GB: oldest drives lose it first above this size.
        Removing a camera also removes its movie.
      </p>
      <label>Max total storage (GB)<input type="number" min="0" step="0.1" bind:value={cfg.max_gb} /></label>
      <p class="muted small">Above this, the oldest drives lose their videos. Logs are never removed by this cap.</p>
      <div class="actions">
        <button disabled={busy} onclick={save}>Save</button>
        <button class="ghost" disabled={busy} onclick={runNow}>Run cleanup now</button>
      </div>
    </div>
  {/if}
</div>

<style>
  .page { padding: 18px; max-width: 560px; margin: 0 auto; }
  .bar { display: flex; align-items: center; gap: 14px; margin-bottom: 16px; }
  h2 { margin: 0; }
  h3 { margin: 0 0 10px; font-size: 14px; }
  h4 { margin: 16px 0 6px; font-size: 13px; }
  .checks { display: flex; flex-direction: column; gap: 8px; margin-bottom: 12px; }
  .card { background: var(--panel); border: 1px solid var(--border); border-radius: 10px; padding: 16px; margin-bottom: 14px; }
  label { display: flex; flex-direction: column; gap: 6px; font-size: 13px; color: var(--muted); margin-bottom: 12px; }
  label.toggle { flex-direction: row; align-items: center; gap: 10px; margin-bottom: 0; font-size: 14px; color: var(--text); }
  label.toggle input { width: 18px; height: 18px; }
  .actions { display: flex; gap: 10px; margin-top: 6px; align-items: center; flex-wrap: wrap; }
  .rule { display: flex; flex-wrap: wrap; align-items: center; gap: 8px; padding: 8px; background: var(--panel-2); border: 1px solid var(--border); border-radius: 8px; }
  .oror { font-size: 11px; font-weight: 700; color: var(--muted); margin: 6px 0 6px 4px; }
  .andlbl { font-size: 12px; color: var(--muted); }
  .cond { display: inline-flex; align-items: center; gap: 4px; }
  .cond select, .cond input { width: auto; }
  .cond input[type="number"] { width: 72px; }
  .cond .x { background: none; border: none; color: var(--muted); cursor: pointer; padding: 0 2px; font-size: 12px; }
  .cond .x:hover { color: #f85149; }
  .xs { padding: 3px 9px; font-size: 12px; }
  table.ret { width: 100%; border-collapse: collapse; font-size: 13px; margin-bottom: 8px; }
  table.ret th { text-align: left; color: var(--muted); font-weight: 500; padding: 4px 6px; border-bottom: 1px solid var(--border); }
  table.ret td { padding: 4px 6px; border-bottom: 1px solid var(--border); }
  table.ret td.num { color: var(--muted); white-space: nowrap; }
  table.ret input { width: 64px; }
  .stat { font-size: 16px; }
  .small { font-size: 12px; }
  .ok { color: #3fb950; }
  .netnow { margin: 10px 0 4px; }
  ol.order { margin: 8px 0; padding-left: 22px; max-width: 360px; }
  ol.order li { margin: 3px 0; }
  ol.order li span { display: inline-block; min-width: 190px; }
  button.mini { padding: 0 8px; font-size: 13px; line-height: 1.6; }
  button.link { background: none; border: none; padding: 0; color: var(--accent, #58a6ff); cursor: pointer; font-size: 12px; text-decoration: underline; }
  textarea { font: inherit; font-size: 13px; background: var(--panel-2); color: var(--text); border: 1px solid var(--border); border-radius: 6px; padding: 6px 8px; resize: vertical; }
</style>

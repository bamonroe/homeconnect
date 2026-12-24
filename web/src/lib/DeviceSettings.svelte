<script>
  import { api } from './api.js';
  import DeviceBackups from './DeviceBackups.svelte';

  let devices = $state([]);
  let dev = $state(null); // selected dongle
  let dp = $state(null); // { online, specs, values, pending }
  let loading = $state(true);
  let error = $state('');

  async function loadDevices() {
    loading = true; error = '';
    try {
      devices = await api.devices();
      if (devices.length && !dev) dev = devices[0].dongle_id;
      if (dev) await loadParams();
    } catch (e) {
      error = e.message;
    } finally {
      loading = false;
    }
  }

  async function loadParams() {
    dp = await api.deviceParams(dev);
    loadModel();
    loadUpdate();
    loadPatches();
  }

  // Driving-model selection (sunnypilot). Read live over SSH, so it needs the
  // device online; switching downloads on the device + applies after a reboot.
  let model = $state(null); // { online, model: { current, available, downloading } }
  let modelSel = $state('');
  let modelBusy = $state(false);
  let modelMsg = $state('');
  let modelErr = $state(''); // the live read failed (usually a slow connection)
  let modelLoading = $state(false);
  let modelFolders = $derived.by(() => {
    const av = model?.model?.available ?? [];
    const map = new Map();
    for (const b of av) {
      const f = b.folder || '';
      if (!map.has(f)) map.set(f, []);
      map.get(f).push(b);
    }
    return [...map.entries()].map(([name, bundles]) => ({ name, bundles }));
  });
  async function loadModel() {
    modelSel = ''; modelMsg = ''; modelErr = ''; modelLoading = true;
    try { model = await api.deviceModel(dev); }
    catch (e) { model = null; modelErr = e.message; }
    finally { modelLoading = false; }
  }
  async function switchModel() {
    if (modelSel === '') return;
    const idx = Number(modelSel);
    const name = model.model.available.find((b) => b.index === idx)?.name ?? `#${idx}`;
    if (!confirm(`Switch the driving model to:\n\n${name}\n\nIt downloads on the device in the background and takes effect after a reboot. A cross-generation switch may need a calibration reset. Continue?`)) return;
    modelBusy = true; modelMsg = '';
    try {
      await api.setDeviceModel(dev, idx);
      modelMsg = 'Switch queued — the device is downloading it. Reboot to apply.';
      setTimeout(loadModel, 1500);
    } catch (e) { modelMsg = e.message; } finally { modelBusy = false; }
  }
  async function useDefaultModel() {
    if (!confirm('Revert to the built-in default driving model?\n\nTakes effect after a reboot.')) return;
    modelBusy = true; modelMsg = '';
    try {
      await api.setDeviceModel(dev, -1);
      modelMsg = 'Reverted to the default model. Reboot to apply.';
      setTimeout(loadModel, 1500);
    } catch (e) { modelMsg = e.message; } finally { modelBusy = false; }
  }

  // Software updates. Read live over SSH; every action is refused by the server
  // unless the car is off, and the UI hides them in that case too.
  let upd = $state(null); // { online, update: {...} }
  let updBusy = $state(false);
  let updMsg = $state('');
  let branchSel = $state('');
  async function loadUpdate() {
    updMsg = '';
    try { upd = await api.deviceUpdate(dev); } catch { upd = null; }
    branchSel = upd?.update?.target_branch || upd?.update?.branch || '';
  }
  async function updateAction(body, msg, confirmText) {
    if (confirmText && !confirm(confirmText)) return;
    updBusy = true; updMsg = '';
    try {
      await api.deviceUpdateAction(dev, body);
      updMsg = msg;
      setTimeout(loadUpdate, 2000);
    } catch (e) { updMsg = e.message; } finally { updBusy = false; }
  }

  // homeconnect's code patches on the device. A software update wipes them, so
  // the server re-checks on every connect; re-applying is always a manual step.
  let patches = $state(null); // { online, patches: [...] }
  let patchBusy = $state(false);
  let patchMsg = $state('');
  async function loadPatches() {
    try { patches = await api.devicePatches(dev); } catch { patches = null; }
  }
  async function patchAction(p, action) {
    const verb = action === 'apply' ? 'Apply' : 'Remove';
    if (!confirm(`${verb} "${p.title}" on the comma?\n\nThis changes its software and reboots it. Make sure the car is off and nobody is about to drive it.`)) return;
    patchBusy = true; patchMsg = '';
    try {
      const r = await api.devicePatchAction(dev, { name: p.name, action });
      patches = { ...patches, patches: r.patches };
      patchMsg = `${action === 'apply' ? 'Applied' : 'Removed'}. The comma is rebooting so it takes effect.`;
    } catch (e) { patchMsg = e.message; } finally { patchBusy = false; }
  }
  const patchLabel = {
    applied: 'applied',
    not_applied: 'not applied',
    conflict: 'no longer fits this software version — needs updating in homeconnect',
    unknown: 'not checked yet',
  };

  async function pickDevice(d) {
    dev = d; error = '';
    try { await loadParams(); } catch (e) { error = e.message; }
  }

  let syncTimer;
  // Edits update the cache instantly and queue a write; the device gets it now
  // (if online) or on its next connect. So the UI flips immediately.
  async function setParam(key, value) {
    const prev = dp.values[key];
    error = '';
    dp.values[key] = value;
    if (!dp.pending.includes(key)) dp.pending = [...dp.pending, key];
    dp = { ...dp };
    try {
      const r = await api.setDeviceParam(dev, key, value);
      // When online, re-pull shortly after to clear the "pending" dots once the
      // background flush to the device has landed.
      if (r.online) {
        clearTimeout(syncTimer);
        syncTimer = setTimeout(async () => {
          try { dp = await api.deviceParams(dev); } catch {}
        }, 2000);
      }
    } catch (e) {
      error = e.message;
      dp.values[key] = prev; // revert on rejection (e.g. invalid value)
      dp.pending = dp.pending.filter((k) => k !== key);
      dp = { ...dp };
    }
  }

  let pendingCount = $derived(dp ? dp.pending.length : 0);

  let groups = $derived(dp ? [...new Set(dp.specs.map((s) => s.group))] : []);

  // A conditional setting is active only when its controlling param has an
  // enabling value (matches how sunnypilot greys these out).
  let openHelp = $state({});
  function toggleHelp(e, key) {
    e.preventDefault();
    e.stopPropagation();
    openHelp[key] = !openHelp[key];
    openHelp = { ...openHelp };
  }

  function active(s) {
    if (!s.depends_on) return true;
    // Unset params read as '' — treat as '0' (off/default) for the condition.
    const cur = dp.values[s.depends_on.key] || '0';
    return s.depends_on.values.includes(cur);
  }

  // Keep the online dot honest while the page sits open — a reboot started from
  // the Software section below changes it within ~40s.
  async function refreshDeviceDots() {
    try { devices = await api.devices(); } catch {}
  }

  $effect(() => {
    loadDevices();
    const t = setInterval(refreshDeviceDots, 15000);
    return () => clearInterval(t);
  });
</script>

<div class="page">
  <div class="bar">
    <h2>Device settings</h2>
    {#if devices.length > 1}
      <div class="devices">
        {#each devices as d}
          <button class="ghost" class:active={d.dongle_id === dev} onclick={() => pickDevice(d.dongle_id)}>
            {d.alias || d.dongle_id}
            <span class="dot" class:on={d.online}></span>
          </button>
        {/each}
      </div>
    {/if}
  </div>

  {#if error}<p class="error">{error}</p>{/if}

  {#if loading}
    <p class="muted">Loading…</p>
  {:else if !devices.length}
    <p class="muted">No devices yet. Add and claim a device first.</p>
  {:else if dp}
    <p class="muted small">
      Changes save instantly and apply to the device when it's online{dp.online ? '' : ' — it’s offline now'}.
      Most settings take effect on the next ignition.
    </p>
    {#if pendingCount > 0}
      <p class="pending-banner small">
        {pendingCount} change{pendingCount === 1 ? '' : 's'} pending —
        {dp.online ? 'applying to the device…' : 'will apply when it reconnects.'}
      </p>
    {/if}

    {#if upd}
      <div class="card">
        <h3>Software</h3>
        {#if !upd.online}
          <p class="muted small">Connect the device to check for software updates.</p>
        {:else}
          {@const u = upd.update}
          <p class="muted small">
            Current: <b>{u.current || u.branch || 'unknown'}</b>
            {#if u.commit_date}· {u.commit_date}{/if}
            {#if u.state && u.state !== 'idle'}· <span class="dl">{u.state}</span>{/if}
          </p>
          {#if !u.offroad}
            <p class="warn small">
              The car is on. Updates can only be checked, downloaded, or installed while it’s off.
            </p>
          {:else}
            {#if u.updates_disabled}
              <p class="warn small">
                Automatic updates are turned off on the device, so the updater isn’t running.
                Turn it on, then reboot (the updater only reads that setting at startup)
                before checking for updates.
              </p>
            {:else if !u.updater_running}
              <p class="warn small">The updater isn’t running on the device right now.</p>
            {/if}
            <div class="modelrow">
              <button disabled={updBusy} onclick={() => updateAction({ action: 'check' }, 'Checking for updates on the device…')}>
                Check
              </button>
              <button disabled={updBusy || !u.fetch_available}
                      onclick={() => updateAction({ action: 'download' }, 'Downloading in the background on the device.')}>
                Download
              </button>
              <button disabled={updBusy || !u.update_ready}
                      onclick={() => updateAction({ action: 'install' }, 'Rebooting the device to install.',
                        `Install${u.new ? `:\n\n${u.new}\n\n` : ' the downloaded update? '}This reboots the device now. Make sure the car is off and nobody is about to drive it.`)}>
                Install &amp; reboot
              </button>
              <button class="ghost" disabled={updBusy}
                      onclick={() => updateAction({ action: 'updates', enabled: u.updates_disabled },
                        `Automatic updates ${u.updates_disabled ? 'enabled' : 'disabled'} — reboot to apply.`)}>
                {u.updates_disabled ? 'Enable' : 'Disable'} automatic updates
              </button>
              <button class="ghost" disabled={updBusy}
                      onclick={() => updateAction({ action: 'reboot' }, 'Rebooting the device — it’ll be back in a minute or two.',
                        'Reboot the device now?\n\nMake sure the car is off and nobody is about to drive it.')}>
                Reboot
              </button>
            </div>
            {#if u.update_ready}
              <p class="ok small">Downloaded and staged: <b>{u.new}</b> — install to reboot into it.</p>
            {:else if u.fetch_available}
              <p class="muted small">An update is available to download.</p>
            {:else if u.last_checked}
              <p class="muted small">Up to date — last checked {u.last_checked}.</p>
            {/if}
            {#if u.branches.length}
              <div class="modelrow">
                <select bind:value={branchSel} disabled={updBusy}>
                  {#each u.branches as b}<option value={b}>{b}</option>{/each}
                </select>
                <button disabled={updBusy || !branchSel || branchSel === u.target_branch}
                        onclick={() => updateAction({ action: 'branch', branch: branchSel }, 'Target branch set — checking for that version.',
                          `Switch the device to branch "${branchSel}"?\n\nIt downloads in the background; you then install and reboot. Switching branches changes the driving software.`)}>
                  Set branch
                </button>
              </div>
              <p class="muted small">
                Target branch: <b>{u.target_branch || u.branch}</b>
                {#if u.branch && u.target_branch && u.branch !== u.target_branch}· running <b>{u.branch}</b>{/if}
              </p>
            {/if}
          {/if}
          {#if u.last_error}<p class="error small">Last update error: {u.last_error}</p>{/if}
          {#if updMsg}<p class="ok small">{updMsg}</p>{/if}
        {/if}
      </div>
    {/if}

    {#if patches?.patches?.length}
      <div class="card">
        <h3>Device patches</h3>
        <p class="muted small">
          Small changes homeconnect makes to the comma's own software. A software update removes
          them; homeconnect checks each time the comma connects.
        </p>
        {#each patches.patches as p}
          <div class="patch">
            <p><b>{p.title}</b> ·
              <span class={p.state === 'applied' ? 'ok' : 'warn'}>{patchLabel[p.state] || p.state}</span>
              {#if p.checked_at}<span class="muted small"> · checked {new Date(p.checked_at).toLocaleString()}{p.git_commit ? ` on ${p.git_commit}` : ''}</span>{/if}
            </p>
            <p class="muted small">{p.description}</p>
            {#if patches.online}
              <div class="modelrow">
                {#if p.state === 'not_applied'}
                  <button disabled={patchBusy} onclick={() => patchAction(p, 'apply')}>Apply &amp; reboot</button>
                {:else if p.state === 'applied'}
                  <button class="ghost" disabled={patchBusy} onclick={() => patchAction(p, 'revert')}>Remove &amp; reboot</button>
                {/if}
              </div>
            {:else}
              <p class="muted small">Connect the device to apply or remove it.</p>
            {/if}
          </div>
        {/each}
        {#if patchMsg}<p class="ok small">{patchMsg}</p>{/if}
      </div>
    {/if}

    {#if model}
      <div class="card">
        <h3>Driving model</h3>
        {#if !model.online}
          <p class="muted small">Connect the device to view or change the driving model.</p>
        {:else}
          <p class="muted small">
            Current: <b>{model.model.current ? model.model.current.name : 'Default model'}</b>
            {#if model.model.downloading != null}· <span class="dl">downloading a new model…</span>{/if}
          </p>
          <div class="modelrow">
            <select bind:value={modelSel} disabled={modelBusy}>
              <option value="">Select a model…</option>
              {#each modelFolders as f}
                {#if f.name}
                  <optgroup label={f.name}>
                    {#each f.bundles as b}<option value={b.index}>{b.name}</option>{/each}
                  </optgroup>
                {:else}
                  {#each f.bundles as b}<option value={b.index}>{b.name}</option>{/each}
                {/if}
              {/each}
            </select>
            <button disabled={modelBusy || modelSel === ''} onclick={switchModel}>Switch</button>
            <button class="ghost" disabled={modelBusy} onclick={useDefaultModel}>Use default</button>
          </div>
          <p class="muted small">
            Switching downloads on the device in the background and applies after a reboot;
            a cross-generation change may need a calibration reset.
          </p>
          {#if modelMsg}<p class="ok small">{modelMsg}</p>{/if}
        {/if}
      </div>
    {/if}

    {#if !model && (modelLoading || modelErr)}
      <div class="card">
        <h3>Driving model</h3>
        {#if modelLoading}
          <p class="muted small">Reading the models from the device…</p>
        {:else}
          <p class="muted small">Couldn't read the models from the device. Its connection may be slow. ({modelErr})</p>
          <button onclick={loadModel}>Retry</button>
        {/if}
      </div>
    {/if}

    <DeviceBackups dongle={dev} />

    {#each groups as g}
      <div class="card">
        <h3>{g}</h3>
        {#each dp.specs.filter((s) => s.group === g) as s}
          {@const on = active(s)}
          {@const lbl = `${s.label}`}
          <div class="item">
            {#if s.kind === 'info'}
              <div class="drow">
                <span class="lbl">{lbl}{#if s.help}<button class="help" type="button" onclick={(e) => toggleHelp(e, s.key)}>?</button>{/if}{#if dp.pending.includes(s.key)}<span class="pend" title="Pending — not yet sent to the device"></span>{/if}</span>
                <span class="muted">{dp.values[s.key] || '—'}</span>
              </div>
            {:else if s.kind === 'bool'}
              <label class="drow" class:dim={!on}>
                <span class="lbl">{lbl}{#if s.help}<button class="help" type="button" onclick={(e) => toggleHelp(e, s.key)}>?</button>{/if}{#if dp.pending.includes(s.key)}<span class="pend" title="Pending — not yet sent to the device"></span>{/if}</span>
                <input type="checkbox" checked={dp.values[s.key] === '1'} disabled={!on}
                  onchange={(e) => setParam(s.key, e.currentTarget.checked ? '1' : '0')} />
              </label>
            {:else if s.kind === 'enum'}
              <label class="drow" class:dim={!on}>
                <span class="lbl">{lbl}{#if s.help}<button class="help" type="button" onclick={(e) => toggleHelp(e, s.key)}>?</button>{/if}{#if dp.pending.includes(s.key)}<span class="pend" title="Pending — not yet sent to the device"></span>{/if}</span>
                <select value={dp.values[s.key] ?? ''} disabled={!on}
                  onchange={(e) => setParam(s.key, e.currentTarget.value)}>
                  {#each s.options as o}<option value={o.value}>{o.label}</option>{/each}
                </select>
              </label>
            {:else if s.kind === 'int'}
              <label class="drow" class:dim={!on}>
                <span class="lbl">{lbl}{#if s.help}<button class="help" type="button" onclick={(e) => toggleHelp(e, s.key)}>?</button>{/if}{#if dp.pending.includes(s.key)}<span class="pend" title="Pending — not yet sent to the device"></span>{/if}</span>
                <span class="num">
                  <input type="number" min={s.min} max={s.max} step={s.step || 1}
                    value={dp.values[s.key] ?? ''} disabled={!on}
                    onchange={(e) => setParam(s.key, e.currentTarget.value)} />
                  {#if s.unit}<span class="muted small">{s.unit}</span>{/if}
                </span>
              </label>
            {/if}
            {#if openHelp[s.key] && s.help}<div class="help-text muted small">{s.help}</div>{/if}
          </div>
        {/each}
      </div>
    {/each}
  {/if}
</div>

<style>
  .page { padding: 18px; max-width: 560px; margin: 0 auto; }
  .bar { display: flex; align-items: center; gap: 14px; margin-bottom: 16px; flex-wrap: wrap; }
  h2 { margin: 0; }
  .devices { display: flex; gap: 8px; flex-wrap: wrap; }
  .devices .active { border-color: var(--accent); }
  .dot { display: inline-block; width: 8px; height: 8px; border-radius: 50%; background: #6e7681; margin-left: 6px; }
  .dot.on { background: #3fb950; }
  .card { background: var(--panel); border: 1px solid var(--border); border-radius: 10px; padding: 4px 16px; margin-bottom: 14px; }
  h3 { margin: 12px 0 4px; font-size: 13px; color: var(--muted); text-transform: uppercase; letter-spacing: 0.04em; }
  .small { font-size: 12px; }
  .ok { color: #3fb950; }
  .warn { color: #d29922; }
  .patch + .patch { border-top: 1px solid #30363d; margin-top: 8px; }
  .modelrow { display: flex; align-items: center; gap: 10px; flex-wrap: wrap; margin: 8px 0; }
  .modelrow select { flex: 1; min-width: 200px; }
  .dl { color: var(--accent); }
  .item { border-bottom: 1px solid var(--border); }
  .item:last-child { border-bottom: none; }
  .drow { display: flex; align-items: center; justify-content: space-between; gap: 14px; padding: 12px 0; font-size: 14px; }
  .drow input, .drow select { width: auto; flex: none; }
  .lbl { display: inline-flex; align-items: center; gap: 8px; }
  .dim { opacity: 0.4; }
  .pend { width: 7px; height: 7px; border-radius: 50%; background: #d29922; flex: none; }
  .pending-banner { color: #d29922; margin-top: -4px; }
  .help { width: 18px; height: 18px; border-radius: 50%; border: 1px solid var(--border); background: transparent;
    color: var(--muted); font-size: 11px; line-height: 1; cursor: pointer; flex: none; padding: 0; }
  .help:hover { color: var(--text); border-color: var(--accent); }
  .help-text { padding: 0 0 12px; max-width: 90%; line-height: 1.5; }
  .num { display: inline-flex; align-items: center; gap: 6px; }
  .num input { width: 80px; text-align: right; }
</style>

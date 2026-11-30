<script>
  import { api } from './api.js';

  let { dongle } = $props();

  let data = $state(null); // { online, backups, restore_code }
  let busy = $state(false);
  let msg = $state('');
  let err = $state('');
  let open = $state(null); // { id, kind: 'details' | 'restore' | 'reflash', ... }
  let reboot = $state(true);

  const REASONS = {
    auto: 'Automatic',
    manual: 'Manual',
    'pre-update': 'Before a software change',
    'pre-restore': 'Before a restore',
  };

  async function load() {
    try { data = await api.deviceBackups(dongle); } catch (e) { err = e.message; }
  }

  $effect(() => {
    dongle;
    data = null; open = null; msg = ''; err = '';
    load();
  });

  const when = (ms) => new Date(ms).toLocaleString([], { dateStyle: 'medium', timeStyle: 'short' });

  async function run(fn) {
    busy = true; msg = ''; err = '';
    try { await fn(); } catch (e) { err = e.message; } finally { busy = false; }
  }

  const backupNow = () => run(async () => {
    const r = await api.backupNow(dongle);
    msg = r.created ? 'Backed up.' : 'Nothing changed since the last backup — it’s still current.';
    await load();
  });

  const showDetails = (b) => run(async () => {
    if (open?.id === b.id && open.kind === 'details') { open = null; return; }
    open = { id: b.id, kind: 'details', detail: await api.deviceBackup(dongle, b.id) };
  });

  const showRestore = (b) => run(async () => {
    if (open?.id === b.id && open.kind === 'restore') { open = null; return; }
    open = { id: b.id, kind: 'restore', preview: await api.restoreBackup(dongle, b.id, { preview: true }) };
  });

  const doRestore = (b) => run(async () => {
    const r = await api.restoreBackup(dongle, b.id, { reboot });
    open = { id: b.id, kind: 'restored', report: r };
    await load();
  });

  const showReflash = (b) => run(async () => {
    if (open?.id === b.id && open.kind === 'reflash') { open = null; return; }
    open = { id: b.id, kind: 'reflash', code: await api.restoreCode(dongle, b.id) };
    await load();
  });

  const del = (b) => run(async () => {
    if (!confirm(`Delete the backup from ${when(b.created_at)}?`)) return;
    await api.deleteBackup(dongle, b.id);
    if (open?.id === b.id) open = null;
    await load();
  });

  let copied = $state(false);
  async function copy(text) {
    try { await navigator.clipboard.writeText(text); copied = true; setTimeout(() => (copied = false), 1500); } catch {}
  }

  let rc = $derived(data?.restore_code);
</script>

<div class="card">
  <h3>Backups</h3>
  <p class="muted small">
    Your sunnypilot settings, driving model and homeconnect setup (boot script, SSH key, tailscale),
    saved when the comma connects — only when something changed — and before software changes.
    Drives aren’t included; they’re already here.
  </p>
  <div class="row">
    <button disabled={busy || !data?.online} onclick={backupNow}>Back up now</button>
    {#if data && !data.online}<span class="muted small">Connect the device to back it up or restore.</span>{/if}
  </div>
  {#if msg}<p class="ok small">{msg}</p>{/if}
  {#if err}<p class="error small">{err}</p>{/if}

  {#if rc && !rc.applied_at && rc.expires_at > Date.now() && !rc.fetched_at}
    <p class="warn small">A reflash restore code is waiting to be used (until {when(rc.expires_at)}).</p>
  {:else if rc && rc.fetched_at && !rc.applied_at}
    <p class="warn small">Onboarding used the restore code — settings and model go back on when the comma reconnects.</p>
  {:else if rc?.applied_at && Date.now() - rc.applied_at < 3 * 86400e3}
    <p class="ok small">
      Restored after reflash on {when(rc.applied_at)}:
      {rc.report?.written?.length ?? 0} settings written{#if rc.report?.skipped?.length}, {rc.report.skipped.length} skipped{/if} · {rc.report?.model}
    </p>
  {/if}

  {#if data?.backups?.length === 0}
    <p class="muted small">No backups yet.</p>
  {/if}

  {#each data?.backups ?? [] as b, i}
    <div class="item">
      <div class="head">
        <div>
          <div>{when(b.created_at)} <span class="muted small">· {REASONS[b.reason] ?? b.reason}{#if i === 0}&nbsp;· latest{/if}</span></div>
          <div class="muted small">
            sunnypilot {b.version || '?'} · {b.branch || '?'} · {b.settings} settings · {b.model ?? 'default model'}
            {#if b.checked_at > b.created_at}· still current {when(b.checked_at)}{/if}
          </div>
        </div>
      </div>
      <div class="row">
        <button class="ghost" disabled={busy} onclick={() => showDetails(b)}>What’s in it</button>
        <button class="ghost" disabled={busy || !data.online} onclick={() => showRestore(b)}>Restore…</button>
        <button class="ghost" disabled={busy} onclick={() => showReflash(b)}>After a reflash…</button>
        <button class="ghost" disabled={busy} onclick={() => del(b)}>Delete</button>
      </div>

      {#if open?.id === b.id && open.kind === 'details'}
        {@const d = open.detail}
        <div class="panel small">
          <p class="muted">
            {#each Object.entries(d.meta) as [k, v]}{k}: <b>{v}</b>&nbsp; {/each}
          </p>
          <p>Model: <b>{d.model?.name ?? 'default model'}</b></p>
          <table><tbody>
            {#each Object.entries(d.settings) as [k, v]}<tr><td>{k}</td><td class="v">{v}</td></tr>{/each}
          </tbody></table>
          <p class="muted">Files:</p>
          {#each Object.entries(d.files) as [p, v]}
            <details><summary>{p}</summary><pre>{v}</pre></details>
          {/each}
        </div>
      {/if}

      {#if open?.id === b.id && open.kind === 'restore'}
        {@const p = open.preview}
        <div class="panel small">
          {#if !p.changes.length && p.model.now === p.model.backup}
            <p class="ok">The comma already matches this backup — nothing to restore.</p>
          {:else}
            <p>Restoring changes these on the comma ({p.unchanged} other settings already match):</p>
            <table>
              <thead><tr><th>Setting</th><th>Now</th><th>Backup</th></tr></thead>
              <tbody>
              {#each p.changes as c}<tr><td>{c.key}</td><td class="v">{c.now}</td><td class="v">{c.backup}</td></tr>{/each}
              {#if p.model.now !== p.model.backup}
                <tr><td>Driving model</td><td class="v">{p.model.now}</td><td class="v">{p.model.backup}</td></tr>
              {/if}
              </tbody>
            </table>
            {#if p.skipped.length}
              <p class="muted">Not restored (this version doesn’t have them): {p.skipped.map((s) => s.key).join(', ')}</p>
            {/if}
            <label class="chk"><input type="checkbox" bind:checked={reboot} /> Reboot the comma afterwards (most settings apply on restart; waits for a model download first)</label>
            <p class="muted">The car must be off. The current settings are backed up first, so this can be undone.</p>
            <button disabled={busy} onclick={() => doRestore(b)}>Restore</button>
          {/if}
        </div>
      {/if}

      {#if open?.id === b.id && open.kind === 'restored'}
        {@const r = open.report}
        <div class="panel small">
          <p class="ok">
            Restored {r.written.length} setting{r.written.length === 1 ? '' : 's'}{#if r.reset.length}, reset {r.reset.length} to default{/if}.
            Model: {r.model}.
            {#if r.reboot}The comma reboots when it’s done.{/if}
          </p>
          {#if r.failed.length}<p class="error">Failed: {r.failed.join(', ')}</p>{/if}
          {#if r.skipped.length}<p class="muted">Skipped: {r.skipped.map((s) => s.key).join(', ')}</p>{/if}
        </div>
      {/if}

      {#if open?.id === b.id && open.kind === 'reflash'}
        {@const c = open.code}
        <div class="panel small">
          <p>To put this backup on a freshly flashed comma:</p>
          <ol>
            <li>Install sunnypilot on the comma (install URL, or Settings → Software).</li>
            <li>On the comma: Settings → Developer → turn on <b>SSH</b> and add your GitHub username.</li>
            <li>SSH in from a computer on the same Wi-Fi (<code>ssh comma@&lt;comma's IP&gt;</code>) and run:</li>
          </ol>
          <pre class="cmd">{c.command}</pre>
          <div class="row">
            <button class="ghost" onclick={() => copy(c.command)}>{copied ? 'Copied' : 'Copy command'}</button>
            <span class="muted">Code works once, until {when(c.expires_at)}.</span>
          </div>
          <p class="muted">
            The comma rejoins tailscale as the same device and reboots. When it reconnects, homeconnect puts the
            settings and driving model back and reboots it once more. Recalibration happens by itself on the next drive.
          </p>
        </div>
      {/if}
    </div>
  {/each}
</div>

<style>
  .card { background: var(--panel); border: 1px solid var(--border); border-radius: 10px; padding: 4px 16px 12px; margin-bottom: 14px; }
  h3 { margin: 12px 0 4px; font-size: 13px; color: var(--muted); text-transform: uppercase; letter-spacing: 0.04em; }
  .small { font-size: 12px; }
  .ok { color: #3fb950; }
  .warn { color: #d29922; }
  .row { display: flex; align-items: center; gap: 8px; flex-wrap: wrap; margin: 8px 0; }
  .item { border-top: 1px solid var(--border); padding: 10px 0 2px; font-size: 14px; }
  .panel { background: var(--bg, rgba(0,0,0,0.15)); border: 1px solid var(--border); border-radius: 8px; padding: 8px 12px; margin: 6px 0 10px; }
  table { border-collapse: collapse; width: 100%; margin: 6px 0; }
  td, th { text-align: left; padding: 3px 6px; border-bottom: 1px solid var(--border); vertical-align: top; }
  td.v { font-family: ui-monospace, monospace; word-break: break-all; }
  pre { white-space: pre-wrap; word-break: break-all; font-size: 11px; margin: 4px 0; }
  pre.cmd { background: rgba(0,0,0,0.3); padding: 8px; border-radius: 6px; user-select: all; }
  .chk { display: flex; gap: 8px; align-items: flex-start; margin: 8px 0; }
  .chk input { width: auto; }
  ol { margin: 4px 0; padding-left: 20px; }
</style>

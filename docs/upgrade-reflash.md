# Upgrading, switching branches, or reflashing the comma

homeconnect keeps a **backup** of everything personal on the comma: the
sunnypilot settings (every key the running build marks `BACKUP`), the chosen
driving model, and homeconnect's own setup (`continue.sh`, the device SSH key,
tailscale's bring-up script and node identity). Drives aren't in it — they're
already on the server. Find backups under **Device → Backups**.

Backups are taken automatically when the comma connects (hourly at most, and only
stored when something changed), right before **Install & reboot** or **Set
branch**, and before any restore. **Back up now** takes one on demand.

## A normal update or branch switch

1. Car off, comma online. **Device → Backups → Back up now** (belt and braces —
   it also happens automatically when you install).
2. **Device → Software**: set the branch / download / Install & reboot.
3. After it boots, open **Backups → Restore…** on the backup from before. The
   preview lists exactly what differs. Settings the new version dropped are
   listed as skipped, not written. Restore (with reboot) if anything should go
   back.

## When the comma needs a reflash

Switching from a development branch (staging/dev) back to release can leave the
comma stuck on the logo; the fix is a full reflash at <https://flash.comma.ai>,
which wipes `/data`. The device's identity key survives (it lives in
`/persist`), so it comes back as the **same device** in homeconnect.

1. Before you start, if the comma still works, let homeconnect sync the drives and
   take a backup.
2. Reflash at flash.comma.ai, then install sunnypilot
   (`install.sunnypilot.ai/release-mici` for release on a comma 4).
3. On the comma: **Settings → Developer → SSH** on, and add your GitHub username.
4. In homeconnect: **Device → Backups → After a reflash…** on the backup you
   want. It shows a one-time command (valid 24 hours):
   ```sh
   ssh comma@<comma's IP>
   curl -fsSL http://hc.bam/onboard.sh | bash -s -- --restore <code> --reboot
   ```
5. The comma rejoins tailscale as the same node and reboots. When it reconnects,
   homeconnect restores the settings and the driving model (waiting for the model
   to download) and reboots it once more. Backups shows the result.

Calibration, the learned steering delay and torque values are deliberately
**not** restored — they relearn on the next drive, which is what you want after a
version change.

If the restore code has expired or the backup has no tailscale node, run the
ordinary onboarding instead (`--tailscale <authkey>`), then use **Restore…** once
the comma is back online.

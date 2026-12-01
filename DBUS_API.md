# `io.github.rufylinux.Daemon1` — Frozen D-Bus v1 API

Status: **Stable / Frozen (`v1.0.0`)**  
Future breaking changes will be published under a new versioned interface (`Daemon2`). Additive, optional JSON fields with `#[serde(default)]` are permitted within `Daemon1`.

## Endpoints

* **Bus:** System bus (`--bus system` in production; `--bus session` for sandboxed testing)
* **Service Name:** `io.github.rufylinux.Daemon1`
* **Object Path:** `/io/github/rufylinux/Daemon1`
* **Interface:** `io.github.rufylinux.Daemon1`
* **Polkit Actions:**
  * `io.github.rufylinux.flash` (`start_flash`, `start_windows_flash`)
  * `io.github.rufylinux.probe` (`start_probe`)

## Methods

| Method | Signature | Polkit | Returns |
| --- | --- | --- | --- |
| `ListDevices` | `(allow_loop: b) -> (s)` | None | JSON array of `UsbDevice` |
| `InspectImage` | `(iso_fd: h) -> (s)` | None | JSON `IsoInfo` |
| `StartFlash` | `(iso_fd: h, request_json: s) -> (s)` | `flash` | `job_id` string |
| `StartWindowsFlash` | `(iso_fd: h, uefi_ntfs_fd: h, request_json: s) -> (s)` | `flash` | `job_id` string |
| `StartProbe` | `(device: s, full: b, allow_loop: b) -> (s)` | `probe` | `job_id` string |
| `Cancel` | `(job_id: s) -> (b)` | Caller must own job | `true` if signalled |

* All image inputs (`iso_fd`, `uefi_ntfs_fd`) are passed as Linux file descriptors (`UnixFD`) opened by the unprivileged client; the root daemon never opens arbitrary user paths.
* `allow_loop=true` is rejected with `AccessDenied` unless `rufy-linuxd` was started with `--allow-loop`.

## Request JSON Schemas

### `FlashRequest` (`StartFlash`)
```json
{
  "device": "/dev/sda",
  "verify": true,
  "reread": false,
  "force": false,
  "allow_loop": false,
  "persistence": {
    "size_mib": 512,
    "label": "persistence",
    "write_persistence_conf": true
  },
  "expected_sha256": null
}
```

(`persistence` and `expected_sha256` are optional and default to `null`.)

### `WindowsFlashRequest` (`StartWindowsFlash`)

```json
{
  "device": "/dev/sda",
  "verify": true,
  "reread": false,
  "force": false,
  "allow_loop": false,
  "label": "WIN11_USB",
  "expected_sha256": null,
  "unattend": {
    "bypass_requirements": true,
    "bypass_nro": true,
    "local_user": "sugata"
  }
}
```

(`label`, `expected_sha256`, and `unattend` are optional and default to `null` / disabled.)

## Signal: `JobEvent(job_id: s, payload_json: s)`

Clients **must** subscribe to `JobEvent` before invoking `Start*` so early events are never missed. Every job emits a FIFO stream ending in one terminal event (`flash_complete`, `windows_flash_complete`, `probe_complete`, `cancelled`, or `error`).

Tagged enum (`"event"` discriminator):

* `stage`: `{ "event": "stage", "stage": "...", "message": "..." }`
* `warning`: `{ "event": "warning", "message": "..." }`
* `progress`: `{ "event": "progress", "stage": "...", "bytes": 0, "total_bytes": 0, "bytes_per_sec": 0 }`
* `flash_complete`: `{ "event": "flash_complete", "bytes_written": 0, "sha256": "...", "verified": true, "device": "...", "compression": "none", "source_sha256": null, "persistence": null }`
* `windows_flash_complete`: `{ "event": "windows_flash_complete", "summary": { ... } }`
* `probe_complete`: `{ "event": "probe_complete", "device": "...", "report": { ... } }`
* `cancelled`: `{ "event": "cancelled", "message": "..." }`
* `error`: `{ "event": "error", "message": "..." }`

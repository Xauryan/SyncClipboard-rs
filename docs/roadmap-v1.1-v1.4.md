# SyncClipboard-rs v1.1 – v1.4 Consumer-Ready Roadmap & Architecture Specification

> **Status**: Implemented and delivered together in unified **`v1.1.0`** (locked by dual-architect consensus between Astra Max and Neon XHigh over base `v1.0.0`, commit `c1a3c1b`).
> **Product Goal**: Turn SyncClipboard-rs from a developer-ready engine into an **out-of-the-box, zero-CLI consumer clipboard sync tool** across Windows, macOS, Linux, and Android, while also providing a complete self-hosted multi-user server — without compromising our single-digit-MiB resident footprint (`scd` ~9.6 MiB, `sc-server` ~8.2 MiB), strict dependency isolation, or security boundaries.

---

## 1. Locked Architectural Decisions

1. **Zero-CLI Onboarding with Zero-GUI Resident Daemon**
   - First-run onboarding wizard ("Create Sync Service on this PC" / "Join Existing Service"), QR code pairing, device management, and settings live inside ephemeral native UI panels (`sc-ui-win`, `sc-ui-linux`, `SyncClipboard.app`, Android Compose).
   - `scd` remains free of GUI frameworks, GPU rendering trees, and image codecs. It replaces `OnceCell` with a reconfigurable session state machine (`Unpaired | PlainReady | VaultLocked | VaultPendingApproval | VaultReady`) and supervises `sc-server --supervised` over a private bidirectional CBOR pipe (via `sc-protocol`, keeping `sc-server` free of `sc-ipc`).
   - Built-in server CLI defaults remain `127.0.0.1`. GUI onboarding lets the user enable trusted LAN TLS 1.3 access in one step (requiring explicit confirmation on public/unknown networks) and issues fresh one-time invitations dynamically without restarting the server.
   - Copied invitation URIs always carry OS sensitive/exclude-from-history clipboard hints so invitations never echo into sync history.

2. **System Tray Quick Actions & Native Auto-Start**
   - All three desktop trays expose a unified menu: live status line, Open History, Upload Current Clipboard, Pull & Apply Latest (`PullAndApply`), Pause Sync (15m / 1h / Until Resumed), Add New Device, Settings, Lock Vault (when encrypted), and Quit.
   - Windows upgrades `HWND_MESSAGE` to a hidden 0×0 `WS_POPUP` window for reliable `TrackPopupMenuEx` dismissal + HKCU Run auto-start; macOS uses `NSStatusItem` `NSMenu` + `SMAppService`; Linux exports `com.canonical.dbusmenu` via existing pure-Rust `zbus` (zero C deps) + mutually exclusive `systemd --user` / XDG Autostart.

3. **Server Storage Governance & Multi-Tenant Foundations**
   - Server `blob_roots.owner` upgrades from 32-byte `item_id` to 48-byte `space_id[16] || item_id[32]` (with idempotent migration) so deleting a root in one space can never affect another space.
   - `SnapshotLease` watermarks and `snapshots::compact` are strictly scoped per `space_id`.
   - Permanent deletion (`WireMessage::PurgeItems`) atomically removes `server_items`, releases roots via `sc_storage::remove_root`, broadcasts tombstones, and advances replay watermarks so purged content is not leaked by old events; `op_receipts` idempotency is preserved.
   - Scheduled 5-minute server maintenance runs bounded-batch retention (trash expiry, max items / max age protecting pinned & starred & current head), event compaction, and two-phase CAS GC. Existing spaces are never auto-pruned before explicit opt-in/defaults take effect cleanly.

4. **E2EE Usability & Two-Slot Envelope Key Wrapping (v1.2)**
   - Keep physically isolated `SpaceMode::Encrypted` spaces (HPKE `SRK Epoch` device rotation + zero server plaintext); no risky in-place plain↔encrypted toggling.
   - Use a random 256-bit `LocalVaultKey` wrapped by two independent key slots: **Slot 1** (OS Keystore: Windows user DPAPI/CredMan `CRED_PERSIST_LOCAL_MACHINE`, macOS Keychain `ThisDeviceOnly`, Linux pure-Rust `zbus` Secret Service, Android Keystore hardware AES-GCM) and **Slot 2** (`Argon2id` passphrase KEK). Changing passphrases or toggling "Remember on this device" never rewrites the encrypted SQLite database.
   - Regular members default to zero-passphrase OS Keystore auto-unlock when available; minimal Linux without a keyring or explicit session-only mode uses Slot 2. The sole space administrator must maintain a verified fallback passphrase/backup until full offline admin identity recovery is delivered. UI explicitly distinguishes the Bech32m content recovery code from administrator signing identity recovery.
   - New spaces default to Standard mode while E2EE lacks directory/iOS bridge/multi-admin parity, with a one-click E2EE toggle clearly listing trade-offs.

5. **OS File/Folder Clipboard Sync & Linux Auto-Paste (v1.2 / v1.4)**
   - File sync requires explicit first-run/settings opt-in (existing v1.0 users are never silently opted in). Once enabled, single files ≤16 MiB auto-upload and auto-materialize on receivers with OS-level `local_clipboard_generation` + `head_rev` verification before writing back (`CF_HDROP` / `public.file-url` / `text/uri-list`).
   - Directories use a separate opt-in toggle (default off; default cap 32 MiB, 256 entries, depth 8) with a 250 ms read-only streaming preflight that never writes to CAS before threshold validation. Local capture NEVER clears or rewrites the OS clipboard; `CUT` (`DROPEFFECT_MOVE` / `cut`) and cloud placeholders (OneDrive/iCloud) are always ignored.
   - Linux never injects `Ctrl+C` (terminal `SIGINT` hazard). X11 offers optional `x11rb::xtest` `Ctrl+V` (pure Rust, focus re-check, modifier release check, terminal `Ctrl+Shift+V`); Wayland never uses privileged `/dev/uinput` hacks and gracefully copies to clipboard with a subtle paste hint.

6. **Single-Container Multi-Account, Dual-Layer Quotas & Separate-Port Lightweight WebUI (v1.3)**
   - `accounts (1) -> spaces (1..N)` unified model with request `Principal(account_id, space_id, device_id, permissions)`.
   - Crash-recoverable SQLite `BEGIN IMMEDIATE` transactional reservations with dual accounting: logical per-account quota (`blob_spaces`, zero cross-tenant dedup side channel) + physical instance quota (`blobs`), returning `507 Insufficient Storage` before reading excess bodies.
   - Lightweight zero-build embedded WebUI (`<100 KiB` vanilla HTML/CSS/JS, zero Node/React/CDN) served on an **independent opt-in listener `SC_WEBUI_LISTEN`** (default off). Sync port `8765` stays strictly `SyncClip vNext` + permanent self-signed SPKI Pin + global `Origin -> 403` (immune to Let's Encrypt 90-day cert rotation). Non-loopback WebUI requires TLS or explicit `SC_WEBUI_BEHIND_PROXY=1`; desktop built-in server uses native settings and optional ephemeral `127.0.0.1:0` one-time-authorized browser admin. WebUI is control-plane only — zero clipboard plaintext viewing, zero E2EE key access.

7. **Self-Hosted Optional Android FCM Push Wake-Up (v1.4)**
   - **Zero project-operated central push server**: SyncClipboard-rs operates no public relay infrastructure. Self-hosters configure their own free Firebase project (`FcmDirect`, zero Firebase Admin SDK — direct `ring` RS256 JWT + `hyper`/`rustls` + `webpki-roots` to FCM HTTP v1), and an optional open-source stateless relay template (`FcmRelay`) is provided strictly for operators who choose to self-host one for their own users.
   - Push payload is strictly content-free `{"v":"1","type":"sync"}` (zero clipboard content, zero sequence frequency leakage), reserving Firebase Installation ID (`fid`) support, suppressing echo by `peer.id`, skipping active WSS devices, and triggering bounded `SyncOnce` catch-up on Android Doze wake-up.
   - Official GitHub APK isolates `:push-fcm` (analytics/auto-init disabled, `quick-entry` stays zero-Compose, graceful degradation on non-GMS devices) and initializes `FirebaseOptions` dynamically in `ClipApplication.onCreate()`. UnifiedPush is deferred behind a clean `PushProvider` boundary for standards-compliant RFC 8291/VAPID support later.

---

## 2. Four-Stage Delivery Plan

| Version | Focus | Core Deliverables | Hard Gates |
| --- | --- | --- | --- |
| **v1.1** | **30s Zero-CLI Onboarding + Server Storage Closure** | **v1.1-A**: 48B `blob_roots.owner` migration, per-space `SnapshotLease`/compact, `PurgeItems` + retention/trash GC loop, dynamic invitations (`POST /v1/invitations`, `sc-server invite`, `v=2` URI), supervised CBOR bootstrap pipe, `scd` session state machine + `Pause`/`Resume`/`PullAndApply` + persistent `config.json`, Windows/Linux tray menus & auto-start, `sc-ui-core` pure-Rust QR matrix + `is_link`/zoom/settings IPC.<br>**v1.1-B**: Win32/GTK4/AppKit first-run wizard, QR pairing, settings & device manager, history filter bar & 50%–200% zoom, macOS tray menu & `SMAppService`, Android zero-GMS offline QR scanner (`Camera2` + R8 `zxing:core`), updated docs. | Zero-CLI 2-device sync `<30s`; `scd` RSS `<10.5 MiB`, `sc-server` `<9.0 MiB`; `sc-ui-win` `<800 KiB`, `sc-ui-linux` `<950 KiB`; 4-platform CI green; `check-dependencies.sh` & `check-android.sh` pass. |
| **v1.2** | **Everyday File Paste + Rich History + Full E2EE GUI** | ≤16 MiB single-file cross-device copy/paste (with `local_clipboard_generation` guard), native image grid & cross-page multi-select batch ops, standard on-demand mDNS (`_syncclip._tcp.local.`, anonymous instances, zero silent TOFU), four-platform two-slot OS Keystore + full desktop & Android E2EE GUI (`RosterChanged` real-time approval, in-memory previews). | Zero clipboard clobber on local copy; E2EE zero plaintext on disk; all 4 OS keystores + fallback verified; 4-platform CI green. |
| **v1.3** | **Self-Hosted Multi-Account + Quotas + Lightweight WebUI** | `accounts -> spaces` single-container multi-tenancy, unified `Principal` auth, transactional instance & per-account quotas + upload reservations (`507`), independent `SC_WEBUI_LISTEN` embedded `<100 KiB` admin UI, encrypted space purge compatibility. | Zero cross-tenant access or dedup quota oracle; concurrent quota reservations leak-free; `FROM scratch` image `<12 MiB`; `8765` keeps `Origin -> 403`. |
| **v1.4** | **Android FCM Push + Platform Polish** | Self-hosted `FcmDirect` (zero SDK) + optional self-hostable relay protocol, Android `:push-fcm` + `SyncOnce` Doze catch-up, directory auto-sync (250ms read-only preflight), X11 optional `x11rb::xtest` paste (Wayland graceful hint), Windows `CF_HTML` / GIF / WebP polish, standards-compliant UnifiedPush evaluation. | Zero crash on non-GMS devices; `quick-entry` zero Compose; Doze wake-up verified; zero content in push payloads. |

---

## 3. Non-Negotiable Engineering Guardrails

- **Dependency Purity**: `sc-model` zero I/O; `sc-core` zero Tokio/HTTP/GUI; `sc-ui-core` & `sc-ffi-ui` zero DB/TLS/image-codecs; `scd` zero GTK/Direct2D/image-codecs/OpenSSL; `sc-server` zero `sc-ipc`/Firebase Admin SDK/OpenSSL/GUI; Android `quick-entry` zero Compose.
- **No Band-Aids**: Every new protocol, concurrency path, and lifecycle transition must ship with deterministic tests (zero wall-clock race sleeps, zero swallowed UI/IPC errors).
- **Truthful Docs**: Every capability advertised in `README.md` / `README_CN.md` / `CHANGELOG.md` must match verified code and real platform limits.

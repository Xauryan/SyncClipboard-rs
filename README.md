<div align="center">

<h1>SyncClipboard-rs</h1>

<p><strong>Self-hosted, zero-CLI consumer clipboard sync for Windows, macOS, Linux and Android</strong></p>

<p><strong>English</strong> · <a href="README_CN.md">简体中文</a></p>

<p>
  <a href="https://github.com/Xauryan/SyncClipboard-rs/actions/workflows/ci.yml"><img src="https://github.com/Xauryan/SyncClipboard-rs/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="https://github.com/Xauryan/SyncClipboard-rs/releases"><img src="https://img.shields.io/github/v/release/Xauryan/SyncClipboard-rs?display_name=tag&sort=semver&color=2ea44f" alt="Release"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-blue.svg" alt="License: MIT"></a>
  <img src="https://img.shields.io/badge/Rust-Edition%202024-DEA584?logo=rust&logoColor=white" alt="Rust Edition 2024">
  <img src="https://img.shields.io/badge/platforms-Windows%20%7C%20macOS%20%7C%20Linux%20%7C%20Android-4c1" alt="Platforms">
</p>

<p>
  <img src="https://img.shields.io/badge/Tokio-Async-000000?logo=rust&logoColor=white" alt="Tokio">
  <img src="https://img.shields.io/badge/Axum-HTTP%2F2%20%2B%20WSS-1f6feb" alt="Axum">
  <img src="https://img.shields.io/badge/TLS%201.3-rustls%20SPKI%20Pinning-0969da" alt="TLS 1.3">
  <img src="https://img.shields.io/badge/BLAKE3-Content%20Addressed-6f42c1" alt="BLAKE3">
  <img src="https://img.shields.io/badge/E2EE-XChaCha20--Poly1305%20%2B%20HPKE-d73a49" alt="E2EE">
  <img src="https://img.shields.io/badge/SQLite-WAL%20%2B%20FTS5-003B57?logo=sqlite&logoColor=white" alt="SQLite">
</p>

<p>
  <img src="https://img.shields.io/badge/Windows-Win32%20%2B%20Direct2D-0078D6?logo=windows&logoColor=white" alt="Windows">
  <img src="https://img.shields.io/badge/macOS-Swift%20%2B%20AppKit-000000?logo=apple&logoColor=white" alt="macOS">
  <img src="https://img.shields.io/badge/Linux-GTK4%20%2B%20X11%2FWayland-FCC624?logo=linux&logoColor=black" alt="Linux">
  <img src="https://img.shields.io/badge/Android-Jetpack%20Compose%20%2B%20JNI-3DDC84?logo=android&logoColor=white" alt="Android">
</p>

</div>

**SyncClipboard-rs** is a fast, lightweight, self-hosted clipboard sync suite written in Rust with native desktop interfaces and an Android app. Sync text, rich HTML, images, files, directories and searchable history across your devices—either over a one-click built-in desktop server or a multi-account Docker server—while keeping resident daemon memory around 10 MiB.

The **SyncClip vNext** protocol uses integer-keyed CBOR over WSS for real-time events and HTTP/2 over TLS 1.3 for BLAKE3 content-addressed transfers. It is incompatible with the original .NET SyncClipboard, SignalR and WebDAV servers.

## Quick start (Zero CLI)

### 1. Download a release

Download the package for your platform and `SHA256SUMS` from the [GitHub Releases](https://github.com/Xauryan/SyncClipboard-rs/releases) page.

| Platform | Release file |
| --- | --- |
| Linux x86_64 | `syncclipboard-linux-x86_64.tar.gz` |
| Windows x86_64 | `syncclipboard-windows-x86_64.zip` |
| macOS 13+ (Intel) | `syncclipboard-macos-x86_64.zip` |
| macOS 13+ (Apple Silicon) | `syncclipboard-macos-arm64.zip` |
| Android 9+ (arm64-v8a) | `syncclipboard-android-arm64.apk` |

Verify checksums before running:
- Linux: `sha256sum --ignore-missing -c SHA256SUMS`
- macOS: `shasum -a 256 <file>`
- Windows: `Get-FileHash <file> -Algorithm SHA256`

Keep the extracted desktop binaries (`scd`, `sc-server`, `sc-worker`, and `sc-ui-*`) in the same folder. On macOS, move `SyncClipboard.app` to `/Applications`.

### 2. Two-device sync in under 30 seconds

1. **Launch the native app** on your first computer (`sc-ui-win.exe`, `sc-ui-linux`, or `SyncClipboard.app`). The panel automatically starts the background `scd` daemon and opens the first-run wizard.
2. Choose **Create Sync Service on this PC** (Standard or E2EE space). Enable LAN TLS 1.3 access when prompted on a trusted local network.
3. Click **Add New Device** to display a one-time QR code (or copy the invitation with OS sensitive-clipboard exclusion).
4. On your phone or second computer, choose **Join Existing Service** and scan the QR code (offline Camera2 + ZXing on Android) or paste the invitation. You can also browse anonymous local services via on-demand mDNS (`_syncclip._tcp.local.`), with strict SPKI SHA-256 pinning verified before pairing.

### 3. System tray and history controls

All three desktop trays (Windows `WS_POPUP`, macOS `NSStatusItem`, Linux `com.canonical.dbusmenu`) provide live status, **Open History**, **Upload Current Clipboard**, **Pull & Apply Latest**, **Pause Sync** (15m / 1h / manual), **Add New Device**, **Settings**, **Lock Vault** (when encrypted), and **Quit**, along with native login auto-start.

Inside the history panel on all four platforms:
- Filter by **All / Text / Image / File / Link / Starred / Trash** and search with FTS5 (plain) or bounded in-memory search (encrypted).
- Switch to **Image Grid** view, use **cross-page multi-select** for batch Star / Pin / Delete / Permanent Purge, and adjust UI zoom between **50% and 200%**.

## Platform capabilities

| Capability | Windows | macOS | Linux | Android | iOS Shortcuts |
| --- | --- | --- | --- | --- | --- |
| Zero-CLI wizard, QR & settings | Win32 + Direct2D | Swift + AppKit | GTK4 | Compose M3 + offline QR | — |
| Text, HTML & images | Text, `CF_HTML`, PNG, JPEG, GIF, WebP | NSPasteboard | X11 / Wayland¹ | Share, quick actions, grid | Upload / read (plain) |
| Opt-in file & dir clipboard sync | Files ≤16 MiB, dirs ≤32 MiB² | Files ≤16 MiB, dirs ≤32 MiB² | Files ≤16 MiB, dirs ≤32 MiB² | Share / export (files) | Single-file read |
| Auto-paste after panel activation | Native `Ctrl+V` | Copy + shortcut | Opt-in X11 `xtest`³ / Wayland hint | — | — |
| System tray & auto-start | Tray + HKCU Run | `NSMenu` + `SMAppService` | `dbusmenu` + `systemd`/XDG | Foreground service (Root/Shizuku) | — |
| On-demand LAN discovery (mDNS) | Pure-Rust UDP | Pure-Rust UDP | Pure-Rust UDP | `NsdManager` | — |
| Full E2EE GUI + OS Keystore | DPAPI / CredMan | Keychain `ThisDeviceOnly` | `zbus` Secret Service | AndroidKeyStore AES-GCM | — |
| Optional Doze push wake-up | — | — | — | Isolated `:push-fcm`⁴ | — |

### ¹ Linux, Wayland and GNOME Shell
Open history with `sc-ui-linux` or `Ctrl+Alt+V` (X11). Wayland tries `ext-data-control-v1`, then `zwlr-data-control-v1`. On GNOME Shell 45–49 without data-control, install the optional D-Bus extension for plain-text bridging (pauses on screen lock and resumes automatically on unlock):

```sh
dest="$HOME/.local/share/gnome-shell/extensions/gnome-bridge@syncclipboard.org"
mkdir -p "$dest"
cp platform/gnome-extension/extension.js platform/gnome-extension/metadata.json "$dest/"
```

Log out and back in, then run `gnome-extensions enable gnome-bridge@syncclipboard.org`.

### ² Opt-in file and directory clipboard sync
File sync is **off by default** and enabled explicitly in Settings. Once enabled, single files up to 16 MiB (configurable) auto-upload and auto-materialize on receivers with OS-level `local_clipboard_generation` and `head_rev` checks before updating the clipboard (`CF_HDROP`, `public.file-url`, `text/uri-list`). Directory sync uses a separate opt-in toggle (default 32 MiB / 256 entries / depth 8 / 250 ms read-only streaming preflight). Captures always ignore `CUT` operations (`DROPEFFECT_MOVE`, GNOME and KDE Dolphin cut markers) and cloud placeholders (OneDrive/iCloud), and never clobber the local clipboard. Encrypted spaces never auto-materialize plaintext files to disk; use explicit `pull-file` or Android's active-session export instead.

### ³ X11 optional auto-paste and Wayland
Linux never injects `Ctrl+C`. On X11, enabling auto-paste uses pure-Rust `x11rb::xtest` to check focus and modifier release and sends `Ctrl+V` (or `Ctrl+Shift+V` to detected terminals). Wayland never uses `/dev/uinput`; activating an item copies it and displays a brief paste hint.

### ⁴ Android signing, E2EE and optional self-hosted FCM
Release builds sign `syncclipboard-android-arm64.apk` (V1/V2/V3, 16 KiB aligned). Verify the certificate fingerprint with:

```sh
"$ANDROID_HOME/build-tools/36.0.0/apksigner" verify --verbose --print-certs syncclipboard-android-arm64.apk
```

Official fingerprint: `7D:D2:25:12:8B:ED:07:4E:4C:84:F7:2D:65:D1:B9:96:B3:FF:61:28:A2:9B:C1:BD:9E:76:0C:C3:56:B5:A3:BB`

- **Zero-GMS ready**: Offline QR scanning uses Camera2 + R8-minified `zxing:core` (no ML Kit or Play Services Vision). `:push-fcm` removes `FirebaseInitProvider` and excludes all Firebase Analytics/Measurement packages, initializing `FirebaseOptions` dynamically only when your own server advertises Firebase client parameters. Non-GMS devices degrade cleanly without crashing.
- **E2EE on Android**: Hardware-backed `AndroidKeyStore` AES-GCM wraps the local vault key alongside an Argon2id passphrase slot. Encrypted image previews decode strictly in memory (`BitmapFactory.decodeByteArray`) with zero disk writes; locking the vault revokes active `FileProvider` grants and purges temporary exports immediately.

### macOS 13+
Both macOS archives target `MACOSX_DEPLOYMENT_TARGET=13.0` and use inside-out ad-hoc signatures (not Apple-notarized). On first launch, if Gatekeeper prompts, approve SyncClipboard under **System Settings → Privacy & Security → Security → Open Anyway**. Note that `kSecUseDataProtectionKeychain` requires a signed keychain entitlement on macOS; ad-hoc unsigned builds fall back cleanly to the Argon2id passphrase slot.

## End-to-End Encryption (E2EE)

Create an encrypted space from the first-run wizard, Settings, or `sc-server --encrypted`. Encrypted spaces are physically isolated from plain spaces and use Ed25519 device signing, RFC 9180 HPKE (X25519) key rotation, per-item random DEKs, and 64 KiB XChaCha20-Poly1305 streaming attachment encryption.

- **Two-slot local key wrapping**: A random 256-bit `LocalVaultKey` is wrapped independently by your OS Keystore (Slot 1) and an Argon2id passphrase KEK (Slot 2). Changing passphrases or toggling device-remember never rewrites the encrypted SQLite database. Regular members can unlock automatically via OS Keystore; the sole space administrator keeps a verified passphrase fallback.
- **Recovery scope**: The Bech32m recovery code restores encrypted clipboard content across epochs; keep the administrator passphrase/device identity backed up separately to retain administrative rotation authority.
- **Server governance**: Encrypted spaces support atomic `PurgeItems` and retention policies without exposing plaintext to the server. Directory sync and the iOS Shortcuts bridge remain plain-space only.

## Self-hosted multi-account server, WebUI and optional push

Run a standalone multi-account server with Docker (static musl `FROM scratch` image, **10.69 MiB**, running as non-root `65532:65532`):

```sh
docker build -f packaging/docker/Dockerfile -t syncclipboard-server .
docker run --rm \
  -p 8765:8765 \
  -p 127.0.0.1:8766:8766 \
  -e SC_LISTEN=0.0.0.0:8765 \
  -e SC_ENDPOINT=sync.example.org:8765 \
  -e SC_WEBUI_LISTEN=0.0.0.0:8766 \
  -e SC_WEBUI_BEHIND_PROXY=1 \
  -e SC_ADMIN_USER=admin \
  -e SC_ADMIN_PASSWORD='change-me-strong-password' \
  -e SC_INSTANCE_QUOTA_BYTES=10737418240 \
  -v syncclip-data:/data \
  syncclipboard-server
```

- **Strict port isolation**: Sync port `8765` speaks only `SyncClip vNext` with TLS 1.3 SPKI pinning and rejects browser `Origin` headers (`403`). The zero-build embedded WebUI (`<36 KiB` raw / `<13.5 KiB` gzipped) runs only on the optional `SC_WEBUI_LISTEN` port and enforces TLS or explicit `SC_WEBUI_BEHIND_PROXY=1` on non-loopback addresses. The WebUI manages accounts, per-account logical and instance physical quotas (`507 Insufficient Storage`), retention policies, invitations (with local SVG QR), device revocations, iOS bridge tokens, GC and usage reconciliation—never clipboard content or E2EE keys.
- **Optional self-hosted Android push**: SyncClipboard-rs operates **no central push relay**. Self-hosters who want Android Doze wake-ups can configure their own free Firebase project directly on `sc-server` (`FcmDirect`, zero Firebase Admin SDK) or deploy the included Cloudflare Worker template in [tools/sc-push-relay/](tools/sc-push-relay/README.md) (`FcmRelay`). Every wake signal is content-free (`{"v":"1","type":"sync"}`, high priority, 60s TTL).
- Full server environment variables, multi-account setup and quota details are documented in [packaging/docker/deploy.md](packaging/docker/deploy.md).

## CLI quick reference

All desktop capabilities also remain scriptable via `scd` and `sc-server`:
- `scd daemon [--builtin-server]` / `scd stop` / `scd status` / `scd pair <URI>`
- `scd push <text>` / `scd pull` / `scd search <query>` / `scd push-file <path>` / `scd pull-file <dir>` / `scd push-dir <dir>` / `scd pull-dir <dir>`
- `scd vault create | join | admit | unlock | rotate | revoke | recovery | recover | info`
- `sc-server invite --home <dir> --endpoint <host:port>` (issue dynamic `v=2` invitations offline while the server runs)

## Architecture

```mermaid
flowchart LR
    UI["Win32/D2D · GTK4 · Swift/AppKit"] <-->|IPC| D["scd"]
    D <-->|jobs| W["sc-worker"]
    D -.->|"--supervised CBOR"| S["sc-server :8765"]
    D <-->|WSS + HTTPS TLS 1.3| S
    A["Android Compose / Quick Entry"] <-->|JNI| R["sc-ffi-android"]
    R <-->|WSS + HTTPS TLS 1.3| S
    S -.->|"optional content-free wake"| F["Self-hosted FCM / Worker"]
    B["Admin Browser"] <-->|optional SC_WEBUI_LISTEN| S
    I["iOS Shortcuts (plain)"] <-->|HTTPS| S
```

CI enforces strict dependency boundaries via [check-dependencies.sh](.github/scripts/check-dependencies.sh) and [check-android.sh](.github/scripts/check-android.sh): `sc-model` has zero I/O, `sc-core` has zero Tokio/HTTP/GUI, `sc-ipc` defaults to zero Tokio, `sc-ui-core`/`sc-ffi-ui` have zero DB/TLS/media codecs, `scd` has zero GUI/media/OpenSSL deps, `sc-server` has zero `sc-ipc`/Firebase Admin SDK/OpenSSL/GUI deps, and Android `:quick-entry`/`:push-fcm` have zero Compose.

## Measurements (`v1.1.0`)

### Resident idle RSS on Linux (`tests/idle.py`, 20-sample median)
| Process | Plain | E2EE | Target |
| --- | ---: | ---: | ---: |
| `scd` | **9.73 MiB** | **10.13 MiB** | < 10.5 MiB |
| `sc-server` | **7.95 MiB** | **7.88 MiB** | < 9.0 MiB |

### Release artifact footprints
| Artifact | Measured size | Budget |
| --- | ---: | ---: |
| `sc-ui-win.exe` (Windows GNU release) | **783.0 KiB** | < 800 KiB |
| `sc-ui-linux` (Linux GTK4 release) | **783.0 KiB** | < 950 KiB |
| Embedded WebUI (`index.html` + `app.css` + `app.js`) | **34.5 KiB** raw / **12.9 KiB** gzip | < 60 KiB / < 25 KiB |
| `sc-server` `FROM scratch` Docker image | **10.69 MiB** | < 12 MiB |
| `app-release-unsigned.apk` (Android arm64) | **9.78 MiB** | — |

Loopback sync latency (Ubuntu x86_64 release, real TCP/TLS 1.3/WSS/HTTPS, 100 samples, `docs/milestone-5.md`): plain text **0.98 ms** P50, E2EE text **0.93 ms** P50, 4K PNG **44.7 ms** P50, E2EE 8 MiB file **181.9 ms** P50.

## Building from source

Use stable Rust (Edition 2024) and the committed `Cargo.lock` from the repository root.

| Platform | Prerequisites | Build command |
| --- | --- | --- |
| Linux x86_64 | C compiler, `pkg-config`, `libgtk-4-dev` | `cargo build --release --locked -p scd -p sc-worker -p sc-server -p sc-ui-linux` |
| Windows x86_64 | Rust MSVC, VS C++ Build Tools, PowerShell | `./packaging/windows/build.ps1` |
| macOS 13+ | Xcode, Swift 5.9+, Rust targets | `bash packaging/macos/build.sh x86_64` / `arm64` |
| Android arm64 | JDK 21, Gradle 9.5.0, Android SDK 36, NDK 28.2.13676358 | `bash .github/scripts/android-native.sh && bash .github/scripts/build-android.sh` |

## Documentation

- [Architecture](docs/architecture.md) · [v1.1 Consumer Roadmap](docs/roadmap-v1.1-v1.4.md) · [Docker & Multi-Account Deploy](packaging/docker/deploy.md) · [Optional FCM Relay](tools/sc-push-relay/README.md)
- [Changelog](CHANGELOG.md) · [Contributing](CONTRIBUTING.md) · [Security](SECURITY.md)

## Acknowledgments and license

Inspired by [Jeric-X/SyncClipboard](https://github.com/Jeric-X/SyncClipboard) and [Jeric-X/syncclipboard-mobile](https://github.com/Jeric-X/syncclipboard-mobile). Released under the [MIT License](LICENSE).

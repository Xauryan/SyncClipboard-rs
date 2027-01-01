<div align="center">

<h1>SyncClipboard-rs</h1>

<p><strong>Fast, lightweight, self-hosted clipboard sync for Windows, macOS, Linux, and Android.</strong></p>

<p><strong>English</strong> · <a href="README_CN.md">简体中文</a></p>

<p>
  <a href="https://github.com/Xauryan/SyncClipboard-rs/actions/workflows/ci.yml"><img src="https://github.com/Xauryan/SyncClipboard-rs/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="https://github.com/Xauryan/SyncClipboard-rs/releases"><img src="https://img.shields.io/github/v/release/Xauryan/SyncClipboard-rs?display_name=tag&sort=semver&color=2ea44f" alt="Release"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-blue.svg" alt="License: MIT"></a>
  <img src="https://img.shields.io/badge/Rust-2024-DEA584?logo=rust&logoColor=white" alt="Rust">
  <img src="https://img.shields.io/badge/Platforms-Windows%20%7C%20macOS%20%7C%20Linux%20%7C%20Android-4c1" alt="Platforms">
</p>

<p>
  <img src="https://img.shields.io/badge/Protocol-CBOR%20%2B%20WSS%20%2B%20HTTP%2F2-1f6feb" alt="Protocol">
  <img src="https://img.shields.io/badge/TLS%201.3-SPKI%20Pinning-0969da" alt="TLS 1.3">
  <img src="https://img.shields.io/badge/E2EE-HPKE%20%2B%20XChaCha20-d73a49" alt="E2EE">
  <img src="https://img.shields.io/badge/Storage-SQLite%20WAL%20%2B%20BLAKE3-003B57?logo=sqlite&logoColor=white" alt="Storage">
  <img src="https://img.shields.io/badge/UI-Win32%20%7C%20AppKit%20%7C%20GTK4%20%7C%20MIUIX-6f42c1" alt="Native UI">
</p>

</div>

**SyncClipboard-rs** synchronizes text, rich HTML, images, files, directories, and searchable clipboard history across your devices. Built around a Rust core and native system interfaces, it runs with ~10 MiB resident memory and works either peer-hosted from your desktop or via a multi-account Docker server.

## Features

- **Native & lightweight** — Win32/Direct2D on Windows (with native Win11 dark mode), Swift/AppKit on macOS (vibrancy & SF Symbols), GTK4 on Linux, and Kotlin/MIUIX on Android, backed by a ~10 MiB Rust daemon.
- **Ready out of the box** — First-run setup wizard creates a built-in server or pairs via QR code, with optional LAN discovery (mDNS), multi-server profiles on Android, native system trays, and login auto-start.
- **Fast daily workflow** — Real-time sync for text, HTML, images, files, and folders; hover quick actions, `Alt`/`⌘` + `1–9` instant paste on desktop, pull-down Quick Sheet tile, opt-in screenshot auto-upload, and optional OTP sync on Android.
- **End-to-end encryption** — Optional encrypted spaces using Ed25519, RFC 9180 HPKE key rotation, per-item keys, and 64 KiB streaming XChaCha20-Poly1305 encryption, unlocked via OS Keystore or passphrase.
- **Resumable & metered-aware transfers** — Content-addressed BLAKE3 storage with 2 MiB chunked uploads, HTTP `Range` downloads, real byte progress & cancellation, auto-download size caps, and automatic CAS LRU cache limits.
- **Multi-account self-hosting** — Single-binary static Docker image (`10.7 MiB`), per-account and instance storage quotas, retention policies, optional embedded admin WebUI, and optional self-hosted Android push wake-up.

## Quick Start

### 1. Download

Grab the package for your platform from [GitHub Releases](https://github.com/Xauryan/SyncClipboard-rs/releases):

| Platform | Package |
| --- | --- |
| Windows x86_64 | `syncclipboard-windows-x86_64.zip` |
| macOS 13+ (Apple Silicon / Intel) | `syncclipboard-macos-arm64.zip` / `syncclipboard-macos-x86_64.zip` |
| Linux x86_64 | `syncclipboard-linux-x86_64.tar.gz` |
| Android 9+ (arm64-v8a) | `syncclipboard-android-arm64.apk` |

Keep the extracted desktop binaries (`scd`, `sc-server`, `sc-worker`, `sc-ui-*`) in the same folder. On macOS, move `SyncClipboard.app` to `/Applications`.

### 2. Pair your devices

1. Open the app (`sc-ui-win.exe`, `SyncClipboard.app`, or `sc-ui-linux`) — the background daemon starts automatically.
2. Select **Create Sync Service on this PC** (Standard or Encrypted) and enable LAN access on your trusted network.
3. Click **Add New Device** to show a one-time QR code or copy the invitation link.
4. On your phone or second computer, select **Join Existing Service** and scan the QR code (or paste the link).

All desktop trays provide quick access to history, manual upload/pull, pause timers, device pairing, settings, vault lock, and login auto-start.

## Platform Support

| Feature | Windows | macOS | Linux | Android | iOS Shortcuts |
| --- | :---: | :---: | :---: | :---: | :---: |
| Native UI, setup wizard & QR pairing | Win32 / D2D | Swift / AppKit | GTK4 | Kotlin / MIUIX | — |
| Text, HTML & images | ✅ | ✅ | X11 / Wayland | ✅ (incl. background Root/Shizuku) | Plain space |
| File & folder clipboard sync (opt-in) | ✅ | ✅ | ✅ | Files (share / export / bg opt-in) | Single file |
| Quick paste & tiles | Auto-paste + `Alt+1–9` | Copy + `⌘+1–9` | Opt-in X11 + `Alt+1–9` | Quick Sheet & Pause tiles | — |
| Screenshot & OTP sync (opt-in) | — | — | — | MediaStore / Root + Notification | — |
| System tray / background & profiles | Tray + HKCU Run | `NSMenu` + `SMAppService` | `dbusmenu` + `systemd`/XDG | Root / Shizuku + Multi-Profile | — |
| LAN discovery (mDNS) | ✅ | ✅ | ✅ | ✅ | — |
| E2EE GUI & OS Keystore | DPAPI / CredMan | Keychain | Secret Service | AndroidKeyStore | — |
| Optional Doze push wake-up | — | — | — | Self-hosted FCM | — |

<details>
<summary><strong>Platform setup notes (macOS Gatekeeper, GNOME Shell, File sync, Android verification)</strong></summary>

- **macOS 13+**: Release `.app` bundles are ad-hoc signed. On first launch, approve under **System Settings → Privacy & Security → Open Anyway**. Ad-hoc builds unlock encrypted spaces with your passphrase.
- **Linux / GNOME Shell 45–49**: Wayland uses `ext-data-control-v1` or `zwlr-data-control-v1`. On GNOME Shell without data-control, install the bundled D-Bus extension for text sync (automatically pauses while locked):
  ```sh
  dest="$HOME/.local/share/gnome-shell/extensions/gnome-bridge@syncclipboard.org"
  mkdir -p "$dest" && cp platform/gnome-extension/extension.js platform/gnome-extension/metadata.json "$dest/"
  # Log out and back in, then run:
  gnome-extensions enable gnome-bridge@syncclipboard.org
  ```
- **File & folder sync**: Enable single-file sync (default ≤16 MiB) and folder sync (default ≤32 MiB) separately in **Settings**. Cut operations and cloud-only placeholders (OneDrive/iCloud) are skipped automatically. In encrypted spaces, export files explicitly via the UI or `scd pull-file`.
- **Android APK verification**: Release APKs are signed (V1/V2/V3) and 16 KiB aligned. Official SHA-256 certificate fingerprint:
  ```text
  7D:D2:25:12:8B:ED:07:4E:4C:84:F7:2D:65:D1:B9:96:B3:FF:61:28:A2:9B:C1:BD:9E:76:0C:C3:56:B5:A3:BB
  ```
  Verify with `apksigner verify --print-certs syncclipboard-android-arm64.apk`, and verify all release archives with `sha256sum --ignore-missing -c SHA256SUMS`.

</details>

## End-to-End Encryption

Encrypted spaces isolate ciphertext storage from plain spaces and protect every item and attachment with a unique random key:

- **Cryptography**: Ed25519 device identities, RFC 9180 HPKE (X25519) key-epoch rotations, and 64 KiB `XChaCha20-Poly1305` streaming encryption.
- **Two-slot local unlock**: A random 256-bit `LocalVaultKey` is wrapped independently by your OS Keystore and an Argon2id passphrase slot, so changing passphrases or toggling device-remember takes effect immediately without re-encrypting the database.
- **Recovery & governance**: Bech32m recovery codes restore encrypted clipboard history across key rotations, while retention policies and permanent purge operate on ciphertext metadata.

## Self-Hosting

Deploy a standalone multi-account server with Docker (`FROM scratch`, `10.7 MiB`, non-root `65532:65532`):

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

- **Admin WebUI**: Enable on a dedicated port via `SC_WEBUI_LISTEN` (`12.9 KiB` gzipped) to manage accounts, storage quotas, retention policies, QR invitations, devices, iOS bridge tokens, and garbage collection.
- **Optional Android Doze push**: Configure your own Firebase project directly in `sc-server` (`FcmDirect`) or deploy the included Cloudflare Worker template in [tools/sc-push-relay/](tools/sc-push-relay/README.md) (`FcmRelay`) to send content-free sync wake signals.
- **CLI automation**: Every desktop and server action is also available via `scd` (`daemon`, `pair`, `push`, `pull`, `search`, `push-file`, `pull-file`, `push-dir`, `pull-dir`, `vault ...`) and `sc-server invite`.

See [packaging/docker/deploy.md](packaging/docker/deploy.md) for full configuration options.

## Footprint & Performance

Measured on `v1.2.0` release builds (Ubuntu x86_64 loopback over TLS 1.3 / WSS / HTTP/2):

| Metric | Measurement |
| --- | ---: |
| `scd` idle RSS (plain / E2EE) | **9.7 MiB** / **10.1 MiB** |
| `sc-server` idle RSS (plain / E2EE) | **8.0 MiB** / **7.9 MiB** |
| Desktop UI binary (`sc-ui-win.exe` / `sc-ui-linux`) | **838.5 KiB** / **863.3 KiB** |
| Android arm64 APK (R8 release) | **11.22 MiB** |
| `sc-server` Docker image | **10.7 MiB** |
| Embedded WebUI (gzipped) | **12.9 KiB** |
| Sync latency P50 (text / 4K PNG / 8 MiB E2EE file) | **~1 ms** / **44.7 ms** / **181.9 ms** |

## Architecture

```mermaid
flowchart LR
    UI["Win32/D2D · AppKit · GTK4"] <-->|IPC| D["scd"]
    D <-->|jobs| W["sc-worker"]
    D -.->|"supervised"| S["sc-server :8765"]
    D <-->|WSS + HTTP/2 TLS 1.3| S
    A["Android App"] <-->|JNI| R["sc-ffi-android"]
    R <-->|WSS + HTTP/2 TLS 1.3| S
    S -.->|"optional wake"| F["Self-hosted FCM / Worker"]
    B["Admin Browser"] <-->|"optional WebUI port"| S
    I["iOS Shortcuts"] <-->|HTTPS| S
```

## Building from Source

Requires stable Rust (Edition 2024):

| Platform | Prerequisites | Command |
| --- | --- | --- |
| Linux x86_64 | C compiler, `pkg-config`, `libgtk-4-dev` | `cargo build --release --locked -p scd -p sc-worker -p sc-server -p sc-ui-linux` |
| Windows x86_64 | Rust MSVC, VS C++ Build Tools | `./packaging/windows/build.ps1` |
| macOS 13+ | Xcode, Swift 5.9+, Rust targets | `bash packaging/macos/build.sh x86_64` / `arm64` |
| Android arm64 | JDK 21, Gradle 9.5, SDK 36, NDK 28.2 | `bash .github/scripts/android-native.sh && bash .github/scripts/build-android.sh` |

## Documentation & License

- [Architecture](docs/architecture.md) · [Docker Deployment](packaging/docker/deploy.md) · [FCM Relay Template](tools/sc-push-relay/README.md) · [Changelog](CHANGELOG.md) · [Contributing](CONTRIBUTING.md) · [Security](SECURITY.md)
- Inspired by [SyncClipboard](https://github.com/Jeric-X/SyncClipboard). Licensed under the [MIT License](LICENSE).

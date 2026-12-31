<div align="center">

<h1>SyncClipboard-rs</h1>

<p><strong>Self-hosted clipboard sync for Linux, Windows, macOS and Android</strong></p>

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

**SyncClipboard-rs** syncs clipboard history, images and files through a server you run. The desktop clients use Rust and native history panels. Android has a separate app, and iOS can use Shortcuts in a plain space.

The **SyncClip vNext** protocol uses WSS for events and HTTPS for content transfer. It is incompatible with the original .NET SyncClipboard, SignalR and WebDAV servers.

## Quick start

### 1. Install a release

From the same [GitHub release](https://github.com/Xauryan/SyncClipboard-rs/releases), download the package for your device and `SHA256SUMS`. The tag workflow produces five packages.

| Platform | Release file |
| --- | --- |
| Linux x86_64 | `syncclipboard-linux-x86_64.tar.gz` |
| Windows x86_64 | `syncclipboard-windows-x86_64.zip` |
| macOS 13+ (Intel) | `syncclipboard-macos-x86_64.zip` |
| macOS 13+ (Apple Silicon) | `syncclipboard-macos-arm64.zip` |
| Android 9+ (arm64-v8a) | `syncclipboard-android-arm64.apk` |

On Linux, run `sha256sum --ignore-missing -c SHA256SUMS` in the download directory and check that your file says `OK`. On macOS or Windows, compare the output of `shasum -a 256 <file>` or `Get-FileHash <file> -Algorithm SHA256` with the matching line.

Keep the unpacked desktop binaries together. The Bash examples assume that their directory is on `PATH` in each terminal. On macOS, move `SyncClipboard.app` to Applications and use `export PATH="/Applications/SyncClipboard.app/Contents/Helpers:$PATH"` for the CLI. See the platform notes below for first launch and Android signature verification.

### 2. Start one daemon per desktop profile

**Terminal 1 · connecting to an existing server.** Start the daemon and leave it running. If the macOS app or a service has already started it, skip to terminal 2.

```sh
scd daemon
```

**Terminal 1 · hosting a local server.** For a first local test, use the following command in place of the one above. It runs the daemon and supervises a separate `sc-server` process from the same binary directory. Keep the printed invitation private.

```sh
scd daemon --builtin-server
```

The built-in server listens on `127.0.0.1:8765` by default. Each server start issues `SC_PAIR_CODES` single-use `syncclip://pair?...` invitations (default **1**, valid for **5 minutes** each). The hosting desktop also needs an invitation on first use. Do not start a second `scd daemon` for the same `SC_HOME`. Use the same profile in both terminals (default `~/.syncclip` on Unix and `%LOCALAPPDATA%\.syncclip` on Windows).

### 3. Pair from terminal 2

On a new plain-space client, run this block and paste one complete invitation at the prompt. Input is hidden. Each additional device needs a different invitation. An Android user pastes it into the pairing screen.

```bash
(
  set -e
  read -r -s -p 'Invite URI > ' INVITE
  printf '\n'
  scd pair "$INVITE"
  scd status
)
```

Pairing persists across restarts. The first status can briefly show `offline` while the connection opens. Wait for `online` and `pending=0` before reading back a new file or directory. Stop the daemon with `scd stop`, which also stops its supervised server.

### 4. Try text, a file and a directory

Run this block together in terminal 2 in a plain space. It updates the current clipboard item, creates sample files under a new temporary directory and compares each download with its source. Avoid copying other content during the test. The two `cmp` commands are silent on success.

```bash
(
  set -e
  wait_for_sync() {
    for attempt in {1..100}; do
      if scd status | grep -q '^online .* pending=0 '; then return 0; fi
      sleep 0.1
    done
    scd status >&2
    return 1
  }

  wait_for_sync
  scd push 'Hello from SyncClipboard-rs'
  wait_for_sync
  scd pull
  printf '\n'
  scd search Hello

  demo=$(mktemp -d)
  cd "$demo"
  mkdir -p ./project
  printf 'SyncClipboard-rs\n' > ./project/report.txt
  scd push-file ./project/report.txt
  wait_for_sync
  mkdir -p ./downloads
  scd pull-file ./downloads
  cmp ./project/report.txt ./downloads/report.txt

  scd push-dir ./project
  wait_for_sync
  scd pull-dir ./restored
  cmp ./project/report.txt ./restored/report.txt
)
```

### 5. Connect multiple devices on a LAN

Set `SC_LISTEN` to the bind address, `SC_ENDPOINT` to a reachable `host:port` without a URL scheme, and `SC_PAIR_CODES` to the number of new clients. Replace `192.168.1.20` with the server's LAN address. Choose one launch method. Stop a previous local test on this port first. If you switch to a different server after pairing, choose a fresh profile in both terminals before starting the client, for example `export SC_HOME="$HOME/.syncclip-lan"`.

**Built-in server on the host desktop**

```sh
SC_LISTEN=0.0.0.0:8765 SC_ENDPOINT=192.168.1.20:8765 SC_PAIR_CODES=2 scd daemon --builtin-server
```

**Standalone server in a separate terminal or on another host**

```sh
SC_SERVER_DIR=./sc-data SC_LISTEN=0.0.0.0:8765 SC_ENDPOINT=192.168.1.20:8765 SC_PAIR_CODES=2 sc-server
```

**Docker from the repository root**

```sh
docker build -f packaging/docker/Dockerfile -t syncclipboard-server .
docker run --rm -p 8765:8765 -e SC_LISTEN=0.0.0.0:8765 \
  -e SC_ENDPOINT=192.168.1.20:8765 -e SC_PAIR_CODES=2 \
  -v syncclip-data:/data syncclipboard-server
```

The image runs as `65532:65532`. If you replace the named volume with a bind mount, the host directory mounted at `/data` must have mode `0700` and be owned by UID `65532` as seen inside the container. Each desktop connecting to a standalone or Docker server follows steps 2 and 3.

## Platform support

The table describes the paths exposed by the current clients. A dash means the client does not expose that feature. Clipboard formats can differ from the formats the server can store.

| Capability | Linux | Windows | macOS | Android | iOS Shortcuts |
| --- | --- | --- | --- | --- | --- |
| Text and images | X11 / Wayland¹ | Text, PNG, JPEG² | NSPasteboard | Share / quick actions | Upload / read |
| Single files | CLI | CLI | CLI | Share / export | Read only |
| Directories (`TreeManifest`) | Plain CLI | Plain CLI | Plain CLI | — | — |
| Automatic clipboard monitoring | X11 / Wayland¹ | Win32 | Adaptive sampling | Root or Shizuku, text | — |
| History panel | GTK4 | Win32 + Direct2D | Swift + AppKit | Compose Material 3 | — |
| Built-in server | Yes | Yes | Yes | — | — |
| E2EE (`vault`) | CLI | CLI | CLI | — | — |

### ¹ Linux and GNOME Wayland

Run `sc-ui-linux` to open history. X11 also supports `Ctrl+Alt+V`. Wayland tries `ext-data-control-v1`, then `zwlr-data-control-v1`. Without either protocol, the optional GNOME Shell 45–49 extension bridges **plain text only** over D-Bus. The daemon can start before the extension and attaches when it appears. The bridge pauses on screen lock and resumes on unlock without replaying skipped writes.

From the source tree or extracted Linux archive, install the extension, then log out and back in before running `gnome-extensions enable gnome-bridge@syncclipboard.org`.

```sh
dest="$HOME/.local/share/gnome-shell/extensions/gnome-bridge@syncclipboard.org"
mkdir -p "$dest"
cp platform/gnome-extension/extension.js platform/gnome-extension/metadata.json "$dest/"
```

The optional [systemd user unit](packaging/linux/syncclipd.service) expects `~/.local/bin/scd`. The [desktop entry](packaging/linux/syncclipboard.desktop) launches `sc-ui-linux` from `PATH`.

### ² Windows clipboard

Open history with `Ctrl+Alt+V` or `sc-ui-win.exe`. PNG passes through without transcoding. For a remote JPEG in a plain space, `sc-worker` converts the image to PNG before publication. Encrypted spaces skip that conversion. Windows does not write GIF, WebP or HTML formats back to the clipboard. A rich-text item can still provide plain text.

Automatic paste requires an explicit local activation, a successful clipboard write and a confirmed target window. Conversion or write failure stops the paste, so it cannot silently paste the previous clipboard content. Remote updates alone never send `Ctrl+V`.

### macOS 13+

Both archives use `MACOSX_DEPLOYMENT_TARGET=13.0` and ad-hoc signatures. They are not notarized. If Gatekeeper blocks the first launch, verify the download and its source first. If you trust it, go to **System Settings → Privacy & Security → Security**, find SyncClipboard and choose **Open Anyway**. Follow the confirmation prompt. [Apple's instructions](https://support.apple.com/guide/mac-help/open-a-mac-app-from-an-unknown-developer-mh40616/mac) describe this per-app exception.

The menu-bar app registers `Ctrl+Option+V` and opens the history panel. It checks for an existing daemon, launches `Contents/Helpers/scd` when needed and stops only the daemon it started when the app quits. CI builds x86_64 and cross-compiles arm64 on Intel. Checking the Mach-O architecture, deployment target and signature does not cover runtime behavior on Apple Silicon hardware.

### Android

The release workflow signs `syncclipboard-android-arm64.apk` for direct installation. Local builds and pull requests without signing credentials produce `app-release-unsigned.apk`, which requires signing before installation. With Android Build Tools installed, verify the APK and compare the signer certificate's SHA-256 digest with the official fingerprint below. Ignore case and colon separators.

```sh
"$ANDROID_HOME/build-tools/36.0.0/apksigner" verify --verbose --print-certs syncclipboard-android-arm64.apk
```

`7D:D2:25:12:8B:ED:07:4E:4C:84:F7:2D:65:D1:B9:96:B3:FF:61:28:A2:9B:C1:BD:9E:76:0C:C3:56:B5:A3:BB`

The standard backend provides manual actions through Quick Settings tiles, widgets, sharing and selected text. Automatic background text monitoring requires starting the foreground service and granting Root or Shizuku access. The Rust core supports directories and E2EE, but neither is wired into the Android bridge or UI.

### iOS Shortcuts in plain spaces

Both the issuing desktop and the iPhone need a trusted TLS certificate matching the HTTPS hostname. The default self-signed certificate covers `localhost`. Trusting it alone will not make a LAN IP match. For a phone, use a matching trusted certificate or put an HTTPS reverse proxy with one in front of the bridge. Keep the native clients' pinned server endpoint separate.

On your paired Unix desktop, replace `BASE_URL` with your own trusted server URL. This Bash example reads the device token from the fifth field of the plain profile and uses it only for `POST /v1/devices/bridge-token`.

```bash
BASE_URL=https://clip.example.org
bridge_json=$(
  set -eu
  read -r endpoint space device pin device_token < "${SC_HOME:-$HOME/.syncclip}/device"
  printf 'Authorization: Bearer %s\n' "$device_token" |
    curl -fsS -X POST -H @- "$BASE_URL/v1/devices/bridge-token"
)
```

The private JSON response in `$bridge_json` contains `token` and `device_id`. Transfer only the bridge `token` to Shortcuts. In **Get Contents of URL**, set `Authorization: Bearer <bridge-token>`. Retain `device_id` for revocation with a desktop device token via `POST /v1/devices/{device_id}/revoke`.

- **Upload** with `POST /bridge/v1/clipboard`. Send a raw body of up to 4 MiB with `Content-Type` set to `text/plain` (UTF-8), `image/png`, `image/jpeg`, `image/gif` or `image/webp`. Arbitrary file uploads are unsupported.
- **Read** the current text, image or single file with `GET /bridge/v1/current?format=raw`. Use `GET /bridge/v1/current` for JSON with inline text or a relative `attachment_url`. Use the same bridge token to fetch the attachment.

## Encrypted desktop spaces

Start `sc-server --encrypted` with a fresh data directory. An existing plain space cannot be converted in place. For two LAN clients, replace the sample address and use a separate port if a plain server is already running.

```sh
SC_SERVER_DIR=./private-space SC_LISTEN=0.0.0.0:8766 SC_ENDPOINT=192.168.1.20:8766 \
  SC_PAIR_CODES=2 sc-server --encrypted
```

Set `export SC_HOME="$HOME/.syncclip-private"` in each client terminal. Use a different invitation on each device (`INVITE_A` and `INVITE_B`). The examples use Linux's `systemd-ask-password`. On other desktops, pipe the local passphrase from a password manager through standard input.

**Device A** creates the space. Back up the recovery code offline and send A's `signing=` public key to B over a trusted channel.

```sh
systemd-ask-password 'Local passphrase' | scd vault create "$INVITE_A"
systemd-ask-password 'Local passphrase' | scd vault recovery
```

**Device B** uses that public key as `A_SIGNING` and sends its resulting `device=` ID back to A for confirmation.

```sh
systemd-ask-password 'Local passphrase' | scd vault join "$INVITE_B" "$A_SIGNING"
```

**Device A** verifies the ID and admits B.

```sh
systemd-ask-password 'Local passphrase' | scd vault admit "$B_DEVICE"
```

**On each desktop**, unlock the profile to start its daemon. Use a separate terminal with the same `SC_HOME` for CLI commands.

```sh
systemd-ask-password 'Local passphrase' | scd vault unlock
```

To revoke B, A can run `systemd-ask-password 'Local passphrase' | scd vault revoke "$B_DEVICE"`. This rotates the space key for future content. Previously obtained data and keys remain on the revoked device.

Clients use Ed25519 signatures and HPKE to rotate and distribute space keys. They seal history and queued records locally, encrypt attachments in 64 KiB XChaCha20-Poly1305 chunks and search encrypted history in memory. The server still sees metadata such as device public keys, timestamps and ciphertext lengths. The system clipboard, terminal output and exported files can contain plaintext. Directory sync, the Shortcuts bridge, history edits and worker-based previews are unavailable in encrypted spaces. See [the E2EE design and limits](docs/milestone-5.md).

## Architecture

```mermaid
flowchart LR
    UI["GTK4 / Win32 / AppKit"] <-->|IPC| D["scd"]
    D <-->|jobs| W["sc-worker"]
    D -.->|"--builtin-server"| S["sc-server"]
    D <-->|WSS + HTTPS| S
    A["Android"] <-->|JNI| R["sc-ffi-android"]
    R <-->|WSS + HTTPS| S
    I["iOS Shortcuts"] <-->|HTTPS| S
```

- **Desktop processes.** `scd` runs sync and clipboard integration without a history panel or image codec libraries. On macOS it links system AppKit for `NSPasteboard` and `NSWorkspace`. The native panels share `sc-ui-core`. Swift calls it through `sc-ffi-ui`, which has no database or HTTP client.
- **History.** `sc-core` coordinates local changes and remote events. `sc-client` reconnects and catches up from the server. Plain spaces use SQLite FTS5 for search. Desktop panels talk to the daemon through `sc-ipc` over a Unix domain socket or a Windows named pipe. CI checks the [crate dependency boundaries](.github/scripts/check-dependencies.sh).
- **Media.** The on-demand `sc-worker` handles image conversion, thumbnails and HTML sanitization. It checks pixel dimensions and allocation sizes before decoding. Linux enforces a 256 MiB address-space limit with `RLIMIT_AS` and Windows sets a 256 MiB process memory limit through a Job Object. macOS relies on pre-decode checks and has no corresponding OS hard limit.
- **Android.** Compose is confined to `ui-main`. Native quick actions use `quick-entry`. The share handler detaches a raw file descriptor from `ParcelFileDescriptor`. Rust streams the file into content-addressed storage without buffering the entire file in the Java or JNI heap.
- **Sync.** Pairing pins the server's TLS 1.3 public key using the SPKI SHA-256 digest in the invitation. CBOR events travel over WSS. HTTPS handles BLAKE3-addressed blobs, 2 MiB upload chunks for large files and HTTP Range downloads. The supervised server uses a separate store and can reuse validated local objects on Unix via reflinks or hard links, with a copy fallback.
- **Directories.** `TreeManifest` stores one manifest per directory. The client probes for existing objects in pages of up to 4,096 IDs, skips known subtrees and uploads missing objects. One request to `POST /v1/trees/{root}/plan` returns the closure plan with manifests and leaf IDs. Missing leaf data downloads separately.

## Measurements

### Loopback latency

[Milestone 5](docs/milestone-5.md) measured commit `32f6cef` on Ubuntu 26.04.1 x86_64, Intel Core i9-14900K, Rust 1.101.0 release builds and local ext4. Two clients and a server shared one process and a single-threaded Tokio runtime, using real TCP, TLS 1.3, WSS and HTTPS over `127.0.0.1`. Local CAS sharing was disabled. Each row covers 10 fresh runs with one warm-up and 10 timed transfers per run (100 samples).

| Workload | P50 | P95 | P99 |
| --- | ---: | ---: | ---: |
| Plain short text | 0.982 ms | 1.524 ms | 2.721 ms |
| E2EE short text | 0.928 ms | 1.283 ms | 1.566 ms |
| Plain 3840 × 2160 PNG (1,768,279 bytes) | 44.701 ms | 72.954 ms | 123.766 ms |
| E2EE 8 MiB file | 181.859 ms | 287.697 ms | 310.526 ms |

Text and PNG timing stops when the receiver emits the write event, before the system clipboard write. File timing includes encryption, transfer, decryption and export. The results exclude cross-host network latency and UI rendering. The small difference between text medians does not establish the cost of encryption. [Sorted samples](docs/milestone-5-samples.csv) are available.

### Connected idle RSS on Linux

The same commit ran `scd daemon --mock` or `scd vault unlock --mock` with an empty history and one connection to a separate server. After three idle seconds, the [measurement script](tests/idle.py) sampled `VmRSS` every 250 ms and took the median of 20 samples. Desktop integration, the panel, worker and unlock-time peak are excluded.

| Process | Plain | E2EE |
| --- | ---: | ---: |
| `scd` | **9.60 MiB** | **9.56 MiB** |
| `sc-server` | 8.21 MiB | 8.20 MiB |

### Historical build sizes

These are the local file sizes recorded in Milestone 5 after review fixes. Desktop sizes exclude system libraries. Windows samples were cross-built with MinGW GNU on Linux. Official Windows releases use MSVC. The Android sample was unsigned. Signed APK and archive sizes vary by build.

| Platform | Files | Size |
| --- | --- | ---: |
| Linux x86_64 | `scd` / `sc-server` / `sc-worker` | 9.01 / 6.35 / 2.46 MiB |
| Linux x86_64 | `sc-ui-linux` | 786 KiB |
| Windows x86_64 | `scd.exe` / `sc-server.exe` / `sc-worker.exe` | 6.47 / 5.65 / 2.11 MiB |
| Windows x86_64 | `sc-ui-win.exe` | 635.5 KiB |
| Android arm64 | `app-release-unsigned.apk` | 8.47 MiB |

## Building from source

Use stable Rust, the committed `Cargo.lock` and the repository root as the working directory.

| Platform | Prerequisites | Build |
| --- | --- | --- |
| Linux x86_64 | C compiler, `pkg-config`, GTK 4.8+ development files (`libgtk-4-dev` on Ubuntu) | `cargo build --release --locked -p scd -p sc-worker -p sc-server -p sc-ui-linux` |
| Windows x86_64 | Rust MSVC, Visual Studio C++ Build Tools, PowerShell | `./packaging/windows/build.ps1` |
| macOS 13+ | Xcode, Swift 5.9+, Rust target for the selected architecture | `bash packaging/macos/build.sh` |

The macOS script defaults to `uname -m`. To create both archives under `target/`, run the same packaging entry point used by CI and releases.

```sh
rustup target add x86_64-apple-darwin aarch64-apple-darwin
bash packaging/macos/build.sh x86_64
bash packaging/macos/build.sh arm64
```

**Android arm64** builds on Linux x86_64 require JDK 21, Gradle 9.5.0 and `ANDROID_HOME` pointing to an SDK with platform 36, Build Tools 36.0.0 and NDK 28.2.13676358. For an unsigned build, leave the signing variables unset.

```sh
rustup target add aarch64-linux-android
export ANDROID_NDK_HOME="$ANDROID_HOME/ndk/28.2.13676358"
bash .github/scripts/android-native.sh
bash .github/scripts/build-android.sh
bash .github/scripts/check-android.sh platform/android/app/build/outputs/apk/release/app-release-unsigned.apk
```

For a local signed build, supply `ANDROID_KEYSTORE_PATH`, `ANDROID_KEYSTORE_PASSWORD`, `ANDROID_KEY_ALIAS` and `ANDROID_KEY_PASSWORD` through the environment. Run the same build and verify `app-release.apk` in that directory with `REQUIRE_SIGNED=1`. Keep signing material outside the repository.

## Documentation

- [Architecture](docs/architecture.md) · [Contributing](CONTRIBUTING.md) · [Changelog](CHANGELOG.md) · [Security reporting](SECURITY.md)
- [Core sync](docs/milestone-1.md) · [Media and transfers](docs/milestone-2.md) · [History and panels](docs/milestone-3.md) · [Directories and Android](docs/milestone-4.md) · [E2EE and measurements](docs/milestone-5.md)

## Acknowledgments and license

Inspired by [Jeric-X/SyncClipboard](https://github.com/Jeric-X/SyncClipboard) and [Jeric-X/syncclipboard-mobile](https://github.com/Jeric-X/syncclipboard-mobile). Released under the [MIT License](LICENSE).

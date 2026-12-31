# Contributing to SyncClipboard-rs

## Architecture and dependencies

Read [the architecture notes](docs/architecture.md) before changing crate boundaries. The [dependency check](.github/scripts/check-dependencies.sh) and platform tests cover these constraints.

- Keep `sc-model` independent of the async runtime, database and GUI. Keep the default `sc-ipc` build usable without Tokio.
- Keep history panels and image codecs out of `scd` and `sc-server`. On macOS, `scd` links system AppKit for `NSPasteboard` and `NSWorkspace`. Put image conversion and HTML sanitization in `sc-worker`.
- Keep the macOS `sc-ffi-ui` bridge free of SQLite, HTTP/TLS clients and image decoders. Confine Android Compose dependencies to `ui-main`.
- Preserve the workspace lints, document platform FFI safety invariants and retain the protocol, decompression, directory and image limits. Keep encrypted content out of plaintext storage and worker paths.

## Local verification

Use stable Rust and run the following from the repository root. Linux workspace builds need a C compiler, `pkg-config`, GTK 4.8+ development files and `dbus-daemon` for the session bus tests. On Ubuntu, install `libgtk-4-dev` and `dbus-daemon`. The CLI integration tests look for `sc-worker` next to `scd`, so build it first.

```sh
cargo build --locked -p sc-worker
cargo fmt --all --check
cargo check -p sc-ipc --no-default-features --locked
cargo clippy --workspace --locked --all-targets -- -D warnings
cargo test --workspace --locked
bash .github/scripts/check-dependencies.sh
```

For Linux integration changes, install a JDK and run the C ABI, supervised-server and JVM/JNI smoke tests. The workspace Clippy pass already includes `sc-ui-linux`.

```sh
cargo build --locked -p scd -p sc-worker -p sc-server -p sc-ffi-ui -p sc-ffi-android -p sc-ui-linux
bash tests/ffi-ui.sh
bash tests/builtin.sh
bash tests/ffi-android.sh
```

For GNOME changes, check syntax with Node and report any live session tests separately.

```sh
node --input-type=module --check < platform/gnome-extension/extension.js
```

For macOS changes, use Xcode and the same packaging entry point as CI. Test the menu-bar app on the hardware you have and state which architecture you ran.

```sh
bash .github/scripts/check-macos.sh
rustup target add x86_64-apple-darwin aarch64-apple-darwin
bash packaging/macos/build.sh x86_64
bash packaging/macos/build.sh arm64
```

For Android changes, use the [Android build prerequisites](README.md#building-from-source). Leave signing credentials unset for the PR build. The Gradle script checks the Compose boundary, runs the quick-entry and main UI unit tests, and assembles the release APK.

```sh
rustup target add aarch64-linux-android
export ANDROID_NDK_HOME="$ANDROID_HOME/ndk/28.2.13676358"
bash .github/scripts/android-native.sh
bash .github/scripts/build-android.sh
bash .github/scripts/check-android.sh platform/android/app/build/outputs/apk/release/app-release-unsigned.apk
```

To test signing locally, use a disposable keystore outside the checkout. Set the four signing variables described in the README and rerun the Gradle script. Delete the temporary keystore after the build and check the signed APK.

```sh
REQUIRE_SIGNED=1 bash .github/scripts/check-android.sh platform/android/app/build/outputs/apk/release/app-release.apk
```

## Pull requests

Follow [Conventional Commits](https://www.conventionalcommits.org/). Explain the behavior change and include regression coverage. Report the commands you ran and distinguish cross-builds, simulated environments and device tests. Keep keystores, invitations, device tokens and private clipboard data out of commits and logs.

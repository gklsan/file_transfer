# gklsanTrans

A minimal, cross-platform (Android / Windows / macOS) app for sending files
directly between devices on the same WiFi network — no internet, no cloud
server, no account.

- **Discovery**: UDP broadcast on port `58211` (every ~3s), no mDNS/Bonjour
  dependency.
- **Transfer**: a custom length-prefixed TCP protocol (no HTTP framework) —
  one control connection for the accept/reject handshake, then up to
  *N* parallel data connections (default 4, "quick mode") so multiple files
  move at once instead of one at a time.
- **Security model**: every incoming transfer needs a manual Accept/Reject on
  the receiving device, like AirDrop. There's no transport encryption in v1
  (plain TCP) — fine for trusted home/office WiFi; treat it like AirDrop, not
  like something for open/public networks.
- **Stack**: Tauri 2 + Rust backend, plain HTML/CSS/vanilla JS frontend (no
  framework, no bundler — Tauri's built-in dev/build pipeline serves `src/`
  directly).

---

## 1. Prerequisites

### macOS (building for macOS, or doing any local dev)

- Xcode Command Line Tools: `xcode-select --install`
- Rust via [rustup](https://rustup.rs) (not just the Homebrew `rust`
  formula — rustup is what manages the Android cross-targets below):
  ```bash
  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
  ```
- Node.js 18+ (any recent LTS). Via [nvm](https://github.com/nvm-sh/nvm):
  ```bash
  nvm install 18
  nvm use 18
  ```

### Windows (building for Windows)

- [Rust via rustup](https://rustup.rs) (MSVC toolchain — the installer will
  prompt to install the Visual Studio Build Tools / C++ workload if missing).
- Node.js 18+.
- WebView2 runtime (preinstalled on current Windows 10/11).

macOS **cannot cross-compile a Windows build** — there's no supported
Tauri path for that. Build on an actual Windows machine, or use the
GitHub Actions workflow in this repo (see [§4 CI](#4-ci--releases)).

### Android (building/running the Android app)

1. Rust Android targets:
   ```bash
   rustup target add aarch64-linux-android armv7-linux-androideabi \
     i686-linux-android x86_64-linux-android
   ```
2. Android Studio (or just the SDK command-line tools), then via its SDK
   Manager (or `sdkmanager` on the CLI) install:
   - **NDK (side by side)** — this project was built and tested against
     `27.1.12297006`. Tauri's docs deliberately don't pin a version; if a
     newer NDK is offered, it will very likely still work.
   - **Android SDK Platform 34** and **Build-Tools 34.0.0** (or newer).
   - **Command-line Tools (latest)** — needed for `sdkmanager` itself.
3. Environment variables (add to your shell profile):
   ```bash
   export ANDROID_HOME="$HOME/Library/Android/sdk"          # macOS
   export ANDROID_NDK_HOME="$ANDROID_HOME/ndk/27.1.12297006"
   export JAVA_HOME="/Applications/Android Studio.app/Contents/jbr/Contents/Home"  # macOS
   export PATH="$ANDROID_HOME/platform-tools:$ANDROID_HOME/cmdline-tools/latest/bin:$PATH"
   ```
   On Linux, `ANDROID_HOME` is typically `~/Android/Sdk` and `JAVA_HOME`
   points at Android Studio's bundled `jbr` under its install directory (or
   any JDK 17/21).
4. `npx tauri android init` has already been run for this project (its
   output, `src-tauri/gen/android/`, is committed) — you don't need to
   redo it, just `npm install` and build (see below).

---

## 2. Running locally (dev mode)

```bash
npm install
npm run tauri dev
```

This opens a native window with hot-reload on frontend changes (Rust
changes trigger a recompile + relaunch). Works the same on macOS, Windows,
and Linux.

### Testing discovery/transfer with two instances on one machine

Two instances need separate identities (device name/id) but **don't** need
manually-offset ports — the discovery socket uses `SO_REUSEPORT` so multiple
local instances share port 58211 fine, and the TCP control/data ports are
always OS-assigned. Just build once and run the binary twice with a
different profile env var:

```bash
cargo build --manifest-path src-tauri/Cargo.toml
./src-tauri/target/debug/gklsantrans &
GKLSANTRANS_PROFILE=b ./src-tauri/target/debug/gklsantrans &
```

Each profile gets its own identity file (`identity.json` /
`identity-b.json` under the OS app-data directory), so the two windows show
up as distinct peers to each other within one beacon interval (≤ ~5s).

---

## 3. Building

### macOS

```bash
npm run tauri build -- --target universal-apple-darwin
```
Output: `src-tauri/target/universal-apple-darwin/release/bundle/dmg/*.dmg`
and `.../macos/*.app`.

### Windows (run on Windows)

```powershell
npm run tauri build
```
Output: `src-tauri\target\release\bundle\msi\*.msi` and
`...\nsis\*.exe`.

### Android

**Don't build `--apk --debug` with no target filter** — that produces a
"universal" APK bundling all 4 CPU architectures with unstripped debug
native libraries and no code shrinking, which comes out to **~475MB**.
Always restrict to your phone's architecture with `-t` (almost every phone
made since ~2017 is `aarch64`; check yours under Settings → About phone →
if unsure, `aarch64` is a safe default):

```bash
# Small + directly installable (debug-signed automatically by Gradle):
npx tauri android build --apk --debug -t aarch64   # ~129MB

# Much smaller (release optimizations + R8 shrinking), but UNSIGNED —
# Android refuses to install unsigned APKs, see signing below:
npx tauri android build --apk -t aarch64            # ~6.9MB
```

Output: `src-tauri/gen/android/app/build/outputs/apk/universal/{debug,release}/*.apk`.
Install via `adb install <path-to-apk>`, or copy the file to the phone and
tap it (allow "install from unknown sources" the first time).

**Getting the small release build installable**: a release build has no
signing config by default (only debug builds get auto-signed by Gradle with
`~/.android/debug.keystore`). For your own testing, it's fine to sign the
release APK with that same debug keystore — not valid for Play Store
distribution, but perfectly fine for sideloading to your own device:

```bash
BT=~/Library/Android/sdk/build-tools/34.0.0   # match an installed version
OUT=src-tauri/gen/android/app/build/outputs/apk/universal/release
"$BT/zipalign" -f -p 4 "$OUT/app-universal-release-unsigned.apk" "$OUT/aligned.apk"
"$BT/apksigner" sign --ks ~/.android/debug.keystore --ks-pass pass:android \
  --key-pass pass:android --ks-key-alias androiddebugkey \
  --out "$OUT/gklsanTrans-release-signed.apk" "$OUT/aligned.apk"
rm "$OUT/aligned.apk" "$OUT/aligned.apk.idsig"
```
Result: a ~7MB, installable, release-optimized APK. For an actual Play
Store / public release, generate a real release keystore instead of reusing
the debug one — not set up in this project yet.

**Run it live for development:**
```bash
npx tauri android dev
```
This deploys to a connected device or running emulator and streams logs.

> **Emulator networking limitation**: the Android emulator's default
> networking on macOS/Linux is NAT'd into an isolated subnet — it will
> **not** see real LAN UDP broadcasts from other devices (including your
> host machine). Use the emulator only to confirm the APK installs/launches
> and the UI renders. For actual discovery/transfer testing, install on a
> **physical Android phone on the same WiFi network** as your other test
> device.

---

## 4. Running across real devices

1. Put all devices on the **same WiFi network** (same subnet — most home
   networks are fine; corporate/guest networks sometimes isolate clients
   from each other, which will break discovery).
2. Launch gklsanTrans on each device. They should appear in each other's
   "Nearby devices" list within a few seconds.
3. Click **Send files** on one device, pick files, and the receiving device
   gets an Accept/Reject prompt — nothing transfers until it's accepted.
4. **Settings** (gear icon) lets you rename the device, change the save
   folder (desktop only — Android always saves to the app's own storage,
   no SAF folder picker yet), and toggle **Quick mode** /
   max-parallel-connections (default 4) for how many files transfer
   simultaneously.

If a firewall is active (Windows Defender Firewall, macOS Application
Firewall), you may be prompted to allow gklsanTrans to accept incoming
network connections the first time it runs — allow it, otherwise peers
won't be able to open the control/data TCP connections to you.

---

## 5. CI / Releases

`.github/workflows/build.yml` builds all three platforms on every push to
`main` and on `v*` tags:

- **build-macos** → universal `.dmg` / `.app`
- **build-windows** → `.msi` / `.exe`
- **build-android** → debug-signed `.apk`

Pushing a tag like `v0.1.0` additionally runs the **release** job, which
attaches all three artifacts to a GitHub Release — the easiest way to get a
Windows or Android build without owning that hardware:

```bash
git tag v0.1.0
git push origin v0.1.0
```

For manual/non-tag runs, artifacts are still uploaded per-job and
downloadable from the Actions run page (Actions → the workflow run →
Artifacts section) for 90 days by default.

---

## Troubleshooting

- **`npm install` warns about plaintext HTTP to the npm registry**: that's
  a pre-existing `registry=http://...` entry in your global `~/.npmrc`,
  unrelated to this project. Consider switching it to `https://` at some
  point.
- **Two local instances don't see each other**: check nothing else on the
  machine is already bound to UDP 58211 without `SO_REUSEPORT` support
  (unlikely, but a stale process from a previous run can hold the port —
  `lsof -i :58211` to check), and confirm both processes actually started
  (`ps aux | grep gklsantrans`).
- **Android build fails on NDK/SDK version mismatches**: re-run
  `sdkmanager --list_installed` and make sure the `ndk;<version>` folder
  matches what `ANDROID_NDK_HOME` points at.

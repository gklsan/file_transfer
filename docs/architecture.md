# Architecture

## 1. Overview

Gklsan Wifi Transfer is a peer-to-peer LAN file transfer app, cross-platform via
Tauri 2: one Rust core, three shells (macOS, Windows, Android), a single
vanilla HTML/CSS/JS frontend with no framework or bundler. There is no
server, cloud component, or account of any kind — every device on the same
WiFi network discovers its peers and exchanges files directly with them.

```mermaid
graph TB
    subgraph "Device A"
        UIa[Frontend<br/>HTML/CSS/JS]
        COREa[Tauri Core<br/>Rust]
        UIa <-->|invoke / emit<br/>IPC| COREa
    end

    subgraph "Device B"
        UIb[Frontend<br/>HTML/CSS/JS]
        COREb[Tauri Core<br/>Rust]
        UIb <-->|invoke / emit<br/>IPC| COREb
    end

    COREa <-->|UDP broadcast :58211<br/>discovery beacons| COREb
    COREa <-->|TCP control connection<br/>manifest / accept-reject| COREb
    COREa <-->|TCP data connection(s)<br/>file bytes, up to N parallel| COREb
```

No internet access is involved anywhere in this diagram — discovery is a
local UDP broadcast, transfer is a direct TCP socket between the two LAN
IPs. The `INTERNET` permission Android requires is only needed to open
sockets at all, not because any host outside the LAN is contacted.

## 2. Technology stack

| Layer | Technology |
|---|---|
| Shell / packaging | Tauri 2 (Rust host, OS-native webview) |
| Backend language | Rust (async, Tokio runtime) |
| Frontend | Plain HTML + CSS + vanilla JS, no framework, no bundler |
| IPC | Tauri `invoke` (JS → Rust commands) and `emit`/`listen` (Rust → JS events) |
| Discovery transport | UDP broadcast, custom JSON beacon, port `58211` |
| Transfer transport | Raw TCP, custom length-prefixed JSON + binary framing |
| Android file access | `tauri-plugin-android-fs` (SAF picker, MediaStore public storage) |
| Desktop file access | `tauri-plugin-dialog` (native pickers) + `tokio::fs` |
| Android background execution | Native Kotlin foreground service |
| Persistence | Flat JSON file (`identity.json`) in the OS app-data directory |

## 3. Process & runtime model

Everything runs in a single OS process per device — there is no separate
backend server or daemon. Inside that process:

- The **webview** renders `src/index.html`/`main.js`/`styles.css` and talks
  to Rust exclusively through Tauri's `invoke`/`emit` IPC bridge (see
  [low-level-design.md](./low-level-design.md#7-frontend-ipc-contract) for
  the full command/event contract).
- The **Rust core** runs on a Tokio multi-threaded async runtime
  (`tauri::async_runtime`, backed by Tokio). Three long-lived background
  tasks are spawned at startup (`src-tauri/src/lib.rs`):
  1. the **control listener** (`transfer::start`) — accepts inbound
     transfer requests,
  2. the **discovery beacon/listener/prune loops** (`discovery::spawn`),
  3. plus one short-lived task per active file transfer, spawned on demand.
- On **Android**, a native `TransferForegroundService` (Kotlin) keeps the
  process alive when the app is backgrounded, so the above loops keep
  running and the device stays reachable. See
  [§6](#6-android-background-execution).

```mermaid
graph LR
    subgraph "Rust process (single instance)"
        direction TB
        SETUP[Tauri setup hook] --> CTRL[Control listener task<br/>TCP accept loop]
        SETUP --> DISC[Discovery tasks<br/>beacon / listen / prune loops]
        CTRL -->|per accepted transfer| RECV[receive_files task]
        UI[invoke: send_files] -->|spawn| SEND[run_send task]
        RECV -->|per file| RF[receive_one_file task]
        SEND -->|per file, up to N parallel| SF[send_one_file task]
    end
```

## 4. Module map

```
src-tauri/src/
├── lib.rs         — app bootstrap: plugin registration, command registration, startup tasks
├── commands.rs    — #[tauri::command] functions: the entire JS-facing IPC surface
├── identity.rs    — this device's persisted identity (id, name, save folder)
├── discovery.rs   — UDP beacon broadcast/listen, peer table with TTL pruning
└── transfer.rs    — wire protocol, control/data TCP handling, send/receive logic

src/
├── index.html     — DOM structure (peer list, transfer list, incoming/settings modals)
├── main.js        — all UI logic: rendering, invoke calls, event listeners
└── styles.css      — styling, incl. Android safe-area/touch-target handling

src-tauri/gen/android/app/src/main/java/com/gokul/gklsanwifitransfer/
├── MainActivity.kt              — starts the foreground service, requests notification permission
└── TransferForegroundService.kt — keeps the process alive in the background
```

Each Rust module has a single, non-overlapping responsibility:
`identity` owns *who am I*, `discovery` owns *who else is here*, `transfer`
owns *how do bytes move*, and `commands` is purely a thin translation layer
between the JS world and the other three — it holds no logic of its own
beyond argument validation and platform branching for file I/O.

## 5. Network architecture

| Purpose | Transport | Port | Direction |
|---|---|---|---|
| Peer discovery | UDP broadcast | `58211` (fixed) | Every device broadcasts + listens |
| Transfer control (manifest, accept/reject) | TCP | OS-assigned, advertised in the beacon | Sender → Receiver |
| Transfer data (file bytes) | TCP | OS-assigned, advertised in the accept decision | Sender → Receiver |

Both TCP listeners bind to port `0` (OS picks a free port), and the chosen
port is communicated to the other side dynamically — the discovery beacon
carries the control port, and the accept decision carries the data port.
This avoids any fixed-port collision risk and needs no port-forwarding
configuration, since it only ever operates within one LAN segment.

Discovery deliberately does **not** use mDNS/Bonjour/DNS-SD — it's a
flat, dependency-free UDP broadcast to the subnet's directed-broadcast
address (plus the global `255.255.255.255` as a fallback), which is more
reliable on Android than mDNS resolution in practice and requires no extra
system service.

## 6. Android background execution

Android aggressively suspends/kills processes that are no longer in the
foreground, which would otherwise stop the discovery and transfer TCP
listeners as soon as the user switches away. `TransferForegroundService`
solves this the only way Android supports: a genuine foreground service
with a persistent (low-priority, silent) notification, started from
`MainActivity.onCreate` and stopped when the service observes
`onTaskRemoved` (the user swiping the app out of Recents).

```mermaid
sequenceDiagram
    participant User
    participant Activity as MainActivity
    participant Service as TransferForegroundService
    participant Rust as Rust core (Tokio tasks)

    User->>Activity: Launch app
    Activity->>Service: startForegroundService()
    Service->>Service: createNotificationChannel() + startForeground()
    Note over Rust: Discovery + control listener already running,<br/>now protected from being killed
    User->>Activity: Switch to another app / lock screen
    Note over Rust: Loops keep running — service holds the process alive
    User->>Activity: Swipe app away from Recents
    Activity--xService: onTaskRemoved()
    Service->>Service: stopForeground() + stopSelf()
```

No Rust-to-Kotlin bridge is needed for this — the service's lifetime is
tied purely to the Activity/task lifecycle, not to individual transfers,
which keeps the design simple: the app is either "running" (listeners
alive, notification shown) or "closed" (nothing running), with no
intermediate states to synchronize between Rust and Kotlin.

## 7. Platform variation points

Only a few things differ meaningfully across platforms; the protocol,
discovery, and UI code are identical everywhere.

| Concern | Desktop (macOS / Windows) | Android | iOS |
|---|---|---|---|
| Picking files to send | `tauri-plugin-dialog` native file picker → real filesystem paths | `tauri-plugin-android-fs` SAF picker → `content://` URIs, opened via the plugin's file-descriptor resolution | `tauri-plugin-dialog` file picker (single files); folder-send not wired up (no mobile folder picker) |
| Saving received files | User-configurable folder (`tokio::fs`, default `~/Downloads/gklsan_wifi_transfer`) | Always the public **Downloads** directory via MediaStore (`PublicStorage::create_new_file_with_pending` / `open_file_writable` / `set_pending`), so files are visible in the Files/Downloads app | App sandbox (`app_data_dir/received`, plain `tokio::fs`); no Files-app integration yet |
| Staying alive in the background | OS keeps the process running while the app window exists | Foreground service required (§6) | Not addressed yet (iOS suspends background sockets) |

iOS support is **scaffolded** (`src-tauri/gen/apple/`, builds + runs) but the
mobile file-handling paths above are stubs — `pick_folder` / `pick_folder_files`
return empty on iOS (`commands.rs`), and background operation is unimplemented.

See [low-level-design.md](./low-level-design.md) for the exact functions
and data types behind each of these.

## 8. Security model

- **Trust boundary is the LAN.** There is no authentication, pairing, or
  transport encryption — the wire protocol is plain JSON over plain TCP.
  This is an explicit, documented tradeoff (see README), acceptable for
  trusted home/office networks, in the same threat model as AirDrop's
  "everyone on this network can see me" default.
- **Every incoming transfer requires a manual Accept/Reject** on the
  receiving device before any file bytes are sent — a sender can never
  write to a receiver's disk without that explicit action.
- **Filename sanitization on receive**: the receiver strips any directory
  components from the sender-supplied file name (`Path::file_name()`)
  before constructing the destination path, preventing path traversal via
  a malicious `../../etc/passwd`-style name in the file header.
- **No persistent pairing/allowlist** — every transfer is decided
  independently; there's no "trust this device forever" state.

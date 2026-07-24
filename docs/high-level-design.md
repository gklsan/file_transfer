# High-Level Design

See [architecture.md](./architecture.md) for the system/component view this
document builds on, and [low-level-design.md](./low-level-design.md) for
implementation-level detail (wire formats, function signatures, sequence
diagrams).

## 1. Purpose

Let a user send files from one of their devices to another, directly, over
WiFi, with no setup — no account, no server, no internet, no pairing code.
Open the app on two devices on the same network and they can immediately
see and send to each other.

## 2. Goals

- **Zero configuration.** No accounts, no server, no manual IP entry.
- **No internet dependency.** Must work with mobile data off and no ISP
  behind the WiFi router — LAN-only.
- **Cross-platform.** One codebase, one protocol, running identically on
  macOS, Windows, and Android.
- **Explicit consent.** The receiving user always sees what's incoming and
  must accept it before anything is written to their device.
- **Reasonable throughput on a LAN** without requiring the user to
  understand or tune anything (see [§6](#6-non-functional-requirements)
  for what "reasonable" means here).

## 3. Non-goals

- **Internet/relay transfer** (sending to a device not on the same LAN) —
  explicitly out of scope; this is a LAN-only tool.
- **Transport encryption / authentication** — v1 trusts the LAN itself as
  the security boundary (see [architecture.md §8](./architecture.md#8-security-model)).
  Encryption could be layered in later without changing the rest of the
  design, but isn't part of the current scope.
- **Resumable/paused transfers** — a failed or interrupted transfer must be
  restarted from scratch; there's no partial-transfer resume protocol.
- **Transfer history / persistence** — the transfer list is in-memory UI
  state only, cleared on app restart.

## 4. Functional overview

| Capability | Description |
|---|---|
| Peer discovery | Devices broadcast a small identity beacon (name, id, platform, port) every 3s over UDP and maintain a live list of peers seen in the last 10s. |
| Send files | Pick one or more files (native picker), the receiving device is notified with names + total size, and nothing moves until it's accepted. |
| Receive files | An Accept/Reject prompt shows sender name, file list, and total size. Accepting starts the transfer immediately into the platform's save location. |
| Quick mode | Optional parallel transfer of up to *N* files at once (default 4) instead of one at a time, when sending multiple files. |
| Device identity | A persisted, user-editable device name shown to peers; a stable device id generated once. |
| Local network visibility | The user's own LAN IP address(es) are shown next to their device name, so they can confirm which network they're discoverable on. |
| Settings | Rename device, choose save folder (desktop only), toggle quick mode / max parallel connections. |
| Background operation | Discovery and transfer keep working while the app isn't in the foreground (Android: via a foreground service; see architecture.md §6). |

## 5. Primary workflows (high level)

### 5.1 Discovery

Every device continuously broadcasts "I exist, here's my name and where to
reach me" and listens for the same from others, maintaining a rolling list
that expires entries not re-heard within 10 seconds. This is symmetric and
connectionless — there's no client/server distinction between two
Gklsan Wifi Transfer instances.

### 5.2 Send

1. User picks a peer from the discovered list and picks files.
2. The sender opens a control connection to that peer and sends a
   manifest (file names + sizes, sender's name).
3. The receiving device shows an Accept/Reject prompt; nothing happens
   until the user responds.
4. If accepted, the sender opens one (or several, under quick mode) data
   connections and streams the file bytes, with live progress reported
   back to both UIs.
5. Once every file finishes, both sides mark the transfer complete.

### 5.3 Receive

Mirror of send from the other device's perspective: an incoming request
surfaces as a modal with sender identity and file list/sizes; accepting
triggers the receive path (platform-specific storage target — see
architecture.md §7), rejecting just closes the request with no data
exchanged.

### 5.4 Background operation

The discovery and control listeners are always running while the app
process is alive, independent of whether any transfer is in progress —
this is what lets a device receive an unsolicited incoming request at any
time, not just while the app is in the foreground. On Android this
requires the app to hold a foreground service (see architecture.md §6);
on desktop, the OS doesn't need any special handling as long as the
process is running.

## 6. Non-functional requirements

- **Performance.** LAN transfer should saturate whatever the slowest link
  in the path allows (WiFi radio, USB tethering, etc.) as closely as
  software can manage: large I/O buffers, `TCP_NODELAY`, and parallel
  connections for multi-file batches. Realistic expectations matter here —
  wired gigabit Ethernet can approach ~110MB/s; typical WiFi, especially
  with a phone as an endpoint, is more often 10–40MB/s, occasionally more
  on excellent WiFi 6/6E links. The software does not artificially cap
  throughput below what the radio/link can sustain, but it also can't
  exceed that physical ceiling.
- **Portability.** Every user-visible feature must work identically on
  macOS, Windows, and Android from one shared Rust core and one shared
  frontend; only file-picking and file-saving are platform-branched, and
  only where the OS leaves no alternative (see architecture.md §7).
- **Resilience to no internet.** All functional paths must work with the
  device's internet/mobile data fully disabled — verified by design,
  since neither discovery nor transfer ever construct a socket to
  anything outside the LAN.
- **Low friction.** No setup screens, logins, or pairing flows before two
  devices can see each other.

## 7. Module responsibilities (summary)

| Module | Owns |
|---|---|
| `identity.rs` | This device's persisted id/name/save-folder |
| `discovery.rs` | Beacon broadcast/listen, live peer table with TTL |
| `transfer.rs` | Wire protocol, control/data connections, send & receive logic, platform-specific file I/O |
| `commands.rs` | The JS-facing IPC surface — thin glue, no independent logic |
| `lib.rs` | App bootstrap: plugin/command registration, startup tasks |
| `main.js` / `index.html` / `styles.css` | All UI: rendering, state, event wiring |
| `MainActivity.kt` / `TransferForegroundService.kt` | Android-only: background execution |

Full detail for each is in [low-level-design.md](./low-level-design.md).

## 8. Key design decisions & rationale

| Decision | Rationale |
|---|---|
| UDP broadcast instead of mDNS/Bonjour | No extra system service dependency; more reliable in practice on Android, where mDNS resolution can be flaky across app sandboxes. |
| Custom length-prefixed JSON protocol instead of HTTP | Avoids pulling in an HTTP server/client stack for a handful of small, fixed messages; keeps the binary small (relevant for the Android APK). |
| Manual Accept/Reject on every transfer | Matches user expectations from AirDrop-like tools; prevents any silent/background write to the receiver's storage. |
| OS-assigned (port `0`) TCP ports, advertised dynamically | No fixed-port collision risk, no port-forwarding/configuration burden — safe for a LAN-only, zero-config tool. |
| Android saves always go to public Downloads via MediaStore | Files saved to the app's private storage are invisible in the Files/Downloads app — this was a real bug (see git history) fixed by switching to MediaStore-backed public storage. |
| Android foreground service tied to app lifetime, not per-transfer | Keeps the design simple (two states: running/closed) and matches user expectation — the device should be able to receive an unsolicited transfer at any time the app is open, not only mid-transfer. |
| No transport encryption in v1 | Explicit scope decision to keep the protocol simple; the trust boundary is the LAN itself, documented clearly rather than implied. |

## 9. Known limitations

- No resumable transfers — any interruption requires restarting from
  scratch.
- No transport encryption/authentication beyond the manual accept prompt.
- No transfer history persisted across app restarts.
- Single TCP stream per file caps per-file throughput below what
  multi-connection chunked transfer could theoretically achieve on very
  fast links; only multi-*file* batches parallelize today (quick mode).

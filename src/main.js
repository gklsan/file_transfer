const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

const peers = new Map(); // deviceId -> peer
const transfers = new Map(); // transferId -> { direction, peerLabel, status, files: Map<name, {size, bytesDone, status}> }
let pendingIncoming = null;

const el = (id) => document.getElementById(id);

function formatBytes(n) {
  if (n == null || Number.isNaN(n)) return "";
  if (n < 1024) return `${n} B`;
  const units = ["KB", "MB", "GB", "TB"];
  let v = n / 1024;
  let i = 0;
  while (v >= 1024 && i < units.length - 1) {
    v /= 1024;
    i += 1;
  }
  return `${v.toFixed(1)} ${units[i]}`;
}

// ---- Peers -----------------------------------------------------------

function renderPeers() {
  const list = el("peer-list");
  const empty = el("peer-empty");
  const count = el("peer-count");
  list.innerHTML = "";

  const values = Array.from(peers.values());
  count.textContent = values.length === 0 ? "searching…" : `${values.length} found`;
  empty.style.display = values.length === 0 ? "block" : "none";

  for (const peer of values) {
    const li = document.createElement("li");
    li.className = "peer-card";
    li.innerHTML = `
      <div class="peer-meta">
        <span class="peer-name"></span>
        <span class="peer-platform"></span>
      </div>
      <button class="btn btn-primary">Send files</button>
    `;
    li.querySelector(".peer-name").textContent = peer.deviceName;
    li.querySelector(".peer-platform").textContent = peer.platform;
    li.querySelector("button").addEventListener("click", () => sendFilesTo(peer));
    list.appendChild(li);
  }
}

async function refreshPeers() {
  const list = await invoke("list_peers");
  peers.clear();
  for (const p of list) peers.set(p.deviceId, p);
  renderPeers();
}

// ---- Transfers ---------------------------------------------------------

function ensureTransferGroup(transferId, defaults) {
  let group = transfers.get(transferId);
  if (!group) {
    group = { direction: defaults.direction, peerLabel: defaults.peerLabel, status: defaults.status, files: new Map() };
    transfers.set(transferId, group);
  }
  return group;
}

function renderTransfers() {
  const list = el("transfer-list");
  const empty = el("transfer-empty");
  list.innerHTML = "";

  const groups = Array.from(transfers.entries()).reverse();
  empty.style.display = groups.length === 0 ? "block" : "none";

  for (const [transferId, group] of groups) {
    const wrap = document.createElement("div");
    wrap.className = "transfer-group";

    const arrow = group.direction === "out" ? "→" : "←";
    wrap.innerHTML = `
      <div class="transfer-group-header">
        <span>${arrow} ${group.peerLabel}</span>
        <span class="transfer-group-status"></span>
      </div>
    `;
    wrap.querySelector(".transfer-group-status").textContent = group.status;

    for (const [fileName, file] of group.files) {
      const pct = file.size ? Math.min(100, Math.round((file.bytesDone / file.size) * 100)) : 0;
      const row = document.createElement("div");
      row.className = "file-row";
      row.innerHTML = `
        <span class="file-row-name"></span>
        <span class="file-row-pct"></span>
        <div class="progress-track"><div class="progress-fill"></div></div>
      `;
      row.querySelector(".file-row-name").textContent = fileName;
      row.querySelector(".file-row-pct").textContent =
        file.status === "error" ? "error" : `${pct}% · ${formatBytes(file.bytesDone)} / ${formatBytes(file.size)}`;
      const fill = row.querySelector(".progress-fill");
      fill.style.width = `${pct}%`;
      if (file.status === "done") fill.classList.add("done");
      if (file.status === "error") fill.classList.add("error");
      wrap.appendChild(row);
    }

    list.appendChild(wrap);
  }
}

async function sendFilesTo(peer) {
  const files = await invoke("pick_files");
  if (!files || files.length === 0) return;

  let transferId;
  try {
    transferId = await invoke("send_files", { peerId: peer.deviceId, files });
  } catch (err) {
    alert(`Couldn't start transfer: ${err}`);
    return;
  }
  const group = ensureTransferGroup(transferId, {
    direction: "out",
    peerLabel: peer.deviceName,
    status: "Waiting for accept…",
  });
  for (const f of files) {
    group.files.set(f.name, { size: 0, bytesDone: 0, status: "active" });
  }
  renderTransfers();
}

// ---- Incoming request modal --------------------------------------------

function showIncomingModal(payload) {
  pendingIncoming = payload;
  el("incoming-from").textContent = payload.fromDeviceName;
  const list = el("incoming-file-list");
  list.innerHTML = "";
  for (const f of payload.files) {
    const li = document.createElement("li");
    li.textContent = `${f.name} (${formatBytes(f.size)})`;
    list.appendChild(li);
  }
  el("incoming-total").textContent = `Total: ${formatBytes(payload.totalSize)}`;
  el("incoming-overlay").classList.remove("hidden");
}

function hideIncomingModal() {
  el("incoming-overlay").classList.add("hidden");
  pendingIncoming = null;
}

async function respondIncoming(accept) {
  if (!pendingIncoming) return;
  const { transferId, fromDeviceName, files } = pendingIncoming;
  try {
    await invoke("respond_to_transfer", { transferId, accept });
  } catch (err) {
    hideIncomingModal();
    alert(`Couldn't respond to transfer: ${err}`);
    return;
  }
  if (accept) {
    const group = ensureTransferGroup(transferId, {
      direction: "in",
      peerLabel: fromDeviceName,
      status: "Receiving…",
    });
    for (const f of files) {
      group.files.set(f.name, { size: f.size, bytesDone: 0, status: "active" });
    }
  }
  renderTransfers();
  hideIncomingModal();
}

// ---- Settings ------------------------------------------------------------

async function openSettings() {
  const identity = await invoke("get_identity");
  const quickMode = await invoke("get_quick_mode");
  el("settings-device-name").value = identity.deviceName;
  el("settings-save-folder").value = identity.saveFolder;
  el("settings-quick-mode").checked = quickMode.enabled;
  el("settings-max-parallel").value = quickMode.maxParallel;
  el("settings-overlay").classList.remove("hidden");
}

function closeSettings() {
  el("settings-overlay").classList.add("hidden");
}

async function applyDeviceName() {
  const name = el("settings-device-name").value.trim();
  if (!name) return;
  await invoke("set_device_name", { name });
  el("device-name-label").textContent = name;
}

async function applyQuickMode() {
  const enabled = el("settings-quick-mode").checked;
  const maxParallel = Math.max(1, parseInt(el("settings-max-parallel").value, 10) || 1);
  await invoke("set_quick_mode", { enabled, maxParallel });
}

// ---- Event wiring ----------------------------------------------------

async function onTransferProgress(payload) {
  const { transferId, fileName, bytesDone, totalBytes } = payload;
  const group = transfers.get(transferId);
  if (!group) return;
  const file = group.files.get(fileName) || { status: "active" };
  file.size = totalBytes;
  file.bytesDone = bytesDone;
  if (file.status !== "error") file.status = bytesDone >= totalBytes ? "done" : "active";
  group.files.set(fileName, file);
  if (group.status === "Waiting for accept…") group.status = "Sending…";
  renderTransfers();
}

function onTransferComplete(payload) {
  const group = transfers.get(payload.transferId);
  if (!group) return;
  const file = group.files.get(payload.fileName);
  if (file) {
    file.status = "done";
    file.bytesDone = file.size;
  }
  renderTransfers();
}

function onTransferDecision(payload) {
  const group = transfers.get(payload.transferId);
  if (!group) return;
  group.status = payload.accepted ? "Sending…" : "Rejected";
  renderTransfers();
}

function onTransferBatchComplete(payload) {
  const group = transfers.get(payload.transferId);
  if (!group) return;
  group.status = "Complete";
  renderTransfers();
}

function onTransferError(payload) {
  const group = transfers.get(payload.transferId);
  if (!group) return;
  if (payload.fileName) {
    const file = group.files.get(payload.fileName) || { status: "error", bytesDone: 0, size: 0 };
    file.status = "error";
    group.files.set(payload.fileName, file);
  } else {
    group.status = `Error: ${payload.message}`;
  }
  renderTransfers();
}

window.addEventListener("DOMContentLoaded", async () => {
  const identity = await invoke("get_identity");
  el("device-name-label").textContent = identity.deviceName;

  const localIps = await invoke("get_local_ips");
  el("device-ip-label").textContent = localIps.join(", ");

  if (identity.isAndroid) {
    document.body.classList.add("platform-android");
    // Android has no folder picker; received files always go to Downloads (see get_identity).
    el("settings-choose-folder").style.display = "none";
  }

  await refreshPeers();

  listen("peers-updated", (evt) => {
    peers.clear();
    for (const p of evt.payload) peers.set(p.deviceId, p);
    renderPeers();
  });

  listen("incoming-transfer-request", (evt) => showIncomingModal(evt.payload));
  listen("transfer-decision", (evt) => onTransferDecision(evt.payload));
  listen("transfer-progress", (evt) => onTransferProgress(evt.payload));
  listen("transfer-complete", (evt) => onTransferComplete(evt.payload));
  listen("transfer-batch-complete", (evt) => onTransferBatchComplete(evt.payload));
  listen("transfer-error", (evt) => onTransferError(evt.payload));

  el("settings-btn").addEventListener("click", openSettings);
  el("settings-close").addEventListener("click", () => {
    applyDeviceName();
    closeSettings();
  });
  el("settings-device-name").addEventListener("change", applyDeviceName);
  el("settings-quick-mode").addEventListener("change", applyQuickMode);
  el("settings-max-parallel").addEventListener("change", applyQuickMode);
  el("settings-choose-folder").addEventListener("click", async () => {
    const folder = await invoke("pick_folder");
    if (folder) {
      el("settings-save-folder").value = folder;
      await invoke("set_save_folder", { path: folder });
    }
  });

  el("incoming-accept").addEventListener("click", () => respondIncoming(true));
  el("incoming-reject").addEventListener("click", () => respondIncoming(false));
});

// AB Download Manager (Rust edition) UI.
// Security: never use innerHTML with data; all text goes through textContent.
"use strict";

const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;

const $ = (id) => document.getElementById(id);
const el = (tag, cls, text) => {
  const e = document.createElement(tag);
  if (cls) e.className = cls;
  if (text != null) e.textContent = text;
  return e;
};

// ------------------------------------------------------------------ state

const state = {
  downloads: new Map(), // id -> snapshot
  queues: [],
  settings: null,
  filter: "all",
  queueFilter: null,
  categoryFilter: null,
  search: "",
  selected: new Set(),
  lastClicked: null,
  sort: { key: "date", asc: false },
  incoming: [],
};

// ------------------------------------------------------------------ formatting

function fmtBytes(n) {
  if (n == null) return "—";
  const u = ["B", "KB", "MB", "GB", "TB"];
  let i = 0;
  let v = n;
  while (v >= 1024 && i < u.length - 1) { v /= 1024; i++; }
  return `${v.toFixed(i === 0 ? 0 : v < 10 ? 2 : 1)} ${u[i]}`;
}
const fmtSpeed = (n) => (n > 0 ? `${fmtBytes(n)}/s` : "");
function fmtEta(s) {
  if (s == null) return "";
  if (s < 60) return `${s}s`;
  if (s < 3600) return `${Math.floor(s / 60)}m ${s % 60}s`;
  const h = Math.floor(s / 3600);
  return h > 99 ? "∞" : `${h}h ${Math.floor((s % 3600) / 60)}m`;
}
const fmtDate = (ms) => new Date(ms).toLocaleString(undefined, { dateStyle: "short", timeStyle: "short" });
const statusText = { Added: "Added", Paused: "Paused", Downloading: "Downloading", Completed: "Completed", Error: "Failed" };
const extOf = (name) => { const i = name.lastIndexOf("."); return i > 0 && name.length - i <= 6 ? name.slice(i + 1) : "file"; };
const progressOf = (d) =>
  d.status === "Completed" ? 1
  : d.segments && d.segments[1] ? Math.min(1, d.segments[0] / d.segments[1])
  : d.content_length ? Math.min(1, d.downloaded / d.content_length) : 0;

let toastTimer;
function toast(msg, isError = false) {
  const t = $("toast");
  t.textContent = msg;
  t.classList.toggle("error", isError);
  t.classList.remove("hidden");
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => t.classList.add("hidden"), isError ? 5000 : 2500);
}

async function call(cmd, args) {
  try {
    return await invoke(cmd, args);
  } catch (e) {
    toast(String(e), true);
    throw e;
  }
}

// ------------------------------------------------------------------ filtering & table

function categoryOf(name) {
  const ext = (name.includes(".") ? name.split(".").pop() : "").toLowerCase();
  return (state.settings?.categories ?? []).find((c) => c.extensions.includes(ext))?.name ?? null;
}

// The default folder means "let the app decide" (category sub-folders apply).
function chosenFolder(value) {
  const v = value.trim();
  return !v || v === state.settings?.default_folder ? null : v;
}

function matches(d) {
  if (state.queueFilter != null && d.queue_id !== state.queueFilter) return false;
  if (state.categoryFilter != null && categoryOf(d.name) !== state.categoryFilter) return false;
  switch (state.filter) {
    case "active": if (d.status !== "Downloading") return false; break;
    case "unfinished": if (d.status === "Completed") return false; break;
    case "completed": if (d.status !== "Completed") return false; break;
    case "error": if (d.status !== "Error") return false; break;
  }
  if (state.search && ![d.name, d.link, d.folder].some((s) => s.toLowerCase().includes(state.search))) return false;
  return true;
}

function sorted(list) {
  const { key, asc } = state.sort;
  const val = {
    name: (d) => d.name.toLowerCase(),
    size: (d) => d.content_length ?? -1,
    progress: progressOf,
    speed: (d) => d.speed,
    status: (d) => d.status,
    date: (d) => d.date_added,
  }[key];
  return list.sort((a, b) => {
    const x = val(a), y = val(b);
    return (x < y ? -1 : x > y ? 1 : 0) * (asc ? 1 : -1);
  });
}

const rowCache = new Map(); // id -> tr

function buildRow(d) {
  const tr = el("tr");
  tr.dataset.id = d.id;
  const name = el("td");
  const nc = el("div", "name-cell");
  nc.append(el("span", "ext"), el("span", "ellipsis"));
  name.append(nc);
  const prog = el("td");
  const pw = el("div", "progress");
  const bar = el("div", "bar");
  bar.append(el("i"));
  pw.append(bar, el("span", "pct"));
  prog.append(pw);
  tr.append(name, el("td"), prog, el("td"), el("td"), el("td"), el("td"));
  return tr;
}

function updateRow(tr, d) {
  const [name, size, prog, speed, eta, status, date] = tr.children;
  name.querySelector(".ext").textContent = d.kind === "Torrent" && (d.torrent?.files ?? 0) > 1 ? "torrent" : extOf(d.name);
  const n = name.querySelector(".ellipsis");
  n.textContent = d.name;
  n.title = d.name;
  size.textContent = d.content_length != null ? fmtBytes(d.content_length) : d.downloaded ? fmtBytes(d.downloaded) : "—";
  const p = progressOf(d);
  const bar = prog.querySelector(".bar");
  bar.firstChild.style.width = `${(p * 100).toFixed(1)}%`;
  bar.className = "bar" + (d.status === "Completed" ? " done" : d.status === "Error" ? " err" : d.status === "Paused" ? " paused" : "");
  prog.querySelector(".pct").textContent = d.content_length || d.segments || d.status === "Completed" ? `${Math.floor(p * 100)}%` : "";
  speed.textContent = d.status === "Downloading" ? fmtSpeed(d.speed) : "";
  eta.textContent = d.status === "Downloading" ? fmtEta(d.eta_seconds) : "";
  status.textContent = d.scanning ? "Scanning…"
    : d.torrent?.checking ? "Checking…"
    : d.torrent?.seeding ? "Seeding"
    : statusText[d.status] ?? d.status;
  status.className = `status-${d.status}`;
  status.title = d.error ?? "";
  date.textContent = fmtDate(d.date_added);
  tr.classList.toggle("selected", state.selected.has(d.id));
}

function render() {
  const tbody = $("rows");
  const list = sorted([...state.downloads.values()].filter(matches));
  const wanted = new Set(list.map((d) => d.id));
  for (const [id, tr] of rowCache) {
    if (!state.downloads.has(id)) rowCache.delete(id);
    else if (!wanted.has(id)) tr.remove();
  }
  let prev = null;
  for (const d of list) {
    let tr = rowCache.get(d.id);
    if (!tr) { tr = buildRow(d); rowCache.set(d.id, tr); }
    updateRow(tr, d);
    const expectedPos = prev ? prev.nextSibling : tbody.firstChild;
    if (expectedPos !== tr) tbody.insertBefore(tr, expectedPos);
    prev = tr;
  }
  while (prev && prev.nextSibling) prev.nextSibling.remove();
  if (!prev) tbody.replaceChildren();
  $("empty").classList.toggle("hidden", list.length > 0);
  const searching = !!state.search && state.downloads.size > 0;
  $("empty-default").classList.toggle("hidden", searching);
  $("empty-search").classList.toggle("hidden", !searching);
  $("empty-search-text").textContent = `No downloads match "${$("search").value.trim()}".`;
  for (const id of [...state.selected]) if (!state.downloads.has(id)) state.selected.delete(id);
  renderCounts();
  renderToolbar();
  renderDetails();
  renderStatusbar();
  document.querySelectorAll("thead th").forEach((th) => {
    th.classList.toggle("sorted", th.dataset.sort === state.sort.key);
    th.classList.toggle("asc", state.sort.asc);
  });
}

let renderPending = false;
function scheduleRender() {
  if (renderPending) return;
  renderPending = true;
  requestAnimationFrame(() => { renderPending = false; render(); });
}

function renderCounts() {
  const all = [...state.downloads.values()];
  const counts = {
    all: all.length,
    active: all.filter((d) => d.status === "Downloading").length,
    unfinished: all.filter((d) => d.status !== "Completed").length,
    completed: all.filter((d) => d.status === "Completed").length,
    error: all.filter((d) => d.status === "Error").length,
  };
  document.querySelectorAll("#filters li").forEach((li) => {
    li.querySelector(".count").textContent = counts[li.dataset.filter] || "";
    li.classList.toggle("active", state.queueFilter == null && state.categoryFilter == null && li.dataset.filter === state.filter);
  });
  const ul = $("queues");
  ul.replaceChildren();
  for (const q of state.queues) {
    const li = el("li");
    li.classList.toggle("active", state.queueFilter === q.id);
    const dot = el("span", "q-dot" + (q.active ? " on" : ""));
    dot.title = q.active ? "Running" : "Stopped";
    const edit = el("button", "mini q-edit", "✎");
    edit.title = "Edit queue";
    edit.addEventListener("click", (e) => { e.stopPropagation(); openQueueDialog(q); });
    const sch = q.schedule;
    const badge = sch && (sch.start_enabled || sch.stop_enabled) ? el("span", "sched-badge", "⏰") : null;
    if (badge) badge.title = scheduleText(sch);
    li.append(dot, el("span", "ellipsis", q.name), el("span", "count", String(all.filter((d) => d.queue_id === q.id).length || "")), edit);
    if (badge) li.insertBefore(badge, li.children[2]);
    li.addEventListener("click", () => { state.queueFilter = q.id; state.categoryFilter = null; state.filter = "all"; render(); });
    ul.append(li);
  }
  const cats = $("categories");
  cats.replaceChildren();
  for (const c of state.settings?.categories ?? []) {
    const n = all.filter((d) => categoryOf(d.name) === c.name).length;
    const li = el("li");
    li.classList.toggle("active", state.categoryFilter === c.name);
    li.append(el("span", "ellipsis", c.name), el("span", "count", n ? String(n) : ""));
    li.addEventListener("click", () => { state.categoryFilter = c.name; state.queueFilter = null; state.filter = "all"; render(); });
    cats.append(li);
  }
}

function selectedDownloads() {
  return [...state.selected].map((id) => state.downloads.get(id)).filter(Boolean);
}

function currentQueue() {
  const id = state.queueFilter ?? 0;
  return state.queues.find((q) => q.id === id);
}

function renderToolbar() {
  const sel = selectedDownloads();
  $("btn-resume").disabled = !sel.some((d) => d.status !== "Downloading" && d.status !== "Completed");
  $("btn-pause").disabled = !sel.some((d) => d.status === "Downloading" || d.status === "Added");
  $("btn-delete").disabled = sel.length === 0;
  const q = currentQueue();
  const btn = $("btn-queue-toggle");
  btn.disabled = !q;
  btn.textContent = q ? (q.active ? `■ Stop "${q.name}"` : `▶ Start "${q.name}"`) : "▶ Start queue";
}

function renderDetails() {
  const sel = selectedDownloads();
  const box = $("details");
  if (sel.length !== 1) { box.classList.add("hidden"); return; }
  const d = sel[0];
  box.classList.remove("hidden");
  if (box.dataset.id !== String(d.id)) {
    box.dataset.id = d.id;
    $("d-connections").value = d.connections;
    $("d-limit").value = Math.round(d.speed_limit / 1024);
    fillQueueSelect($("d-queue"), d.queue_id);
  }
  $("d-name").textContent = d.name;
  $("d-link").textContent = d.link;
  $("d-link").title = d.link;
  const path = `${d.folder}${d.folder.endsWith("\\") || d.folder.endsWith("/") ? "" : navigator.userAgent.includes("Windows") ? "\\" : "/"}${d.name}`;
  $("d-path").textContent = path;
  $("d-path").title = path;
  if (d.kind === "Hls") $("d-resume").textContent = "Yes (video stream, finished pieces are kept)";
  else if (d.kind === "Torrent") $("d-resume").textContent = "Yes (pieces already on disk are checked and kept)";
  else $("d-resume").textContent = d.resume_support == null ? "Unknown until started" : d.resume_support ? "Yes" : "No (restarts from the beginning)";
  $("d-active").textContent = d.status === "Downloading" ? `${d.active_connections} active` : "";
  if (d.torrent) {
    const t = d.torrent;
    const live = d.status === "Downloading" || t.seeding;
    $("d-active").textContent = [
      live ? `${t.peers} peers` : "",
      live ? `↑ ${fmtSpeed(t.upload_speed) || "0 B/s"}` : "",
      `uploaded ${fmtBytes(t.uploaded)}`,
      t.seeding ? "sharing with others" : "",
    ].filter(Boolean).join(" · ");
  }
  if (d.segments) $("d-active").textContent += `${$("d-active").textContent ? " · " : ""}${d.segments[0]} / ${d.segments[1]} video pieces`;
  $("d-error").textContent = d.error ?? "";
  const scan = $("d-scan");
  scan.className = "";
  if (d.scanning) scan.textContent = "Scanning with Microsoft Defender…";
  else if (!d.scan) scan.textContent = d.status === "Completed" ? "Not scanned" : "";
  else if (d.scan.result === "clean") scan.textContent = "No threats found (Microsoft Defender)";
  else if (d.scan.result === "threat") { scan.textContent = `Threat found: ${d.scan.detail}`; scan.className = "error-text"; }
  else { scan.textContent = `Not scanned: ${d.scan.detail}`; scan.className = "muted"; }
  $("d-open").disabled = d.status !== "Completed";
  const bar = $("d-parts");
  bar.replaceChildren();
  if (d.status === "Completed") {
    const i = el("i"); i.style.left = "0"; i.style.width = "100%"; i.style.background = "var(--ok)"; bar.append(i);
  } else {
    for (const [from, , cur] of d.parts) {
      const i = el("i");
      i.style.left = `${from * 100}%`;
      i.style.width = `${Math.max(0, cur - from) * 100}%`;
      bar.append(i);
    }
  }
}

function renderStatusbar() {
  const all = [...state.downloads.values()];
  const active = all.filter((d) => d.status === "Downloading");
  $("sb-speed").textContent = `↓ ${fmtSpeed(active.reduce((s, d) => s + d.speed, 0)) || "0 B/s"}`;
  $("sb-active").textContent = active.length ? `${active.length} downloading` : "";
}

function fillQueueSelect(select, value) {
  select.replaceChildren(...state.queues.map((q) => {
    const o = el("option", null, q.name);
    o.value = q.id;
    return o;
  }));
  select.value = value ?? 0;
}

// ------------------------------------------------------------------ table interaction

$("rows").addEventListener("click", (e) => {
  const tr = e.target.closest("tr");
  if (!tr) return;
  const id = Number(tr.dataset.id);
  if (e.shiftKey && state.lastClicked != null) {
    const ids = [...$("rows").children].map((r) => Number(r.dataset.id));
    const [a, b] = [ids.indexOf(state.lastClicked), ids.indexOf(id)].sort((x, y) => x - y);
    if (!e.ctrlKey) state.selected.clear();
    ids.slice(a, b + 1).forEach((x) => state.selected.add(x));
  } else if (e.ctrlKey || e.metaKey) {
    state.selected.has(id) ? state.selected.delete(id) : state.selected.add(id);
    state.lastClicked = id;
  } else {
    state.selected = new Set([id]);
    state.lastClicked = id;
  }
  render();
});

$("rows").addEventListener("dblclick", (e) => {
  const tr = e.target.closest("tr");
  if (!tr) return;
  const d = state.downloads.get(Number(tr.dataset.id));
  if (!d) return;
  if (d.status === "Completed") call("open_file", { id: d.id }).catch(() => {});
  else if (d.status === "Downloading") call("pause_downloads", { ids: [d.id] }).catch(() => {});
  else call("start_downloads", { ids: [d.id] }).catch(() => {});
});

$("rows").addEventListener("contextmenu", (e) => {
  e.preventDefault();
  const tr = e.target.closest("tr");
  if (!tr) return;
  const id = Number(tr.dataset.id);
  if (!state.selected.has(id)) { state.selected = new Set([id]); render(); }
  const sel = selectedDownloads();
  const one = sel.length === 1 ? sel[0] : null;
  const menu = $("ctx");
  const enable = (act, on) => menu.querySelector(`[data-act=${act}]`).classList.toggle("disabled", !on);
  enable("open", one && one.status === "Completed");
  enable("folder", !!one);
  enable("copy", !!one);
  enable("resume", sel.some((d) => !["Downloading", "Completed"].includes(d.status)));
  enable("pause", sel.some((d) => d.status === "Downloading"));
  enable("restart", one && one.status === "Completed");
  menu.classList.remove("hidden");
  const { innerWidth: w, innerHeight: h } = window;
  const r = menu.getBoundingClientRect();
  menu.style.left = `${Math.min(e.clientX, w - r.width - 4)}px`;
  menu.style.top = `${Math.min(e.clientY, h - r.height - 4)}px`;
});

document.addEventListener("click", (e) => { if (!e.target.closest("#ctx")) $("ctx").classList.add("hidden"); });

$("ctx").addEventListener("click", async (e) => {
  const act = e.target.dataset.act;
  if (!act) return;
  $("ctx").classList.add("hidden");
  const sel = selectedDownloads();
  const ids = sel.map((d) => d.id);
  try {
    switch (act) {
      case "open": await call("open_file", { id: ids[0] }); break;
      case "folder": await call("show_in_folder", { id: ids[0] }); break;
      case "copy": await navigator.clipboard.writeText(sel[0].link); toast("Link copied"); break;
      case "resume": await call("start_downloads", { ids }); break;
      case "pause": await call("pause_downloads", { ids }); break;
      case "restart": openNewDialog({ link: sel[0].link }); break;
      case "delete": openDeleteDialog(); break;
    }
  } catch { /* toast shown */ }
});

document.querySelectorAll("thead th[data-sort]").forEach((th) =>
  th.addEventListener("click", () => {
    const key = th.dataset.sort;
    state.sort = { key, asc: state.sort.key === key ? !state.sort.asc : key === "name" };
    render();
  }),
);

document.querySelectorAll("#filters li").forEach((li) =>
  li.addEventListener("click", () => { state.filter = li.dataset.filter; state.queueFilter = null; state.categoryFilter = null; render(); }),
);

$("search").addEventListener("input", (e) => { state.search = e.target.value.trim().toLowerCase(); render(); });
$("search").addEventListener("keydown", (e) => {
  if (e.key !== "Escape") return;
  e.target.value = "";
  state.search = "";
  e.target.blur();
  render();
});

// ------------------------------------------------------------------ toolbar

$("btn-new").addEventListener("click", () => openNewDialog({}));
$("btn-resume").addEventListener("click", () => call("start_downloads", { ids: [...state.selected] }).catch(() => {}));
$("btn-pause").addEventListener("click", () => call("pause_downloads", { ids: [...state.selected] }).catch(() => {}));
$("btn-delete").addEventListener("click", () => openDeleteDialog());
$("btn-settings").addEventListener("click", () => openSettings());
$("btn-new-queue").addEventListener("click", () => openQueueDialog(null));
$("btn-queue-toggle").addEventListener("click", async () => {
  const q = currentQueue();
  if (!q) return;
  try {
    await call(q.active ? "stop_queue" : "start_queue", { id: q.id });
  } catch { /* toast shown */ }
});

document.addEventListener("keydown", (e) => {
  if (document.querySelector("dialog[open]")) return;
  if (e.ctrlKey && e.key.toLowerCase() === "f") { e.preventDefault(); $("search").focus(); $("search").select(); return; }
  if (e.target.matches("input, select, textarea")) return;
  if (e.ctrlKey && e.key.toLowerCase() === "n") { e.preventDefault(); openNewDialog({}); }
  else if (e.ctrlKey && e.key.toLowerCase() === "a") {
    e.preventDefault();
    state.selected = new Set([...$("rows").children].map((r) => Number(r.dataset.id)));
    render();
  } else if (e.key === "Delete" && state.selected.size) openDeleteDialog();
});

document.querySelectorAll("[data-close]").forEach((b) => b.addEventListener("click", () => b.closest("dialog").close()));

// details pane edits
$("d-connections").addEventListener("change", (e) => {
  const id = Number($("details").dataset.id);
  const n = Math.max(1, Math.min(32, Number(e.target.value) || 1));
  call("set_connections", { id, connections: n }).then(() => toast("Applies the next time this download starts")).catch(() => {});
});
$("d-limit").addEventListener("change", (e) => {
  const id = Number($("details").dataset.id);
  call("set_speed_limit", { id, bytesPerSec: Math.max(0, Number(e.target.value) || 0) * 1024 }).catch(() => {});
});
$("d-queue").addEventListener("change", (e) => {
  call("move_to_queue", { ids: [Number($("details").dataset.id)], queue: Number(e.target.value) }).catch(() => {});
});
$("d-open").addEventListener("click", () => call("open_file", { id: Number($("details").dataset.id) }).catch(() => {}));
$("d-folder").addEventListener("click", () => call("show_in_folder", { id: Number($("details").dataset.id) }).catch(() => {}));
$("d-copy").addEventListener("click", async () => {
  const d = state.downloads.get(Number($("details").dataset.id));
  if (d) { await navigator.clipboard.writeText(d.link); toast("Link copied"); }
});

// ------------------------------------------------------------------ new download

let probeSeq = 0;
let probeTimer;
let lastProbe = null;

// ---- torrents in the New download dialog

let torrentInfo = null;
const isMagnet = (s) => /^magnet:\?/i.test(s.trim());
function isTorrentUrl(s) {
  try { const u = new URL(s.trim()); return /^https?:$/.test(u.protocol) && /\.torrent$/i.test(u.pathname); } catch { return false; }
}

function selectedTorrentFiles() {
  return [...$("n-files").querySelectorAll("input:checked")].map((c) => Number(c.value));
}
function updateTorrentSelection() {
  if (!torrentInfo) return;
  const sel = new Set(selectedTorrentFiles());
  const files = torrentInfo.files.filter((f) => !f.padding);
  const size = files.filter((f) => sel.has(f.index)).reduce((s, f) => s + f.length, 0);
  $("n-torrent-sel").textContent = `${sel.size} of ${files.length} files selected · ${fmtBytes(size)}`;
}

function showTorrent(info) {
  torrentInfo = info;
  const files = info.files.filter((f) => !f.padding);
  const single = files.length === 1 && !files[0].path.includes("/");
  $("n-info").textContent = `Torrent · ${files.length} file${files.length === 1 ? "" : "s"} · ${fmtBytes(info.total_length)}`;
  $("n-name").value = single ? files[0].path : info.name;
  $("n-name").disabled = single;
  $("n-name").dataset.user = "";
  $("n-quality-row").classList.add("hidden");
  $("n-conn-wrap").classList.add("hidden");
  $("n-advanced").classList.add("hidden");
  const ul = $("n-files");
  ul.replaceChildren(...files.map((f) => {
    const li = el("li");
    const cb = el("input");
    cb.type = "checkbox";
    cb.checked = true;
    cb.value = f.index;
    cb.addEventListener("change", updateTorrentSelection);
    const name = el("span", "ellipsis", f.path);
    name.title = f.path;
    li.append(cb, name, el("span", "size", fmtBytes(f.length)));
    return li;
  }));
  $("n-torrent").classList.toggle("hidden", single);
  updateTorrentSelection();
}

function clearTorrent() {
  torrentInfo = null;
  $("n-torrent").classList.add("hidden");
  $("n-files").replaceChildren();
  $("n-name").disabled = false;
  $("n-conn-wrap").classList.remove("hidden");
  $("n-advanced").classList.remove("hidden");
}

async function inspectTorrent(run, message) {
  const seq = ++probeSeq;
  $("n-info").textContent = message;
  try {
    const info = await run();
    if (seq !== probeSeq) return;
    showTorrent(info);
  } catch (e) {
    if (seq !== probeSeq) return;
    $("n-info").textContent = `Could not open the torrent: ${e}`;
  }
}

$("n-torrent-file").addEventListener("click", async () => {
  try {
    const info = await invoke("pick_torrent_file");
    if (!info) return;
    ++probeSeq;
    $("n-link").value = "";
    showTorrent(info);
  } catch (e) { $("n-info").textContent = `Could not open the torrent: ${e}`; }
});
$("n-files-all").addEventListener("click", () => { $("n-files").querySelectorAll("input").forEach((c) => { c.checked = true; }); updateTorrentSelection(); });
$("n-files-none").addEventListener("click", () => { $("n-files").querySelectorAll("input").forEach((c) => { c.checked = false; }); updateTorrentSelection(); });

function openNewDialog({ link = "", name = "", headers = {}, page = "", kind = "", torrent = null }) {
  clearTorrent();
  $("form-new").dataset.kind = kind || "";
  const s = state.settings;
  $("n-link").value = link;
  $("n-name").value = name;
  $("n-name").dataset.user = name ? "1" : "";
  $("n-folder").value = s?.default_folder ?? "";
  $("n-connections").value = s?.default_connections ?? 8;
  $("n-limit").value = 0;
  $("n-checksum").value = "";
  $("n-user").value = "";
  $("n-pass").value = "";
  $("n-page").value = page;
  $("n-error").textContent = "";
  $("n-info").textContent = "Paste a link to check it.";
  $("form-new").dataset.headers = JSON.stringify(headers);
  $("n-quality-row").classList.add("hidden");
  $("n-quality").replaceChildren();
  fillQueueSelect($("n-queue"), state.queueFilter ?? 0);
  lastProbe = null;
  $("dlg-new").showModal();
  if (torrent) showTorrent(torrent);
  else if (link) runProbe();
  else $("n-link").focus();
}

function newRequest(start) {
  if (torrentInfo) {
    const sel = selectedTorrentFiles();
    const all = torrentInfo.files.filter((f) => !f.padding).length;
    return {
      link: $("n-link").value.trim(),
      kind: "Torrent",
      torrent: torrentInfo.info_hash,
      torrent_files: $("n-torrent").classList.contains("hidden") || sel.length === all ? null : sel,
      name: $("n-name").value.trim() || null,
      folder: chosenFolder($("n-folder").value),
      speed_limit: Math.max(0, Number($("n-limit").value) || 0) * 1024,
      queue_id: Number($("n-queue").value),
      start,
    };
  }
  return {
    link: $("n-link").value.trim(),
    headers: JSON.parse($("form-new").dataset.headers || "{}"),
    username: $("n-user").value || null,
    password: $("n-pass").value || null,
    download_page: $("n-page").value.trim() || null,
    user_agent: null,
    folder: chosenFolder($("n-folder").value),
    name: $("n-name").value.trim() || null,
    connections: Number($("n-connections").value) || null,
    speed_limit: Math.max(0, Number($("n-limit").value) || 0) * 1024,
    checksum: $("n-checksum").value.trim() || null,
    queue_id: Number($("n-queue").value),
    content_length: lastProbe?.content_length ?? null,
    kind: lastProbe?.hls || $("form-new").dataset.kind === "hls" ? "Hls" : null,
    hls_variant: lastProbe?.hls && $("n-quality").value ? $("n-quality").value : null,
    start,
  };
}

function showQuality(hls) {
  const sel = $("n-quality");
  sel.replaceChildren();
  const variants = hls?.variants ?? [];
  $("n-quality-row").classList.toggle("hidden", variants.length < 2);
  if (variants.length < 2) return;
  const auto = el("option", null, "Best available");
  auto.value = "";
  sel.append(auto);
  for (const v of variants) {
    const o = el("option", null, v.label);
    o.value = v.uri;
    sel.append(o);
  }
}

async function runProbe() {
  const link = $("n-link").value.trim();
  clearTorrent();
  if (isMagnet(link)) {
    inspectTorrent(() => invoke("inspect_torrent", { magnet: link }), "Getting the torrent's details from other peers… (this can take a minute)");
    return;
  }
  if (isTorrentUrl(link)) {
    inspectTorrent(() => invoke("inspect_torrent_url", { url: link }), "Reading the .torrent file…");
    return;
  }
  if (!/^https?:\/\//i.test(link)) { $("n-info").textContent = link ? "Use an http://, https:// or magnet: link." : "Paste a link to check it."; return; }
  const seq = ++probeSeq;
  $("n-info").textContent = "Checking link…";
  lastProbe = null;
  try {
    const info = await invoke("probe", { req: newRequest(false) });
    if (seq !== probeSeq) return;
    lastProbe = info;
    if (!$("n-name").dataset.user) $("n-name").value = info.suggested_name;
    showQuality(info.hls);
    if (info.hls) {
      const h = info.hls;
      const dur = h.duration_secs != null ? fmtEta(Math.round(h.duration_secs)) : "unknown length";
      $("n-info").textContent = `Video stream (HLS) · ${dur} · ${h.container.toUpperCase()}${h.encrypted ? " · AES-128 encrypted" : ""}`;
      return;
    }
    // A .torrent file served under another name: open it as a torrent.
    if ((info.content_type || "").toLowerCase().includes("x-bittorrent")) {
      inspectTorrent(() => invoke("inspect_torrent_url", { url: link }), "Reading the .torrent file…");
      return;
    }
    const size = info.content_length != null ? fmtBytes(info.content_length) : "unknown size";
    $("n-info").textContent = `${size} · ${info.resume_support ? "resumable, multi-connection" : "not resumable (single connection)"}${info.content_type ? " · " + info.content_type : ""}`;
  } catch (e) {
    if (seq !== probeSeq) return;
    lastProbe = null;
    $("n-info").textContent = `Could not check link: ${e}`;
    showQuality(null);
  }
}

$("n-link").addEventListener("input", () => { clearTimeout(probeTimer); probeTimer = setTimeout(runProbe, 500); });
$("n-name").addEventListener("input", (e) => { e.target.dataset.user = e.target.value ? "1" : ""; });
$("n-browse").addEventListener("click", async () => { const f = await invoke("pick_folder"); if (f) $("n-folder").value = f; });

async function submitNew(start) {
  $("n-error").textContent = "";
  try {
    const id = await invoke("add_download", { req: newRequest(start) });
    $("dlg-new").close();
    state.selected = new Set([id]);
    await refreshAll();
  } catch (e) {
    $("n-error").textContent = String(e);
  }
}
$("n-add").addEventListener("click", () => submitNew(false));
$("n-start").addEventListener("click", () => submitNew(true));

// ------------------------------------------------------------------ links from the browser

function openBatchDialog(items) {
  // Torrents need their files chosen: they open in the New download dialog one at a time.
  const torrent = items.find((i) => i.kind === "torrent");
  if (torrent) {
    openNewDialog({ link: torrent.link, kind: "torrent", torrent: torrent.torrent ?? null });
    if (items.length > 1) toast("Opened the first torrent; open the other links one at a time");
    return;
  }
  if (items.length === 1) {
    const i = items[0];
    openNewDialog({ link: i.link, name: i.suggested_name ?? "", headers: i.headers ?? {}, page: i.download_page ?? "", kind: i.kind });
    return;
  }
  state.incoming = items;
  const ul = $("b-list");
  ul.replaceChildren();
  items.forEach((it, idx) => {
    const li = el("li");
    const cb = el("input");
    cb.type = "checkbox";
    cb.checked = true;
    cb.dataset.idx = idx;
    const box = el("div", "b-name");
    let fallback = "download";
    try { fallback = decodeURIComponent(new URL(it.link).pathname.split("/").filter(Boolean).pop() || "download"); } catch { /* keep */ }
    box.append(el("span", "ellipsis", it.suggested_name || fallback), el("span", "b-link", it.link));
    li.append(cb, box);
    ul.append(li);
  });
  $("b-folder").value = state.settings?.default_folder ?? "";
  fillQueueSelect($("b-queue"), 0);
  $("b-error").textContent = "";
  $("dlg-batch").showModal();
}

$("b-browse").addEventListener("click", async () => { const f = await invoke("pick_folder"); if (f) $("b-folder").value = f; });

async function submitBatch(start) {
  const chosen = [...$("b-list").querySelectorAll("input:checked")].map((c) => state.incoming[Number(c.dataset.idx)]);
  const errors = [];
  for (const it of chosen) {
    try {
      await invoke("add_download", {
        req: {
          link: it.link, headers: it.headers ?? {}, download_page: it.download_page ?? null,
          name: it.suggested_name ?? null, folder: chosenFolder($("b-folder").value),
          queue_id: Number($("b-queue").value), start, speed_limit: 0,
          kind: it.kind === "hls" ? "Hls" : null,
        },
      });
    } catch (e) { errors.push(`${it.link}: ${e}`); }
  }
  if (errors.length) { $("b-error").textContent = errors.join("\n"); return; }
  $("dlg-batch").close();
  refreshAll();
}
$("b-add").addEventListener("click", () => submitBatch(false));
$("b-start").addEventListener("click", () => submitBatch(true));

// ------------------------------------------------------------------ delete

function openDeleteDialog() {
  const sel = selectedDownloads();
  if (!sel.length) return;
  $("del-text").textContent = sel.length === 1 ? `Remove "${sel[0].name}" from the list?` : `Remove ${sel.length} downloads from the list?`;
  $("del-files").checked = false;
  $("dlg-delete").showModal();
}
$("del-ok").addEventListener("click", async () => {
  const ids = [...state.selected];
  $("dlg-delete").close();
  try {
    await call("remove_downloads", { ids, deleteFiles: $("del-files").checked });
    ids.forEach((id) => state.downloads.delete(id));
    state.selected.clear();
    render();
  } catch { /* toast shown */ }
});

// ------------------------------------------------------------------ queues

const minuteToTime = (m) => `${String(Math.floor(m / 60)).padStart(2, "0")}:${String(m % 60).padStart(2, "0")}`;
const timeToMinute = (t) => { const [h, m] = String(t || "0:0").split(":").map(Number); return ((h || 0) * 60 + (m || 0)) % 1440; };
const dayNames = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
function scheduleText(s) {
  const days = s.days.length === 7 ? "every day" : s.days.map((d) => dayNames[d]).join(", ");
  const parts = [];
  if (s.start_enabled) parts.push(`starts ${minuteToTime(s.start_minute)}`);
  if (s.stop_enabled) parts.push(`stops ${minuteToTime(s.stop_minute)}`);
  return `Scheduled: ${parts.join(", ")} (${days})`;
}
let editingQueue = null;
function openQueueDialog(q) {
  editingQueue = q;
  $("q-title").textContent = q ? "Edit queue" : "New queue";
  $("q-name").value = q?.name ?? "";
  $("q-max").value = q?.max_concurrent ?? 2;
  const sch = q?.schedule ?? { start_enabled: false, start_minute: 150, stop_enabled: false, stop_minute: 450, days: [0, 1, 2, 3, 4, 5, 6] };
  $("q-start-on").checked = sch.start_enabled;
  $("q-stop-on").checked = sch.stop_enabled;
  $("q-start").value = minuteToTime(sch.start_minute);
  $("q-stop").value = minuteToTime(sch.stop_minute);
  $("q-days").querySelectorAll("input").forEach((c) => { c.checked = sch.days.includes(Number(c.value)); });
  $("q-delete").classList.toggle("hidden", !q || q.id === 0);
  $("q-error").textContent = "";
  $("dlg-queue").showModal();
  $("q-name").focus();
}
$("q-ok").addEventListener("click", async () => {
  const name = $("q-name").value.trim();
  const maxConcurrent = Math.max(1, Math.min(32, Number($("q-max").value) || 1));
  try {
    const days = [...$("q-days").querySelectorAll("input:checked")].map((c) => Number(c.value));
    if (!days.length) throw "Pick at least one day for the schedule.";
    const schedule = {
      start_enabled: $("q-start-on").checked, start_minute: timeToMinute($("q-start").value),
      stop_enabled: $("q-stop-on").checked, stop_minute: timeToMinute($("q-stop").value), days,
    };
    let id = editingQueue?.id;
    if (editingQueue) await invoke("update_queue", { id, name, maxConcurrent });
    else id = await invoke("create_queue", { name, maxConcurrent });
    await invoke("set_queue_schedule", { id, schedule });
    $("dlg-queue").close();
    refreshAll();
  } catch (e) { $("q-error").textContent = String(e); }
});
$("q-delete").addEventListener("click", async () => {
  try {
    await invoke("delete_queue", { id: editingQueue.id });
    if (state.queueFilter === editingQueue.id) state.queueFilter = null;
    $("dlg-queue").close();
    refreshAll();
  } catch (e) { $("q-error").textContent = String(e); }
});

// ------------------------------------------------------------------ settings

document.querySelectorAll(".tab").forEach((t) =>
  t.addEventListener("click", () => {
    document.querySelectorAll(".tab").forEach((x) => x.classList.toggle("active", x === t));
    document.querySelectorAll(".tab-page").forEach((p) => p.classList.toggle("hidden", p.id !== t.dataset.tab));
  }),
);

async function openSettings() {
  const s = await call("get_settings");
  state.settings = s;
  $("s-folder").value = s.default_folder;
  $("s-connections").value = s.default_connections;
  $("s-limit").value = Math.round(s.global_speed_limit / 1024);
  $("s-dynamic").checked = s.dynamic_part_creation;
  $("s-prealloc").checked = s.preallocate;
  $("s-motw").checked = s.mark_of_the_web;
  $("s-scan").checked = s.scan_downloads;
  $("s-awake").checked = s.prevent_sleep;
  $("s-sound-done").checked = s.app.sound_when_done;
  $("s-minpart").value = Math.round(s.min_part_size / 1024);
  $("s-retries").value = s.max_retries;
  $("s-ua").value = s.default_user_agent ?? "";
  $("s-proxy-mode").value = s.proxy.mode;
  $("s-proxy-url").value = s.proxy.url;
  $("s-proxy-user").value = s.proxy.username;
  $("s-proxy-pass").value = s.proxy.password;
  syncProxyFields();
  $("s-tray").checked = s.app.close_to_tray;
  $("s-autostart").checked = s.app.start_with_windows;
  $("s-notify-done").checked = s.app.notify_on_complete;
  $("s-notify-err").checked = s.app.notify_on_error;
  $("s-deeplinks").checked = s.app.deep_links;
  $("s-update-auto").checked = s.updates.auto_check;
  $("s-update-repo").value = s.updates.repo;
  $("s-update-token").value = s.updates.token;
  invoke("update_status").then(showUpdateStatus).catch(() => {});
  $("s-minfree").value = Math.round(s.min_free_space / 1048576);
  $("s-t-magnet").checked = s.torrent.magnet_links;
  $("s-t-up").value = Math.round(s.torrent.upload_limit / 1024);
  $("s-t-port").value = s.torrent.listen_port;
  $("s-t-ratio").value = s.torrent.seed_ratio;
  $("s-t-minutes").value = s.torrent.seed_minutes;
  $("s-t-dht").checked = s.torrent.dht;
  $("s-catdirs").checked = s.category_subfolders;
  renderCategoryEditor(s.categories);
  $("s-int-enabled").checked = s.integration.enabled;
  $("s-port").value = s.integration.port;
  $("s-key").value = s.integration.api_key;
  $("s-enforce").checked = s.integration.api_key_enforced;
  $("s-int-status").textContent = await invoke("integration_status");
  $("s-error").textContent = "";
  $("dlg-settings").showModal();
}
function syncProxyFields() {
  const manual = $("s-proxy-mode").value === "manual";
  for (const id of ["s-proxy-url", "s-proxy-user", "s-proxy-pass"]) $(id).disabled = !manual;
}
$("s-proxy-mode").addEventListener("change", syncProxyFields);

function categoryRow(c) {
  const row = el("div", "cat-row row");
  const name = el("input", "cat-name"); name.value = c.name; name.placeholder = "Name";
  const ext = el("input", "cat-ext"); ext.value = c.extensions.join(" "); ext.placeholder = "zip rar 7z"; ext.spellcheck = false;
  const del = el("button", "mini", "✕"); del.type = "button"; del.title = "Remove category";
  del.addEventListener("click", () => row.remove());
  row.append(name, ext, del);
  return row;
}
function renderCategoryEditor(cats) {
  $("s-cats").replaceChildren(...cats.map(categoryRow));
}
$("s-add-cat").addEventListener("click", () => $("s-cats").append(categoryRow({ name: "", extensions: [] })));

$("s-browse").addEventListener("click", async () => { const f = await invoke("pick_folder"); if (f) $("s-folder").value = f; });
$("s-copy-key").addEventListener("click", async () => { await navigator.clipboard.writeText($("s-key").value); toast("API key copied"); });
$("s-new-key").addEventListener("click", async () => { $("s-key").value = await invoke("generate_api_key"); toast("New key: click Save, then update it in the extension"); });
$("s-save").addEventListener("click", async () => {
  const s = structuredClone(state.settings);
  s.default_folder = $("s-folder").value.trim();
  s.default_connections = Number($("s-connections").value) || 8;
  s.global_speed_limit = Math.max(0, Number($("s-limit").value) || 0) * 1024;
  s.dynamic_part_creation = $("s-dynamic").checked;
  s.preallocate = $("s-prealloc").checked;
  s.mark_of_the_web = $("s-motw").checked;
  s.scan_downloads = $("s-scan").checked;
  s.prevent_sleep = $("s-awake").checked;
  s.min_part_size = Math.max(1, Number($("s-minpart").value) || 512) * 1024;
  s.max_retries = Math.max(0, Number($("s-retries").value) || 0);
  s.default_user_agent = $("s-ua").value.trim() || null;
  s.proxy = { mode: $("s-proxy-mode").value, url: $("s-proxy-url").value.trim(), username: $("s-proxy-user").value, password: $("s-proxy-pass").value };
  s.app = { close_to_tray: $("s-tray").checked, start_with_windows: $("s-autostart").checked, notify_on_complete: $("s-notify-done").checked, notify_on_error: $("s-notify-err").checked, deep_links: $("s-deeplinks").checked, sound_when_done: $("s-sound-done").checked };
  s.updates = { auto_check: $("s-update-auto").checked, repo: $("s-update-repo").value.trim(), token: $("s-update-token").value.trim() };
  s.min_free_space = Math.max(0, Number($("s-minfree").value) || 0) * 1048576;
  s.torrent = {
    magnet_links: $("s-t-magnet").checked,
    upload_limit: Math.max(0, Number($("s-t-up").value) || 0) * 1024,
    listen_port: Math.max(0, Math.min(65535, Number($("s-t-port").value) || 0)),
    seed_ratio: Math.max(0, Number($("s-t-ratio").value) || 0),
    seed_minutes: Math.max(0, Math.floor(Number($("s-t-minutes").value) || 0)),
    dht: $("s-t-dht").checked,
  };
  s.category_subfolders = $("s-catdirs").checked;
  s.categories = [...document.querySelectorAll("#s-cats .cat-row")].map((r) => ({
    name: r.querySelector(".cat-name").value.trim(),
    extensions: r.querySelector(".cat-ext").value.split(/[\s,]+/).map((x) => x.replace(/^\./, "").toLowerCase()).filter(Boolean),
  })).filter((c) => c.name);
  s.integration.enabled = $("s-int-enabled").checked;
  s.integration.port = Number($("s-port").value) || 15151;
  s.integration.api_key = $("s-key").value;
  s.integration.api_key_enforced = $("s-enforce").checked;
  try {
    state.settings = await invoke("save_settings", { settings: s });
    $("dlg-settings").close();
    render();
    toast("Settings saved");
  } catch (e) { $("s-error").textContent = String(e); }
});

// ------------------------------------------------------------------ data

async function refreshAll() {
  const [list, queues, settings, status] = await Promise.all([
    invoke("list_downloads"), invoke("list_queues"), invoke("get_settings"), invoke("integration_status"),
  ]);
  state.downloads = new Map(list.map((d) => [d.id, d]));
  state.queues = queues;
  state.settings = settings;
  $("sb-integration").textContent = status;
  render();
}

listen("downloads-updated", (e) => { for (const d of e.payload) state.downloads.set(d.id, d); scheduleRender(); });
listen("downloads-removed", (e) => { for (const id of e.payload) state.downloads.delete(id); scheduleRender(); });
listen("queues-changed", (e) => { state.queues = e.payload; scheduleRender(); });
listen("settings-changed", async () => { state.settings = await invoke("get_settings"); scheduleRender(); });
listen("integration-status", (e) => { $("sb-integration").textContent = e.payload; });
function showIncoming(items) {
  if (!items?.length) return;
  if (document.querySelector("dialog[open]")) document.querySelectorAll("dialog[open]").forEach((d) => d.close());
  openBatchDialog(items);
}
const incomingReady = listen("integration-add", (e) => showIncoming(e.payload));

// ------------------------------------------------------------------ updates

let updateDismissed = null;
function showUpdateStatus(st) {
  $("s-version").textContent = `Version ${st.current}`;
  $("s-update-status").textContent = st.message || "";
  const avail = st.available;
  $("s-install-update").classList.toggle("hidden", !avail);
  $("s-install-update").disabled = st.installing;
  if (avail) {
    $("s-install-update").textContent = `Install ${avail.version}`;
    $("update-text").dataset.version = avail.version;
  }
  showUpdateBanner(avail);
}
function showUpdateBanner(info) {
  const show = info && updateDismissed !== info.version;
  $("update-banner").classList.toggle("hidden", !show);
  if (!show) return;
  $("update-text").textContent = `Version ${info.version} is available (${fmtBytes(info.size)}).`;
  $("update-text").title = info.notes || "";
}
async function installUpdate() {
  if (!confirm("Pause downloads, install the update and restart the app?")) return;
  for (const b of [$("update-install"), $("s-install-update")]) b.disabled = true;
  $("update-text").textContent = "Downloading update…";
  try {
    await invoke("install_update");
  } catch (e) {
    toast(`Update failed: ${e}`, true);
    $("update-text").textContent = `Update failed: ${e}`;
    for (const b of [$("update-install"), $("s-install-update")]) b.disabled = false;
  }
}
$("update-install").addEventListener("click", installUpdate);
$("s-install-update").addEventListener("click", installUpdate);
$("update-later").addEventListener("click", () => {
  updateDismissed = ($("update-text").dataset.version) || updateDismissed;
  $("update-banner").classList.add("hidden");
});
$("s-check-update").addEventListener("click", async () => {
  $("s-check-update").disabled = true;
  $("s-update-status").textContent = "Checking…";
  try { showUpdateStatus(await invoke("check_for_updates")); }
  catch (e) { $("s-update-status").textContent = `Update check failed: ${e}`; }
  finally { $("s-check-update").disabled = false; }
});
listen("update-available", (e) => { $("update-text").dataset.version = e.payload.version; showUpdateBanner(e.payload); });
listen("update-progress", (e) => {
  const [got, total] = e.payload;
  $("update-text").textContent = `Downloading update… ${Math.floor((got / Math.max(1, total)) * 100)}%`;
});

// ------------------------------------------------------------------ when all downloads finish

$("when-done").addEventListener("change", (e) => call("set_when_done", { action: e.target.value }).catch(() => {}));
listen("when-done-changed", (e) => { $("when-done").value = e.payload; });
invoke("get_when_done").then((a) => { $("when-done").value = a; }).catch(() => {});

const powerVerb = { sleep: "go to sleep", hibernate: "hibernate", shutdown: "shut down" };
let powerTimer = null;
function closePowerDialog() {
  clearInterval(powerTimer);
  powerTimer = null;
  if ($("dlg-power").open) $("dlg-power").close();
}
function cancelPower() {
  closePowerDialog();
  invoke("cancel_power_action").catch(() => {});
  toast("Cancelled");
}
listen("power-countdown", (e) => {
  const [action, seconds] = e.payload;
  const deadline = Date.now() + seconds * 1000;
  const tick = () => {
    const left = Math.max(0, Math.ceil((deadline - Date.now()) / 1000));
    $("power-text").textContent = `The PC will ${powerVerb[action] ?? action} in ${left} seconds.`;
  };
  clearInterval(powerTimer);
  tick();
  powerTimer = setInterval(tick, 500);
  if (!$("dlg-power").open) $("dlg-power").showModal();
  $("power-cancel").focus();
});
listen("power-cancelled", closePowerDialog);
$("power-cancel").addEventListener("click", cancelPower);
// Esc closes the dialog: treat it as Cancel, never as "go ahead".
$("dlg-power").addEventListener("cancel", (e) => { e.preventDefault(); cancelPower(); });

// Block the web view's own context menu and file drops (no navigation away from the app).
document.addEventListener("contextmenu", (e) => { if (!e.target.closest("#rows, input")) e.preventDefault(); });
window.addEventListener("dragover", (e) => e.preventDefault());
window.addEventListener("drop", (e) => {
  e.preventDefault();
  const text = e.dataTransfer?.getData("text/uri-list") || e.dataTransfer?.getData("text/plain");
  const link = text?.split(/\r?\n/).find((l) => /^(https?:\/\/|magnet:\?)/i.test(l.trim()));
  if (link) openNewDialog({ link: link.trim() });
});

refreshAll()
  .catch((e) => toast(`Failed to load: ${e}`, true))
  // Links that arrived while the window was loading (abdm:// links, the browser extension).
  .then(() => incomingReady)
  .then(() => invoke("frontend_ready"))
  .then((batches) => showIncoming((batches || []).flat()))
  .catch(() => {});
invoke("update_status").then((st) => { if (st.available) { $("update-text").dataset.version = st.available.version; showUpdateBanner(st.available); } }).catch(() => {});

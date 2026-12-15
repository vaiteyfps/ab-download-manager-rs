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
const SVG_NS = "http://www.w3.org/2000/svg";
function icon(name, cls = "ic") {
  const s = document.createElementNS(SVG_NS, "svg");
  s.setAttribute("class", cls);
  const u = document.createElementNS(SVG_NS, "use");
  u.setAttribute("href", `#i-${name}`);
  s.append(u);
  return s;
}
function setIcon(svg, name) {
  const u = svg.querySelector("use");
  if (u.getAttribute("href") !== `#i-${name}`) u.setAttribute("href", `#i-${name}`);
}
const reduceMotion = matchMedia("(prefers-reduced-motion: reduce)");
/** Restart a CSS animation class on an element. */
function replay(node, cls) {
  node.classList.remove(cls);
  void node.offsetWidth;
  node.classList.add(cls);
}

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
  speedNow: { limit: 0, scheduled: false },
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
function fmtDuration(sec) {
  const s = Math.round(sec);
  const h = Math.floor(s / 3600), m = Math.floor((s % 3600) / 60), r = s % 60;
  return h ? `${h}:${String(m).padStart(2, "0")}:${String(r).padStart(2, "0")}` : `${m}:${String(r).padStart(2, "0")}`;
}
const fmtDate = (ms) => new Date(ms).toLocaleString(undefined, { dateStyle: "short", timeStyle: "short" });
const rtf = new Intl.RelativeTimeFormat(undefined, { numeric: "auto" });
function relTime(ms) {
  const diff = (ms - Date.now()) / 1000;
  const steps = [[60, "second"], [3600, "minute"], [86400, "hour"], [604800, "day"], [2629800, "week"], [31557600, "month"], [Infinity, "year"]];
  const div = { second: 1, minute: 60, hour: 3600, day: 86400, week: 604800, month: 2629800, year: 31557600 };
  for (const [limit, unit] of steps) if (Math.abs(diff) < limit) return rtf.format(Math.round(diff / div[unit]), unit);
  return fmtDate(ms);
}
const statusText = { Added: "Added", Paused: "Paused", Downloading: "Downloading", Completed: "Completed", Error: "Failed" };
const formatLabel = { best: "Best quality", "2160p": "2160p", "1440p": "1440p", "1080p": "1080p", "720p": "720p", "480p": "480p", "360p": "360p", audio: "Audio (M4A)", mp3: "Audio (MP3)" };
const extOf = (name) => { const i = name.lastIndexOf("."); return i > 0 && name.length - i <= 6 ? name.slice(i + 1).toLowerCase() : ""; };
const progressOf = (d) =>
  d.status === "Completed" ? 1
  : d.segments && d.segments[1] ? Math.min(1, d.segments[0] / d.segments[1])
  : d.content_length ? Math.min(1, d.downloaded / d.content_length) : 0;
function hostOf(link) {
  if (/^magnet:/i.test(link)) return "Torrent";
  try { return new URL(link).hostname.replace(/^www\./, ""); } catch { return ""; }
}

const TYPES = [
  ["video", "video", /^(mp4|mkv|webm|avi|mov|wmv|flv|m4v|ts|m3u8|3gp|mpg|mpeg)$/],
  ["audio", "music", /^(mp3|m4a|aac|flac|wav|ogg|opus|wma|alac)$/],
  ["archive", "archive", /^(zip|rar|7z|tar|gz|bz2|xz|zst|tgz|iso|cab)$/],
  ["image", "image", /^(jpe?g|png|gif|webp|bmp|svg|heic|avif|tiff?)$/],
  ["doc", "doc", /^(pdf|docx?|xlsx?|pptx?|txt|epub|md|csv|odt|rtf)$/],
  ["app", "app", /^(exe|msi|msix|appx|apk|dmg|deb|rpm|appimage)$/],
];
function typeOf(d) {
  if (d.kind === "Torrent" && (d.torrent?.files ?? 0) > 1) return ["magnet", "magnet"];
  if (d.kind === "Media") return d.media_format === "audio" || d.media_format === "mp3" ? ["audio", "music"] : ["video", "video"];
  if (d.kind === "Hls") return ["video", "video"];
  const e = extOf(d.name);
  for (const [t, ic, re] of TYPES) if (re.test(e)) return [t, ic];
  return d.kind === "Torrent" ? ["magnet", "magnet"] : ["file", "file"];
}
function setBadge(badge, d) {
  const [t, ic] = typeOf(d);
  if (badge.dataset.type === t) return;
  badge.dataset.type = t;
  badge.className = badge.className.replace(/\bt-\w+/g, "").trim() + ` t-${t}`;
  setIcon(badge.querySelector("svg"), ic);
}

// ------------------------------------------------------------------ toasts, dialogs

function toast(msg, isError = false) {
  const box = $("toasts");
  const t = el("div", "toast" + (isError ? " error" : ""));
  t.append(icon(isError ? "alert" : "check-circle"), el("span", null, msg));
  const life = isError ? 5500 : 2800;
  t.style.setProperty("--life", `${life}ms`);
  box.append(t);
  while (box.children.length > 4) box.firstChild.remove();
  const close = () => {
    if (t.classList.contains("out")) return;
    t.classList.add("out");
    setTimeout(() => t.remove(), 320);
  };
  t.addEventListener("click", close);
  setTimeout(close, life);
}

async function call(cmd, args) {
  try {
    return await invoke(cmd, args);
  } catch (e) {
    toast(String(e), true);
    throw e;
  }
}

function showDialog(d) {
  d._closing = null;
  d.classList.remove("closing");
  if (!d.open) d.showModal();
}
/** Close a dialog after its closing animation. */
function hideDialog(d) {
  if (!d.open) return Promise.resolve();
  if (reduceMotion.matches) { d.close(); return Promise.resolve(); }
  if (d._closing) return d._closing;
  const token = {};
  d._token = token;
  d.classList.add("closing");
  d._closing = new Promise((resolve) => {
    const done = () => {
      if (d._token !== token) return resolve();
      d._token = null;
      d._closing = null;
      d.classList.remove("closing");
      d.close();
      resolve();
    };
    d.addEventListener("animationend", function end(e) {
      if (e.target !== d) return;
      d.removeEventListener("animationend", end);
      done();
    });
    setTimeout(done, 260);
  });
  return d._closing;
}
document.querySelectorAll("dialog").forEach((d) => {
  if (d.id === "dlg-power") return;
  d.addEventListener("cancel", (e) => { e.preventDefault(); hideDialog(d); });
});
document.querySelectorAll("[data-close]").forEach((b) => b.addEventListener("click", () => hideDialog(b.closest("dialog"))));

/** Slide an indicator (tabs, segmented control) under the active button. */
function slideTo(ind, target, instant = false) {
  if (!target) return;
  if (instant) ind.style.transition = "none";
  ind.style.width = `${target.offsetWidth}px`;
  ind.style.transform = `translateX(${target.offsetLeft}px)`;
  if (instant) { void ind.offsetWidth; ind.style.transition = ""; }
}

// ------------------------------------------------------------------ theme

const darkMQ = matchMedia("(prefers-color-scheme: dark)");
const resolveTheme = (t) => (t === "light" || t === "dark" ? t : darkMQ.matches ? "dark" : "light");
function applyTheme(theme, origin) {
  const next = resolveTheme(theme);
  const root = document.documentElement;
  if (root.dataset.theme === next) return;
  const swap = () => { root.dataset.theme = next; drawSparks(); };
  if (origin && document.startViewTransition && !reduceMotion.matches) {
    root.style.setProperty("--vt-x", `${origin.x}px`);
    root.style.setProperty("--vt-y", `${origin.y}px`);
    root.classList.add("vt-theme");
    document.startViewTransition(swap).finished.finally(() => root.classList.remove("vt-theme"));
  } else swap();
}
darkMQ.addEventListener("change", () => applyTheme(settingsTheme ?? state.settings?.app?.theme ?? "system"));
let settingsTheme = null; // the theme being previewed in Settings

// ------------------------------------------------------------------ filtering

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

// ------------------------------------------------------------------ rows

const rowCache = new Map(); // id -> row element
const justDone = new Set();
let animateEntries = true;

function buildRow(d) {
  const r = el("div", "dl-row");
  r.dataset.id = d.id;
  r.setAttribute("role", "row");
  const badge = el("div", "file-badge");
  badge.append(icon("file"));
  const names = el("div", "c-name");
  names.append(el("div", "name ellipsis"), el("div", "sub ellipsis"));
  const nameCell = el("div", "cell name-cell");
  nameCell.append(badge, names);
  const prog = el("div", "cell c-progress");
  const bar = el("div", "bar");
  bar.append(el("i"));
  prog.append(bar, el("span", "pct"));
  const status = el("div", "cell c-status");
  const chip = el("span", "chip");
  chip.append(el("i", "dot"), el("span"));
  status.append(chip);
  r.append(nameCell, el("div", "cell c-size num"), prog, el("div", "cell c-speed num"), el("div", "cell c-eta num"), status, el("div", "cell c-date"));
  r.addEventListener("animationend", (e) => {
    if (e.target !== r) return;
    if (e.animationName === "rowIn") r.classList.remove("enter");
    if (e.animationName === "doneFlash") r.classList.remove("just-done");
    if (e.animationName === "flash") r.classList.remove("flash");
  });
  return r;
}

function busyText(d) {
  if (d.scanning) return "Scanning";
  if (d.extracting) return "Extracting";
  if (d.processing) return "Processing";
  if (d.torrent?.checking) return "Checking";
  return null;
}

function subline(d) {
  if (d.status === "Error" && d.error) return d.error;
  const parts = [hostOf(d.link)];
  if (d.kind === "Media" && d.media_format) parts.push(formatLabel[d.media_format] ?? d.media_format);
  if (d.kind === "Hls") parts.push("video stream");
  if (d.torrent && (d.status === "Downloading" || d.torrent.seeding)) parts.push(`${d.torrent.peers} peers`);
  if (d.torrent?.seeding) parts.push(`↑ ${fmtSpeed(d.torrent.upload_speed) || "0 B/s"}`);
  if (d.status === "Downloading" && d.kind === "Http" && d.active_connections) parts.push(`${d.active_connections} connections`);
  if (d.extracting) parts.push("extracting…");
  else if (d.extracted?.result === "extracted") parts.push("extracted");
  else if (d.extracted?.result === "failed") parts.push("not extracted");
  return parts.filter(Boolean).join(" · ");
}

function updateRow(r, d) {
  const [nameCell, size, prog, speed, eta, status, date] = r.children;
  setBadge(nameCell.firstChild, d);
  const [n, sub] = nameCell.lastChild.children;
  if (n.textContent !== d.name) { n.textContent = d.name; n.title = d.name; }
  const s = subline(d);
  if (sub.textContent !== s) { sub.textContent = s; sub.title = s; }
  size.textContent = d.content_length != null ? fmtBytes(d.content_length) : d.downloaded ? fmtBytes(d.downloaded) : "—";
  const busy = busyText(d);
  const p = progressOf(d);
  const bar = prog.firstChild;
  const known = d.content_length || d.segments || d.status === "Completed";
  const live = d.status === "Downloading" && !busy;
  bar.className = "bar" + (busy ? " busy" : d.status === "Completed" ? " done" : d.status === "Error" ? " err" : live ? (known ? " live" : " live indet") : " paused");
  bar.firstChild.style.width = `${(busy && !known ? 1 : p) * 100}%`;
  prog.lastChild.textContent = known ? `${Math.floor(p * 100)}%` : "";
  speed.textContent = live ? fmtSpeed(d.speed) : d.torrent?.seeding ? `↑ ${fmtSpeed(d.torrent.upload_speed)}` : "";
  eta.textContent = live ? fmtEta(d.eta_seconds) : "";
  const chip = status.firstChild;
  const [cls, text] = busy ? ["s-busy", busy]
    : d.torrent?.seeding ? ["s-seed", "Seeding"]
    : [`s-${d.status.toLowerCase()}`, statusText[d.status] ?? d.status];
  chip.className = `chip ${cls}`;
  chip.lastChild.textContent = text;
  chip.title = d.error ?? "";
  date.textContent = fmtDate(d.date_added);
  date.title = relTime(d.date_added);
  r.classList.toggle("selected", state.selected.has(d.id));
  r.classList.toggle("st-error", d.status === "Error");
  if (justDone.has(d.id)) {
    justDone.delete(d.id);
    if (!reduceMotion.matches) replay(r, "just-done");
  }
}

function render() {
  const box = $("rows");
  const list = sorted([...state.downloads.values()].filter(matches));
  const wanted = new Set(list.map((d) => d.id));
  for (const [id, r] of rowCache) {
    if (!state.downloads.has(id)) { rowCache.delete(id); if (!r.classList.contains("leave")) r.remove(); }
    else if (!wanted.has(id)) r.remove();
  }
  let prev = null;
  let i = 0;
  for (const d of list) {
    let r = rowCache.get(d.id);
    if (!r) { r = buildRow(d); rowCache.set(d.id, r); }
    const fresh = !r.isConnected;
    updateRow(r, d);
    let expected = prev ? prev.nextSibling : box.firstChild;
    while (expected && expected.classList.contains("leave")) expected = expected.nextSibling;
    if (expected !== r) box.insertBefore(r, expected);
    if (fresh && animateEntries && !reduceMotion.matches) {
      r.style.setProperty("--i", String(Math.min(i, 14)));
      replay(r, "enter");
    }
    prev = r;
    i++;
  }
  for (const c of [...box.children]) if (!c.classList.contains("leave") && !wanted.has(Number(c.dataset.id))) c.remove();
  animateEntries = true;

  const empty = list.length === 0;
  const wasEmpty = $("empty").classList.contains("hidden") === false;
  $("empty").classList.toggle("hidden", !empty);
  if (empty && !wasEmpty) replay($("empty"), "empty");
  const searching = !!state.search && state.downloads.size > 0;
  $("empty-default").classList.toggle("hidden", searching);
  $("empty-search").classList.toggle("hidden", !searching);
  $("empty-search-text").textContent = `No downloads match "${$("search").value.trim()}"`;
  $("list-head").classList.toggle("hidden", empty);
  for (const id of [...state.selected]) if (!state.downloads.has(id)) state.selected.delete(id);
  renderNav();
  renderTitle(list.length);
  renderToolbar();
  renderDetails();
  renderStatusbar();
  document.querySelectorAll("#list-head [data-sort]").forEach((h) => {
    h.classList.toggle("sorted", h.dataset.sort === state.sort.key);
    h.classList.toggle("asc", state.sort.asc);
  });
}

let renderPending = false;
function scheduleRender() {
  if (renderPending) return;
  renderPending = true;
  requestAnimationFrame(() => { renderPending = false; render(); });
}

function removeRows(ids) {
  for (const id of ids) {
    const r = rowCache.get(id);
    rowCache.delete(id);
    state.downloads.delete(id);
    state.selected.delete(id);
    speedHist.delete(id);
    if (!r) continue;
    if (r.isConnected && !reduceMotion.matches) {
      r.classList.remove("enter", "just-done");
      r.classList.add("leave");
      const gone = () => r.remove();
      r.addEventListener("animationend", gone, { once: true });
      setTimeout(gone, 450);
    } else r.remove();
  }
  scheduleRender();
}

// ------------------------------------------------------------------ sidebar

let navKey = "";
function renderNav() {
  const all = [...state.downloads.values()];
  const counts = {
    all: all.length,
    active: all.filter((d) => d.status === "Downloading").length,
    unfinished: all.filter((d) => d.status !== "Completed").length,
    completed: all.filter((d) => d.status === "Completed").length,
    error: all.filter((d) => d.status === "Error").length,
  };
  const plain = state.queueFilter == null && state.categoryFilter == null;
  document.querySelectorAll("#filters li").forEach((li) => {
    li.querySelector(".count").textContent = counts[li.dataset.filter] || "";
    li.classList.toggle("active", plain && li.dataset.filter === state.filter);
  });
  const cats = state.settings?.categories ?? [];
  const catCounts = cats.map((c) => all.filter((d) => categoryOf(d.name) === c.name).length);
  const qCounts = state.queues.map((q) => all.filter((d) => d.queue_id === q.id).length);
  const key = JSON.stringify([state.queues, cats.map((c) => c.name), catCounts, qCounts, state.queueFilter, state.categoryFilter]);
  if (key !== navKey) {
    navKey = key;
    const ul = $("queues");
    ul.replaceChildren(...state.queues.map((q, i) => {
      const li = el("li");
      li.classList.toggle("active", state.queueFilter === q.id);
      const dot = el("span", "q-dot" + (q.active ? " on" : ""));
      dot.title = q.active ? "Running" : "Stopped";
      const edit = el("button", "icon-btn tiny q-edit");
      edit.type = "button";
      edit.title = "Edit queue";
      edit.append(icon("edit"));
      edit.addEventListener("click", (e) => { e.stopPropagation(); openQueueDialog(q); });
      li.append(dot, el("span", "label", q.name));
      const sch = q.schedule;
      if (sch && (sch.start_enabled || sch.stop_enabled)) {
        const badge = el("span", "sched-badge");
        badge.append(icon("calendar"));
        badge.title = scheduleText(sch);
        li.append(badge);
      }
      li.append(el("span", "count", qCounts[i] ? String(qCounts[i]) : ""), edit);
      li.addEventListener("click", () => setView({ queue: q.id }));
      return li;
    }));
    $("categories").replaceChildren(...cats.map((c, i) => {
      const li = el("li");
      li.classList.toggle("active", state.categoryFilter === c.name);
      li.append(icon("tag"), el("span", "label", c.name), el("span", "count", catCounts[i] ? String(catCounts[i]) : ""));
      li.addEventListener("click", () => setView({ category: c.name }));
      return li;
    }));
  }
  movePill();
}

let pillPlaced = false;
function movePill() {
  const pill = $("nav-pill");
  const active = document.querySelector("#side-scroll .nav li.active");
  pill.classList.toggle("off", !active);
  if (!active) return;
  if (!pillPlaced) pill.style.transition = "none";
  const scroller = $("side-scroll");
  const top = active.getBoundingClientRect().top - scroller.getBoundingClientRect().top + scroller.scrollTop;
  pill.style.transform = `translateY(${top}px)`;
  pill.style.height = `${active.offsetHeight}px`;
  if (!pillPlaced) { void pill.offsetWidth; pill.style.transition = ""; pillPlaced = true; }
}

function setView({ filter = "all", queue = null, category = null }) {
  const same = state.filter === filter && state.queueFilter === queue && state.categoryFilter === category;
  state.filter = filter;
  state.queueFilter = queue;
  state.categoryFilter = category;
  if (!same) {
    // New view: rows slide in again.
    $("rows").replaceChildren();
    $("rows").scrollTop = 0;
  }
  render();
}

let lastTitle = "";
function renderTitle(n) {
  const names = { all: "All downloads", active: "Downloading", unfinished: "Unfinished", completed: "Completed", error: "Failed" };
  const title = state.queueFilter != null ? (state.queues.find((q) => q.id === state.queueFilter)?.name ?? "Queue")
    : state.categoryFilter ?? names[state.filter];
  const h = $("view-title");
  if (title !== lastTitle) {
    lastTitle = title;
    h.textContent = title;
    if (!reduceMotion.matches) replay(h, "swap");
  }
  $("view-count").textContent = n ? String(n) : "";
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
  setIcon(btn.querySelector("svg"), q?.active ? "stop" : "play");
  $("queue-toggle-text").textContent = q ? (q.active ? `Stop "${q.name}"` : `Start "${q.name}"`) : "Start queue";
}

// ------------------------------------------------------------------ speed graphs

const SPARK_N = 60;
const speedHist = new Map(); // id -> recent speeds
const totalHist = [];
function pushSample(arr, v) {
  arr.push(v);
  if (arr.length > SPARK_N) arr.splice(0, arr.length - SPARK_N);
}

function drawSpark(canvas, data) {
  const dpr = window.devicePixelRatio || 1;
  const w = canvas.clientWidth, h = canvas.clientHeight;
  if (!w || !h) return;
  if (canvas.width !== Math.round(w * dpr) || canvas.height !== Math.round(h * dpr)) {
    canvas.width = Math.round(w * dpr);
    canvas.height = Math.round(h * dpr);
  }
  const ctx = canvas.getContext("2d");
  ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
  ctx.clearRect(0, 0, w, h);
  if (data.length < 2) return;
  const css = getComputedStyle(document.documentElement);
  const rgb = css.getPropertyValue("--accent-rgb").trim();
  const max = Math.max(...data, 1) * 1.2;
  const step = w / (SPARK_N - 1);
  const pts = data.map((v, i) => [w - (data.length - 1 - i) * step, h - 2 - (v / max) * (h - 6)]);
  ctx.beginPath();
  ctx.moveTo(pts[0][0], pts[0][1]);
  for (let i = 1; i < pts.length; i++) {
    const [x0, y0] = pts[i - 1], [x1, y1] = pts[i];
    const cx = (x0 + x1) / 2;
    ctx.bezierCurveTo(cx, y0, cx, y1, x1, y1);
  }
  ctx.strokeStyle = `rgba(${rgb}, 0.95)`;
  ctx.lineWidth = 1.6;
  ctx.stroke();
  ctx.lineTo(pts[pts.length - 1][0], h);
  ctx.lineTo(pts[0][0], h);
  ctx.closePath();
  const g = ctx.createLinearGradient(0, 0, 0, h);
  g.addColorStop(0, `rgba(${rgb}, 0.32)`);
  g.addColorStop(1, `rgba(${rgb}, 0)`);
  ctx.fillStyle = g;
  ctx.fill();
}
function drawSparks() {
  drawSpark($("spark-total"), totalHist);
  const id = Number($("details").dataset.id);
  if ($("details").classList.contains("open")) drawSpark($("d-spark"), speedHist.get(id) ?? []);
}
setInterval(() => {
  const total = [...state.downloads.values()].filter((d) => d.status === "Downloading").reduce((s, d) => s + d.speed, 0);
  pushSample(totalHist, total);
  drawSpark($("spark-total"), totalHist);
}, 1000);

// ------------------------------------------------------------------ details

function renderDetails() {
  const sel = selectedDownloads();
  const box = $("details");
  if (sel.length !== 1) { box.classList.remove("open"); return; }
  const d = sel[0];
  box.classList.add("open");
  if (box.dataset.id !== String(d.id)) {
    box.dataset.id = d.id;
    $("d-connections").value = d.connections;
    $("d-limit").value = Math.round(d.speed_limit / 1024);
    fillQueueSelect($("d-queue"), d.queue_id);
  }
  setBadge($("d-icon"), d);
  $("d-name").textContent = d.name;
  $("d-name").title = d.name;
  const busy = busyText(d);
  $("d-sub").textContent = [busy ? `${busy}…` : d.torrent?.seeding ? "Seeding" : statusText[d.status], hostOf(d.link)].filter(Boolean).join(" · ");
  $("d-link").textContent = d.link;
  $("d-link").title = d.link;
  const sep = d.folder.endsWith("\\") || d.folder.endsWith("/") ? "" : navigator.userAgent.includes("Windows") ? "\\" : "/";
  const path = `${d.folder}${sep}${d.name}`;
  $("d-path").textContent = path;
  $("d-path").title = path;

  // tiles
  const live = d.status === "Downloading" && !busy;
  $("t-down").textContent = d.status === "Completed" ? fmtBytes(d.content_length ?? d.downloaded) : fmtBytes(d.downloaded);
  $("t-down-sub").textContent = d.status === "Completed" ? "done" : d.content_length ? `of ${fmtBytes(d.content_length)} · ${Math.floor(progressOf(d) * 100)}%` : d.segments ? `${d.segments[0]} of ${d.segments[1]} pieces` : "size unknown";
  $("t-speed").textContent = live ? fmtSpeed(d.speed) || "0 B/s" : d.torrent?.seeding ? `↑ ${fmtSpeed(d.torrent.upload_speed) || "0 B/s"}` : "—";
  $("t-eta").textContent = live && d.eta_seconds != null ? fmtEta(d.eta_seconds) : busy ? `${busy}…` : "—";
  $("t-eta-sub").textContent = d.complete_time ? `finished ${relTime(d.complete_time)}` : `added ${relTime(d.date_added)}`;
  if (d.torrent) {
    const t = d.torrent;
    $("t-conn-label").textContent = "Peers";
    $("t-conn").textContent = d.status === "Downloading" || t.seeding ? String(t.peers) : "—";
    $("d-active").textContent = `uploaded ${fmtBytes(t.uploaded)}`;
  } else if (d.kind === "Media") {
    $("t-conn-label").textContent = "Format";
    $("t-conn").textContent = formatLabel[d.media_format] ?? "Video";
    $("d-active").textContent = d.processing ? "merging video and audio" : "via yt-dlp";
  } else if (d.kind === "Hls") {
    $("t-conn-label").textContent = "Pieces";
    $("t-conn").textContent = d.segments ? `${d.segments[0]} / ${d.segments[1]}` : "—";
    $("d-active").textContent = "video stream";
  } else {
    $("t-conn-label").textContent = "Connections";
    $("t-conn").textContent = d.status === "Downloading" ? String(d.active_connections) : String(d.connections);
    $("d-active").textContent = d.status === "Downloading" ? `of ${d.connections}` : "when running";
  }
  drawSpark($("d-spark"), speedHist.get(d.id) ?? []);

  if (d.kind === "Hls") $("d-resume").textContent = "Yes (video stream, finished pieces are kept)";
  else if (d.kind === "Torrent") $("d-resume").textContent = "Yes (pieces already on disk are checked and kept)";
  else if (d.kind === "Media") $("d-resume").textContent = "Yes (continues where it stopped)";
  else $("d-resume").textContent = d.resume_support == null ? "Unknown until started" : d.resume_support ? "Yes" : "No (restarts from the beginning)";

  const showErr = !!d.error;
  $("d-error").textContent = d.error ?? "";
  document.querySelector(".d-error-k").classList.toggle("hidden", !showErr);

  const scan = $("d-scan");
  scan.className = "";
  if (d.scanning) scan.textContent = "Scanning with Microsoft Defender…";
  else if (!d.scan) scan.textContent = d.status === "Completed" ? "Not scanned" : "After it finishes";
  else if (d.scan.result === "clean") { scan.textContent = "No threats found (Microsoft Defender)"; scan.className = "d-ok"; }
  else if (d.scan.result === "threat") { scan.textContent = `Threat found: ${d.scan.detail}`; scan.className = "error-text"; }
  else { scan.textContent = `Not scanned: ${d.scan.detail}`; scan.className = "muted"; }

  const ex = $("d-extract");
  let exText = "";
  ex.className = "";
  if (d.extracting) exText = "Extracting…";
  else if (d.extracted?.result === "extracted") { exText = `Extracted to ${d.extracted.detail}`; ex.className = "d-ok ellipsis"; }
  else if (d.extracted?.result === "failed") { exText = `Not extracted: ${d.extracted.detail}`; ex.className = "error-text"; }
  else if (d.extract && d.status !== "Completed") exText = "Will be extracted when it finishes";
  ex.textContent = exText;
  ex.title = exText;
  ex.classList.toggle("hidden", !exText);
  document.querySelector(".d-extract-k").classList.toggle("hidden", !exText);
  $("d-extracted").classList.toggle("hidden", d.extracted?.result !== "extracted");

  $("d-open").disabled = d.status !== "Completed";
  const bar = $("d-parts");
  const parts = d.status === "Completed" ? [[0, 1, 1]] : d.parts;
  while (bar.children.length > parts.length) bar.lastChild.remove();
  while (bar.children.length < parts.length) bar.append(el("i"));
  parts.forEach(([from, , cur], k) => {
    const i = bar.children[k];
    i.className = d.status === "Completed" ? "done" : "";
    i.style.left = `${from * 100}%`;
    i.style.width = `${Math.max(0, cur - from) * 100}%`;
  });
}

function renderStatusbar() {
  const active = [...state.downloads.values()].filter((d) => d.status === "Downloading");
  const total = active.reduce((s, d) => s + d.speed, 0);
  $("sb-speed").textContent = fmtSpeed(total) || "0 B/s";
  $("sb-active").textContent = active.length ? `${active.length} downloading` : "Idle";
  $("speed-card").classList.toggle("live", total > 0);
  const lim = state.speedNow;
  $("sb-limit").classList.toggle("hidden", !(lim.limit > 0));
  $("sb-limit-text").textContent = lim.limit > 0 ? `Limited to ${fmtSpeed(lim.limit)}${lim.scheduled ? " · scheduled" : ""}` : "";
}

function fillQueueSelect(select, value) {
  select.replaceChildren(...state.queues.map((q) => {
    const o = el("option", null, q.name);
    o.value = q.id;
    return o;
  }));
  select.value = value ?? 0;
}

// ------------------------------------------------------------------ list interaction

function visibleIds() {
  return [...$("rows").children].filter((r) => !r.classList.contains("leave")).map((r) => Number(r.dataset.id));
}

$("rows").addEventListener("click", (e) => {
  const r = e.target.closest(".dl-row");
  if (!r) { state.selected.clear(); render(); return; }
  const id = Number(r.dataset.id);
  if (e.shiftKey && state.lastClicked != null) {
    const ids = visibleIds();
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

function primaryAction(d) {
  if (d.status === "Completed") call("open_file", { id: d.id }).catch(() => {});
  else if (d.status === "Downloading") call("pause_downloads", { ids: [d.id] }).catch(() => {});
  else call("start_downloads", { ids: [d.id] }).catch(() => {});
}
$("rows").addEventListener("dblclick", (e) => {
  const r = e.target.closest(".dl-row");
  const d = r && state.downloads.get(Number(r.dataset.id));
  if (d) primaryAction(d);
});

function hideMenu() { $("ctx").classList.add("hidden"); }
$("rows").addEventListener("contextmenu", (e) => {
  e.preventDefault();
  const r = e.target.closest(".dl-row");
  if (!r) return;
  const id = Number(r.dataset.id);
  if (!state.selected.has(id)) { state.selected = new Set([id]); state.lastClicked = id; render(); }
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
  menu.querySelector("[data-act=extracted]").classList.toggle("hidden", !(one && one.extracted?.result === "extracted"));
  menu.classList.add("hidden");
  void menu.offsetWidth;
  menu.classList.remove("hidden");
  const { innerWidth: w, innerHeight: h } = window;
  const rect = menu.getBoundingClientRect();
  const flipX = e.clientX + rect.width > w - 4;
  const flipY = e.clientY + rect.height > h - 4;
  menu.style.left = `${flipX ? Math.max(4, e.clientX - rect.width) : e.clientX}px`;
  menu.style.top = `${flipY ? Math.max(4, e.clientY - rect.height) : e.clientY}px`;
  menu.style.setProperty("--ox", flipX ? "100%" : "0");
  menu.style.setProperty("--oy", flipY ? "100%" : "0");
});
document.addEventListener("click", (e) => { if (!e.target.closest("#ctx")) hideMenu(); });
window.addEventListener("blur", hideMenu);
$("rows").addEventListener("scroll", hideMenu);

$("ctx").addEventListener("click", async (e) => {
  const act = e.target.closest("li")?.dataset.act;
  if (!act) return;
  hideMenu();
  const sel = selectedDownloads();
  const ids = sel.map((d) => d.id);
  try {
    switch (act) {
      case "open": await call("open_file", { id: ids[0] }); break;
      case "folder": await call("show_in_folder", { id: ids[0] }); break;
      case "extracted": await call("open_extracted", { id: ids[0] }); break;
      case "copy": await navigator.clipboard.writeText(sel[0].link); toast("Link copied"); break;
      case "resume": await call("start_downloads", { ids }); break;
      case "pause": await call("pause_downloads", { ids }); break;
      case "restart": openNewDialog({ link: sel[0].link }); break;
      case "delete": openDeleteDialog(); break;
    }
  } catch { /* toast shown */ }
});

document.querySelectorAll("#list-head [data-sort]").forEach((h) =>
  h.addEventListener("click", () => {
    const key = h.dataset.sort;
    state.sort = { key, asc: state.sort.key === key ? !state.sort.asc : key === "name" };
    render();
  }),
);

document.querySelectorAll("#filters li").forEach((li) => li.addEventListener("click", () => setView({ filter: li.dataset.filter })));

$("search").addEventListener("input", (e) => { state.search = e.target.value.trim().toLowerCase(); render(); });
$("search").addEventListener("keydown", (e) => {
  if (e.key !== "Escape") return;
  e.stopPropagation();
  e.target.value = "";
  state.search = "";
  e.target.blur();
  render();
});

// ------------------------------------------------------------------ toolbar and keyboard

$("btn-new").addEventListener("click", () => openNewDialog({}));
$("btn-resume").addEventListener("click", () => call("start_downloads", { ids: [...state.selected] }).catch(() => {}));
$("btn-pause").addEventListener("click", () => call("pause_downloads", { ids: [...state.selected] }).catch(() => {}));
$("btn-delete").addEventListener("click", () => openDeleteDialog());
$("btn-settings").addEventListener("click", () => openSettings());
$("btn-new-queue").addEventListener("click", () => openQueueDialog(null));
$("btn-queue-toggle").addEventListener("click", async () => {
  const q = currentQueue();
  if (!q) return;
  try { await call(q.active ? "stop_queue" : "start_queue", { id: q.id }); } catch { /* toast shown */ }
});
$("sb-limit").addEventListener("click", () => openSettings("t-downloads"));
$("d-close").addEventListener("click", () => { state.selected.clear(); render(); });

function moveSelection(delta, extend) {
  const ids = visibleIds();
  if (!ids.length) return;
  const cur = ids.indexOf(state.lastClicked);
  const next = ids[Math.max(0, Math.min(ids.length - 1, cur < 0 ? (delta > 0 ? 0 : ids.length - 1) : cur + delta))];
  if (extend) state.selected.add(next);
  else state.selected = new Set([next]);
  state.lastClicked = next;
  render();
  rowCache.get(next)?.scrollIntoView({ block: "nearest", behavior: reduceMotion.matches ? "auto" : "smooth" });
}

document.addEventListener("keydown", (e) => {
  if (document.querySelector("dialog[open]")) return;
  const k = e.key.toLowerCase();
  if (e.ctrlKey && k === "f") { e.preventDefault(); $("search").focus(); $("search").select(); return; }
  if (e.ctrlKey && k === "n") { e.preventDefault(); openNewDialog({}); return; }
  if (e.target.matches("input, select, textarea")) return;
  if (e.ctrlKey && k === "a") {
    e.preventDefault();
    state.selected = new Set(visibleIds());
    render();
  } else if (e.key === "Delete" && state.selected.size) openDeleteDialog();
  else if (e.key === "ArrowDown" || e.key === "ArrowUp") { e.preventDefault(); moveSelection(e.key === "ArrowDown" ? 1 : -1, e.shiftKey); }
  else if (e.key === "Escape") { hideMenu(); if (state.selected.size) { state.selected.clear(); render(); } }
  else if (e.key === "Enter" && state.selected.size === 1) primaryAction(selectedDownloads()[0]);
  else if (e.key === " " && state.selected.size) {
    e.preventDefault();
    const sel = selectedDownloads();
    const anyRunning = sel.some((d) => d.status === "Downloading");
    const ids = sel.map((d) => d.id);
    call(anyRunning ? "pause_downloads" : "start_downloads", { ids }).catch(() => {});
  }
});

// details edits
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
$("d-extracted").addEventListener("click", () => call("open_extracted", { id: Number($("details").dataset.id) }).catch(() => {}));
$("d-copy").addEventListener("click", async () => {
  const d = state.downloads.get(Number($("details").dataset.id));
  if (d) { await navigator.clipboard.writeText(d.link); toast("Link copied"); }
});

// ------------------------------------------------------------------ new download

let probeSeq = 0;
let probeTimer;
let lastProbe = null;
let mediaInfo = null;

function setInfo(text, { busy = false, good = false } = {}) {
  const i = $("n-info");
  const changed = i.textContent !== text;
  i.textContent = text;
  i.classList.toggle("busy", busy);
  i.classList.toggle("good", good);
  if (changed && !reduceMotion.matches) replay(i, "anim");
}

// ---- torrents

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
  clearMedia();
  torrentInfo = info;
  const files = info.files.filter((f) => !f.padding);
  const single = files.length === 1 && !files[0].path.includes("/");
  setInfo(`Torrent · ${files.length} file${files.length === 1 ? "" : "s"} · ${fmtBytes(info.total_length)}`, { good: true });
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
  syncExtract();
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
  setInfo(message, { busy: true });
  try {
    const info = await run();
    if (seq !== probeSeq) return;
    showTorrent(info);
  } catch (e) {
    if (seq !== probeSeq) return;
    setInfo(`Could not open the torrent: ${e}`);
  }
}

$("n-torrent-file").addEventListener("click", async () => {
  try {
    const info = await invoke("pick_torrent_file");
    if (!info) return;
    ++probeSeq;
    $("n-link").value = "";
    $("n-dup").classList.add("hidden");
    showTorrent(info);
  } catch (e) { setInfo(`Could not open the torrent: ${e}`); }
});
$("n-files-all").addEventListener("click", () => { $("n-files").querySelectorAll("input").forEach((c) => { c.checked = true; }); updateTorrentSelection(); });
$("n-files-none").addEventListener("click", () => { $("n-files").querySelectorAll("input").forEach((c) => { c.checked = false; }); updateTorrentSelection(); });

// ---- video sites

const VIDEO_HEIGHTS = [2160, 1440, 1080, 720, 480, 360];
const heightNote = { 2160: " (4K)", 1440: " (2K)", 1080: " (Full HD)", 720: " (HD)" };
function mediaExt(fmt) { return fmt === "audio" ? "m4a" : fmt === "mp3" ? "mp3" : "mp4"; }

function clearMedia() {
  mediaInfo = null;
  $("n-media").classList.add("hidden");
  $("n-media-setup").classList.add("hidden");
  $("n-name").placeholder = "(from server)";
}

function showMedia(info) {
  mediaInfo = info;
  lastProbe = null;
  $("n-media-setup").classList.add("hidden");
  $("n-media").classList.remove("hidden");
  replay($("n-media"), "media-card");
  $("n-media-title").textContent = info.title;
  $("n-media-title").title = info.title;
  const meta = [
    info.site,
    info.uploader,
    info.duration ? fmtDuration(info.duration) : null,
    info.playlist ? `playlist of ${info.playlist_count ?? "several"} videos: the first one is downloaded` : null,
  ].filter(Boolean).join(" · ");
  $("n-media-meta").textContent = meta;
  const sel = $("n-quality");
  sel.replaceChildren();
  const max = Math.max(0, ...info.heights);
  const opt = (v, t) => { const o = el("option", null, t); o.value = v; sel.append(o); };
  opt("best", max ? `Best quality (${max}p)` : "Best quality");
  for (const h of VIDEO_HEIGHTS) if (max >= h) opt(`${h}p`, `${h}p${heightNote[h] ?? ""}`);
  if (info.has_audio || max) { opt("audio", "Audio only (M4A)"); opt("mp3", "Audio only (MP3)"); }
  sel.value = "best";
  $("n-quality-row").classList.remove("hidden");
  $("n-conn-wrap").classList.add("hidden");
  $("n-advanced").classList.add("hidden");
  updateMediaName();
  setInfo(max ? `Video found · up to ${max}p${info.duration ? ` · ${fmtDuration(info.duration)}` : ""}` : "Media found", { good: true });
  syncExtract();
}
function updateMediaName() {
  if (!mediaInfo) return;
  $("n-name").placeholder = `${mediaInfo.title}.${mediaExt($("n-quality").value)}`;
}
$("n-quality").addEventListener("change", updateMediaName);

let toolsInstalling = null;
function installTools() {
  toolsInstalling ??= invoke("install_media_tools").finally(() => { toolsInstalling = null; });
  return toolsInstalling;
}
function showToolsProgress(text, pct) {
  document.querySelectorAll(".tools-progress").forEach((p) => {
    p.classList.remove("hidden");
    p.querySelector(".label").textContent = text;
    p.querySelector("i").style.width = `${pct ?? 0}%`;
  });
}
function hideToolsProgress() { document.querySelectorAll(".tools-progress").forEach((p) => p.classList.add("hidden")); }
listen("tools-progress", (e) => {
  const [what, got, total] = e.payload;
  const pct = total ? Math.min(100, Math.floor((got / total) * 100)) : null;
  showToolsProgress(`Downloading ${what}… ${pct != null ? `${pct}% of ${fmtBytes(total)}` : fmtBytes(got)}`, pct);
});
async function setupTools(btn) {
  btn.classList.add("busy");
  btn.disabled = true;
  showToolsProgress("Starting…", 0);
  try {
    await installTools();
    toast("Video downloads are ready");
    return true;
  } catch (e) {
    toast(`Could not set up video downloads: ${e}`, true);
    return false;
  } finally {
    btn.classList.remove("busy");
    btn.disabled = false;
    hideToolsProgress();
    refreshToolsStatus();
  }
}
$("n-media-install").addEventListener("click", async () => {
  if (await setupTools($("n-media-install"))) runProbe();
});

/** Look for a video on a web page; returns whether the dialog now shows something for it. */
async function tryMedia(link, seq, why) {
  let st;
  try { st = await invoke("media_tools_status"); } catch { return false; }
  if (seq !== probeSeq) return true;
  if (!(st.ytdlp && st.ffmpeg)) {
    $("n-media-setup").classList.remove("hidden");
    setInfo(why);
    return true;
  }
  setInfo("Looking for a video on this page…", { busy: true });
  try {
    const info = await invoke("probe_media", { link });
    if (seq !== probeSeq) return true;
    showMedia(info);
    return true;
  } catch (e) {
    if (seq !== probeSeq) return true;
    setInfo(`${why} No video was found on it: ${e}`);
    return true;
  }
}

// ---- archives and duplicates

const ARCHIVE_RE = /\.(zip|7z|rar|tar|tgz|tbz2?|txz|tzst|tar\.(gz|bz2|xz|zst))$/i;
const isArchiveName = (n) => ARCHIVE_RE.test(n) && !/\.part0*([2-9]|\d{2,})\.rar$/i.test(n);
function syncExtract() {
  const name = $("n-name").value.trim() || lastProbe?.suggested_name || "";
  const show = !torrentInfo && !mediaInfo && !lastProbe?.hls && isArchiveName(name);
  const row = $("n-extract-row");
  const was = !row.classList.contains("hidden");
  row.classList.toggle("hidden", !show);
  if (show && !was && !row.dataset.touched) $("n-extract").checked = state.settings?.extract?.enabled ?? true;
}
$("n-extract").addEventListener("change", () => { $("n-extract-row").dataset.touched = "1"; });

let dupSeq = 0;
async function checkDuplicates(link) {
  const seq = ++dupSeq;
  const box = $("n-dup");
  if (!link) { box.classList.add("hidden"); return; }
  const dups = await invoke("find_duplicates", { link }).catch(() => []);
  if (seq !== dupSeq) return;
  if (!dups.length) { box.classList.add("hidden"); return; }
  const d = dups[0];
  const when = d.complete_time ? `finished ${relTime(d.complete_time)}` : `added ${relTime(d.date_added)}`;
  const file = d.status === "Completed" ? (d.file_exists ? ", file is still there" : ", the file was moved or deleted") : "";
  const more = dups.length > 1 ? ` (+${dups.length - 1} more)` : "";
  $("n-dup-text").textContent = `Already in your list: "${d.name}", ${statusText[d.status].toLowerCase()}, ${when}${file}${more}`;
  box.dataset.id = d.id;
  const wasHidden = box.classList.contains("hidden");
  box.classList.remove("hidden");
  if (wasHidden) replay(box, "banner");
}
$("n-dup-show").addEventListener("click", async () => {
  const id = Number($("n-dup").dataset.id);
  await hideDialog($("dlg-new"));
  $("search").value = "";
  state.search = "";
  setView({ filter: "all" });
  state.selected = new Set([id]);
  state.lastClicked = id;
  render();
  const r = rowCache.get(id);
  if (r) { r.scrollIntoView({ block: "center", behavior: "smooth" }); replay(r, "flash"); }
});

function openNewDialog({ link = "", name = "", headers = {}, page = "", kind = "", torrent = null }) {
  clearTorrent();
  clearMedia();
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
  setInfo("Paste a link to check it.");
  $("n-dup").classList.add("hidden");
  $("n-extract-row").classList.add("hidden");
  $("n-extract-row").dataset.touched = "";
  $("form-new").dataset.headers = JSON.stringify(headers);
  $("n-quality-row").classList.add("hidden");
  $("n-quality").replaceChildren();
  $("n-advanced").open = false;
  fillQueueSelect($("n-queue"), state.queueFilter ?? 0);
  lastProbe = null;
  showDialog($("dlg-new"));
  if (torrent) showTorrent(torrent);
  else if (link) runProbe();
  else $("n-link").focus();
}

function newRequest(start) {
  const common = {
    link: $("n-link").value.trim(),
    folder: chosenFolder($("n-folder").value),
    speed_limit: Math.max(0, Number($("n-limit").value) || 0) * 1024,
    queue_id: Number($("n-queue").value),
    start,
  };
  if (torrentInfo) {
    const sel = selectedTorrentFiles();
    const all = torrentInfo.files.filter((f) => !f.padding).length;
    return {
      ...common,
      kind: "Torrent",
      torrent: torrentInfo.info_hash,
      torrent_files: $("n-torrent").classList.contains("hidden") || sel.length === all ? null : sel,
      name: $("n-name").value.trim() || null,
    };
  }
  if (mediaInfo) {
    return {
      ...common,
      kind: "Media",
      media_format: $("n-quality").value || "best",
      media_title: mediaInfo.title,
      name: $("n-name").dataset.user ? $("n-name").value.trim() || null : null,
    };
  }
  return {
    ...common,
    headers: JSON.parse($("form-new").dataset.headers || "{}"),
    username: $("n-user").value || null,
    password: $("n-pass").value || null,
    download_page: $("n-page").value.trim() || null,
    user_agent: null,
    name: $("n-name").value.trim() || null,
    connections: Number($("n-connections").value) || null,
    checksum: $("n-checksum").value.trim() || null,
    content_length: lastProbe?.content_length ?? null,
    kind: lastProbe?.hls || $("form-new").dataset.kind === "hls" ? "Hls" : null,
    hls_variant: lastProbe?.hls && $("n-quality").value ? $("n-quality").value : null,
    extract: $("n-extract-row").classList.contains("hidden") ? null : $("n-extract").checked,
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
  clearMedia();
  checkDuplicates(/^(https?:\/\/|magnet:\?)/i.test(link) ? link : "");
  if (isMagnet(link)) {
    inspectTorrent(() => invoke("inspect_torrent", { magnet: link }), "Getting the torrent's details from other peers… (this can take a minute)");
    return;
  }
  if (isTorrentUrl(link)) {
    inspectTorrent(() => invoke("inspect_torrent_url", { url: link }), "Reading the .torrent file…");
    return;
  }
  if (!/^https?:\/\//i.test(link)) {
    ++probeSeq;
    setInfo(link ? "Use an http://, https:// or magnet: link." : "Paste a link to check it.");
    showQuality(null);
    syncExtract();
    return;
  }
  const seq = ++probeSeq;
  setInfo("Checking link…", { busy: true });
  lastProbe = null;
  try {
    const info = await invoke("probe", { req: newRequest(false) });
    if (seq !== probeSeq) return;
    const type = (info.content_type || "").toLowerCase();
    // A web page: look for a video on it (YouTube and other sites).
    if (!info.hls && type.includes("text/html") && $("form-new").dataset.kind !== "hls") {
      if (await tryMedia(link, seq, "This link is a web page, not a file.")) return;
    }
    lastProbe = info;
    if (!$("n-name").dataset.user) $("n-name").value = info.suggested_name;
    showQuality(info.hls);
    syncExtract();
    if (info.hls) {
      const h = info.hls;
      const dur = h.duration_secs != null ? fmtEta(Math.round(h.duration_secs)) : "unknown length";
      setInfo(`Video stream (HLS) · ${dur} · ${h.container.toUpperCase()}${h.encrypted ? " · AES-128 encrypted" : ""}`, { good: true });
      return;
    }
    // A .torrent file served under another name: open it as a torrent.
    if (type.includes("x-bittorrent")) {
      inspectTorrent(() => invoke("inspect_torrent_url", { url: link }), "Reading the .torrent file…");
      return;
    }
    const size = info.content_length != null ? fmtBytes(info.content_length) : "unknown size";
    setInfo(`${size} · ${info.resume_support ? "resumable, multi-connection" : "not resumable (single connection)"}${info.content_type ? " · " + info.content_type : ""}`, { good: true });
  } catch (e) {
    if (seq !== probeSeq) return;
    lastProbe = null;
    showQuality(null);
    // Some video sites refuse plain requests; yt-dlp may still read them.
    const st = await invoke("media_tools_status").catch(() => null);
    if (seq !== probeSeq) return;
    if (st?.ytdlp && st?.ffmpeg && !/\.(zip|exe|msi|iso|7z|rar|pdf|mp4|mkv|mp3)$/i.test(link.split(/[?#]/)[0])) {
      setInfo("Looking for a video on this page…", { busy: true });
      try {
        const m = await invoke("probe_media", { link });
        if (seq !== probeSeq) return;
        showMedia(m);
        return;
      } catch { /* show the first error */ }
      if (seq !== probeSeq) return;
    }
    setInfo(`Could not check link: ${e}`);
  }
}

$("n-link").addEventListener("input", () => { clearTimeout(probeTimer); probeTimer = setTimeout(runProbe, 450); });
$("n-link").addEventListener("paste", () => { clearTimeout(probeTimer); probeTimer = setTimeout(runProbe, 30); });
$("n-name").addEventListener("input", (e) => { e.target.dataset.user = e.target.value ? "1" : ""; syncExtract(); });
$("n-browse").addEventListener("click", async () => { const f = await invoke("pick_folder"); if (f) $("n-folder").value = f; });

async function submitNew(start) {
  $("n-error").textContent = "";
  const btn = $(start ? "n-start" : "n-add");
  btn.classList.add("busy");
  try {
    const id = await invoke("add_download", { req: newRequest(start) });
    await hideDialog($("dlg-new"));
    state.selected = new Set([id]);
    state.lastClicked = id;
    await refreshAll();
    const r = rowCache.get(id);
    if (r) r.scrollIntoView({ block: "nearest", behavior: "smooth" });
  } catch (e) {
    $("n-error").textContent = String(e);
  } finally {
    btn.classList.remove("busy");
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
    invoke("find_duplicates", { link: it.link }).then((d) => {
      if (!d.length) return;
      cb.checked = false;
      const tag = el("span", "tag", "Downloaded before");
      tag.title = `"${d[0].name}", ${statusText[d[0].status].toLowerCase()}, added ${relTime(d[0].date_added)}`;
      li.append(tag);
    }).catch(() => {});
  });
  $("b-folder").value = state.settings?.default_folder ?? "";
  fillQueueSelect($("b-queue"), 0);
  $("b-error").textContent = "";
  showDialog($("dlg-batch"));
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
  await hideDialog($("dlg-batch"));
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
  showDialog($("dlg-delete"));
}
$("del-ok").addEventListener("click", async () => {
  const ids = [...state.selected];
  const deleteFiles = $("del-files").checked;
  hideDialog($("dlg-delete"));
  try {
    await call("remove_downloads", { ids, deleteFiles });
    removeRows(ids);
    toast(ids.length === 1 ? "Download removed" : `${ids.length} downloads removed`);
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
  showDialog($("dlg-queue"));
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
    await hideDialog($("dlg-queue"));
    refreshAll();
  } catch (e) { $("q-error").textContent = String(e); }
});
$("q-delete").addEventListener("click", async () => {
  try {
    await invoke("delete_queue", { id: editingQueue.id });
    if (state.queueFilter === editingQueue.id) state.queueFilter = null;
    await hideDialog($("dlg-queue"));
    refreshAll();
  } catch (e) { $("q-error").textContent = String(e); }
});

// ------------------------------------------------------------------ settings

function selectTab(t, instant = false) {
  document.querySelectorAll(".tab").forEach((x) => x.classList.toggle("active", x === t));
  document.querySelectorAll(".tab-page").forEach((p) => {
    const on = p.id === t.dataset.tab;
    const was = !p.classList.contains("hidden");
    p.classList.toggle("hidden", !on);
    if (on && !was && !instant) replay(p, "show");
  });
  slideTo($("tab-ind"), t, instant);
  if (t.dataset.tab === "t-video") refreshToolsStatus();
}
document.querySelectorAll(".tab").forEach((t) => t.addEventListener("click", () => selectTab(t)));

function selectThemeOption(value, instant = false) {
  const btns = [...document.querySelectorAll("#s-theme [data-theme-opt]")];
  const b = btns.find((x) => x.dataset.themeOpt === value) ?? btns[0];
  btns.forEach((x) => x.classList.toggle("on", x === b));
  slideTo($("s-theme-thumb"), b, instant);
}
document.querySelectorAll("#s-theme [data-theme-opt]").forEach((b) =>
  b.addEventListener("click", (e) => {
    settingsTheme = b.dataset.themeOpt;
    selectThemeOption(settingsTheme);
    applyTheme(settingsTheme, { x: e.clientX, y: e.clientY });
  }),
);
let settingsSaved = false;
$("dlg-settings").addEventListener("close", () => {
  // Cancelled: undo the theme preview.
  if (!settingsSaved && settingsTheme != null) applyTheme(state.settings?.app?.theme ?? "system");
  settingsTheme = null;
});

function ruleRow(r) {
  const row = el("div", "rule");
  const days = el("div", "day-chips");
  dayNames.forEach((n, i) => {
    const b = el("button", "day-chip" + (r.days.includes(i) ? " on" : ""), n.slice(0, 2));
    b.type = "button";
    b.dataset.day = i;
    b.title = n;
    b.addEventListener("click", () => b.classList.toggle("on"));
    days.append(b);
  });
  const t = (label, input) => { const s = el("span", "t", label); s.append(input); return s; };
  const from = el("input", "r-from");
  from.type = "time";
  from.value = minuteToTime(r.start_minute);
  const to = el("input", "r-to");
  to.type = "time";
  to.value = minuteToTime(r.end_minute);
  const lim = el("input", "r-limit");
  lim.type = "number";
  lim.min = "0";
  lim.value = Math.round(r.limit / 1024);
  const del = el("button", "icon-btn");
  del.type = "button";
  del.title = "Remove rule";
  del.append(icon("trash"));
  del.addEventListener("click", () => { row.classList.add("leave"); setTimeout(() => row.remove(), 220); });
  const lt = el("span", "t");
  lt.append(lim, document.createTextNode("KB/s"));
  row.append(days, t("from", from), t("to", to), lt, el("span", "grow"), del);
  return row;
}
$("s-add-rule").addEventListener("click", () => {
  if ($("s-rules").children.length >= 32) return;
  $("s-rules").append(ruleRow({ days: [0, 1, 2, 3, 4], start_minute: 540, end_minute: 1080, limit: 1048576 }));
});
function collectRules() {
  return [...$("s-rules").querySelectorAll(".rule:not(.leave)")].map((row) => {
    const days = [...row.querySelectorAll(".day-chip.on")].map((b) => Number(b.dataset.day));
    if (!days.length) throw "Each speed rule needs at least one day.";
    return {
      days,
      start_minute: timeToMinute(row.querySelector(".r-from").value),
      end_minute: timeToMinute(row.querySelector(".r-to").value),
      limit: Math.max(0, Number(row.querySelector(".r-limit").value) || 0) * 1024,
    };
  });
}

async function refreshToolsStatus() {
  let st;
  try { st = await invoke("media_tools_status"); } catch { return; }
  const ready = st.ytdlp && st.ffmpeg;
  $("s-media-status").textContent = ready
    ? `Ready · yt-dlp ${st.ytdlp} · FFmpeg ${st.ffmpeg}`
    : st.ytdlp || st.ffmpeg ? "Partly set up: click Set up to finish" : "Not set up (about 115 MB)";
  $("s-media-install").textContent = ready ? "Update" : "Set up";
  $("s-media-remove").classList.toggle("hidden", !(st.ytdlp || st.ffmpeg));
}
$("s-media-install").addEventListener("click", () => setupTools($("s-media-install")));
$("s-media-remove").addEventListener("click", async () => {
  try { await call("uninstall_media_tools"); toast("Video download tools removed"); } catch { /* toast shown */ }
  refreshToolsStatus();
});

async function openSettings(tab) {
  const s = await call("get_settings");
  state.settings = s;
  settingsSaved = false;
  settingsTheme = null;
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
  $("s-clipboard").checked = s.app.clipboard_watch;
  $("s-update-auto").checked = s.updates.auto_check;
  $("s-update-repo").value = s.updates.repo;
  $("s-update-token").value = s.updates.token;
  invoke("update_status").then(showUpdateStatus).catch(() => {});
  $("s-minfree").value = Math.round(s.min_free_space / 1048576);
  $("s-rules").replaceChildren(...s.speed_schedule.map(ruleRow));
  $("s-extract").checked = s.extract.enabled;
  $("s-extract-delete").checked = s.extract.delete_archive;
  $("s-media-auto").checked = s.media.auto_update;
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
  showDialog($("dlg-settings"));
  const t = document.querySelector(`.tab[data-tab="${tab ?? "t-general"}"]`) ?? document.querySelector(".tab");
  selectTab(t, true);
  selectThemeOption(s.app.theme, true);
}
function syncProxyFields() {
  const manual = $("s-proxy-mode").value === "manual";
  for (const id of ["s-proxy-url", "s-proxy-user", "s-proxy-pass"]) $(id).disabled = !manual;
}
$("s-proxy-mode").addEventListener("change", syncProxyFields);

function categoryRow(c) {
  const row = el("div", "cat-row row");
  const name = el("input", "cat-name");
  name.type = "text";
  name.value = c.name;
  name.placeholder = "Name";
  const ext = el("input", "cat-ext");
  ext.type = "text";
  ext.value = c.extensions.join(" ");
  ext.placeholder = "zip rar 7z";
  ext.spellcheck = false;
  const del = el("button", "icon-btn");
  del.type = "button";
  del.title = "Remove category";
  del.append(icon("x"));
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
  try {
    s.speed_schedule = collectRules();
  } catch (e) {
    $("s-error").textContent = String(e);
    selectTab(document.querySelector('.tab[data-tab="t-downloads"]'));
    return;
  }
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
  s.app = {
    ...s.app,
    close_to_tray: $("s-tray").checked,
    start_with_windows: $("s-autostart").checked,
    notify_on_complete: $("s-notify-done").checked,
    notify_on_error: $("s-notify-err").checked,
    deep_links: $("s-deeplinks").checked,
    sound_when_done: $("s-sound-done").checked,
    clipboard_watch: $("s-clipboard").checked,
    theme: settingsTheme ?? s.app.theme,
  };
  s.updates = { auto_check: $("s-update-auto").checked, repo: $("s-update-repo").value.trim(), token: $("s-update-token").value.trim() };
  s.min_free_space = Math.max(0, Number($("s-minfree").value) || 0) * 1048576;
  s.extract = { enabled: $("s-extract").checked, delete_archive: $("s-extract-delete").checked };
  s.media = { ...s.media, auto_update: $("s-media-auto").checked };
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
  $("s-save").classList.add("busy");
  try {
    state.settings = await invoke("save_settings", { settings: s });
    settingsSaved = true;
    await hideDialog($("dlg-settings"));
    applyTheme(state.settings.app.theme);
    navKey = "";
    render();
    refreshSpeedNow();
    toast("Settings saved");
  } catch (e) {
    $("s-error").textContent = String(e);
  } finally {
    $("s-save").classList.remove("busy");
  }
});

// ------------------------------------------------------------------ data

async function refreshSpeedNow() {
  try { state.speedNow = await invoke("speed_limit_now"); } catch { /* keep */ }
  renderStatusbar();
}

async function refreshAll() {
  const [list, queues, settings, status] = await Promise.all([
    invoke("list_downloads"), invoke("list_queues"), invoke("get_settings"), invoke("integration_status"),
  ]);
  state.downloads = new Map(list.map((d) => [d.id, d]));
  state.queues = queues;
  state.settings = settings;
  if (settingsTheme == null) applyTheme(settings.app.theme);
  $("sb-integration").textContent = status;
  render();
}

listen("downloads-updated", (e) => {
  for (const d of e.payload) {
    const prev = state.downloads.get(d.id);
    if (prev && prev.status !== "Completed" && d.status === "Completed") justDone.add(d.id);
    state.downloads.set(d.id, d);
    let h = speedHist.get(d.id);
    if (d.status === "Downloading") {
      if (!h) { h = []; speedHist.set(d.id, h); }
      pushSample(h, d.speed);
    } else if (h) pushSample(h, 0);
  }
  scheduleRender();
});
listen("downloads-removed", (e) => removeRows(e.payload));
listen("queues-changed", (e) => { state.queues = e.payload; scheduleRender(); });
listen("settings-changed", async () => {
  state.settings = await invoke("get_settings");
  if (settingsTheme == null) applyTheme(state.settings.app.theme);
  navKey = "";
  scheduleRender();
});
listen("speed-limit", (e) => { state.speedNow = e.payload; renderStatusbar(); });
listen("integration-status", (e) => { $("sb-integration").textContent = e.payload; });
function showIncoming(items) {
  if (!items?.length) return;
  document.querySelectorAll("dialog[open]").forEach((d) => { if (d.id !== "dlg-power") d.close(); });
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
  const b = $("s-check-update");
  b.disabled = true;
  b.classList.add("busy");
  $("s-update-status").textContent = "Checking…";
  try { showUpdateStatus(await invoke("check_for_updates")); }
  catch (e) { $("s-update-status").textContent = `Update check failed: ${e}`; }
  finally { b.disabled = false; b.classList.remove("busy"); }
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
const ARC = 2 * Math.PI * 19;
let powerTimer = null;
function closePowerDialog() {
  clearInterval(powerTimer);
  powerTimer = null;
  hideDialog($("dlg-power"));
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
    $("power-arc").style.strokeDashoffset = String(ARC * (1 - left / seconds));
  };
  $("power-arc").style.strokeDasharray = String(ARC);
  clearInterval(powerTimer);
  tick();
  powerTimer = setInterval(tick, 250);
  showDialog($("dlg-power"));
  $("power-cancel").focus();
});
listen("power-cancelled", closePowerDialog);
$("power-cancel").addEventListener("click", cancelPower);
// Esc closes the dialog: treat it as Cancel, never as "go ahead".
$("dlg-power").addEventListener("cancel", (e) => { e.preventDefault(); cancelPower(); });

// ------------------------------------------------------------------ drag and drop

// Block the web view's own context menu and file drops (no navigation away from the app).
document.addEventListener("contextmenu", (e) => { if (!e.target.closest(".dl-row, input")) e.preventDefault(); });
let dragDepth = 0;
const draggingLink = (e) => [...(e.dataTransfer?.types ?? [])].some((t) => t === "text/uri-list" || t === "text/plain");
window.addEventListener("dragenter", (e) => {
  e.preventDefault();
  if (!draggingLink(e) || document.querySelector("dialog[open]")) return;
  if (dragDepth++ === 0) $("drop").classList.remove("hidden");
});
window.addEventListener("dragleave", () => { if (dragDepth > 0 && --dragDepth === 0) $("drop").classList.add("hidden"); });
window.addEventListener("dragover", (e) => e.preventDefault());
window.addEventListener("drop", (e) => {
  e.preventDefault();
  dragDepth = 0;
  $("drop").classList.add("hidden");
  const text = e.dataTransfer?.getData("text/uri-list") || e.dataTransfer?.getData("text/plain");
  const link = text?.split(/\r?\n/).find((l) => /^(https?:\/\/|magnet:\?)/i.test(l.trim()));
  if (link) openNewDialog({ link: link.trim() });
});
window.addEventListener("resize", () => { movePill(); drawSparks(); });

// ------------------------------------------------------------------ start

invoke("ui_env").then((env) => {
  document.documentElement.classList.toggle("mica", !!env.mica);
  $("brand-version").textContent = `Manager · v${env.version}`;
}).catch(() => {});

refreshAll()
  .catch((e) => toast(`Failed to load: ${e}`, true))
  // Links that arrived while the window was loading (abdm:// links, the browser extension).
  .then(() => incomingReady)
  .then(() => invoke("frontend_ready"))
  .then((batches) => showIncoming((batches || []).flat()))
  .catch(() => {});
refreshSpeedNow();
invoke("update_status").then((st) => { if (st.available) { $("update-text").dataset.version = st.available.version; showUpdateBanner(st.available); } }).catch(() => {});

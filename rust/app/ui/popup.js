// "Download file info" (a link clicked in the browser) and a download's progress window,
// which becomes "Download complete". Each popup only ever acts on its own link or download:
// the app looks that up by the window, not by anything this page sends.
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

// ------------------------------------------------------------------ formatting (as in app.js)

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
const rtf = new Intl.RelativeTimeFormat(undefined, { numeric: "auto" });
function relTime(ms) {
  const diff = (ms - Date.now()) / 1000;
  const steps = [[60, "second"], [3600, "minute"], [86400, "hour"], [604800, "day"], [2629800, "week"], [31557600, "month"], [Infinity, "year"]];
  let prev = 1;
  for (const [lim, unit] of steps) {
    if (Math.abs(diff) < lim) return rtf.format(Math.round(diff / prev), unit);
    prev = lim;
  }
  return "";
}
function hostOf(link) {
  try { return new URL(link).hostname.replace(/^www\./, ""); } catch { return ""; }
}
const extOf = (name) => { const i = name.lastIndexOf("."); return i > 0 && name.length - i <= 6 ? name.slice(i + 1).toLowerCase() : ""; };
const TYPES = [
  ["video", "video", /^(mp4|mkv|webm|avi|mov|wmv|flv|m4v|ts|m3u8|3gp|mpg|mpeg)$/],
  ["audio", "music", /^(mp3|m4a|aac|flac|wav|ogg|opus|wma|alac)$/],
  ["archive", "archive", /^(zip|rar|7z|tar|gz|bz2|xz|zst|tgz|iso|cab)$/],
  ["image", "image", /^(jpe?g|png|gif|webp|bmp|svg|heic|avif|tiff?)$/],
  ["doc", "doc", /^(pdf|docx?|xlsx?|pptx?|txt|epub|md|csv|odt|rtf)$/],
  ["app", "app", /^(exe|msi|msix|appx|apk|dmg|deb|rpm|appimage)$/],
];
function setBadge(badge, name, iconOverride) {
  const e = extOf(name || "");
  let [t, ic] = ["file", "file"];
  for (const [tt, ii, re] of TYPES) if (re.test(e)) { [t, ic] = [tt, ii]; break; }
  badge.className = `file-badge big t-${t}`;
  badge.querySelector("use").setAttribute("href", `#i-${iconOverride || ic}`);
}
const ARCHIVE_RE = /\.(zip|7z|rar|tar|tgz|tbz2?|txz|tzst|tar\.(gz|bz2|xz|zst))$/i;
const isArchiveName = (n) => ARCHIVE_RE.test(n) && !/\.part0*([2-9]|\d{2,})\.rar$/i.test(n);
const statusText = { Added: "Added", Paused: "Paused", Downloading: "Downloading", Completed: "Completed", Error: "Failed" };

// ------------------------------------------------------------------ window

const darkMQ = matchMedia("(prefers-color-scheme: dark)");
let theme = "system";
function applyTheme(t) {
  theme = t || "system";
  document.documentElement.dataset.theme = theme === "light" || theme === "dark" ? theme : darkMQ.matches ? "dark" : "light";
}
darkMQ.addEventListener("change", () => applyTheme(theme));

/** Size the window to what is shown. */
function fit() {
  const shown = document.querySelector(".popup:not(.hidden)");
  if (!shown) return;
  requestAnimationFrame(() => invoke("popup_fit", { height: Math.ceil(shown.getBoundingClientRect().height) }).catch(() => {}));
}
const close = () => invoke("popup_close").catch(() => {});
function setTitle(text) {
  document.title = text;
  try { window.__TAURI__.window.getCurrentWindow().setTitle(text).catch(() => {}); } catch { /* not allowed: keep the page title */ }
}

// ------------------------------------------------------------------ "Download file info"

let settings = null;
let item = null;
let probeSeq = 0;
let lastProbe = null;
let nameTouched = false;

function setInfo(text, { busy = false, good = false } = {}) {
  const i = $("a-info");
  i.textContent = text;
  i.classList.toggle("busy", busy);
  i.classList.toggle("good", good);
}
function showError(text) {
  $("a-error").textContent = text || "";
  $("a-error").classList.toggle("hidden", !text);
  fit();
}
function currentName() {
  return $("a-name").value.trim() || lastProbe?.suggested_name || item?.suggested_name || "";
}
function syncName() {
  const n = currentName();
  $("a-title").textContent = n || hostOf($("a-link").value) || "Download";
  $("a-title").title = n;
  setBadge($("a-badge"), n);
  const archive = isArchiveName(n);
  $("a-extract-row").classList.toggle("hidden", !archive);
  if (archive && !$("a-extract-row").dataset.touched) $("a-extract").checked = !!settings?.extract?.enabled;
}

function request(start) {
  const folder = $("a-folder").value.trim();
  return {
    link: $("a-link").value.trim(),
    folder: !folder || folder === settings?.default_folder ? null : folder,
    name: $("a-name").value.trim() || null,
    queue_id: Number($("a-queue").value) || 0,
    content_length: lastProbe?.content_length ?? null,
    extract: $("a-extract-row").classList.contains("hidden") ? null : $("a-extract").checked,
    start,
  };
}

async function probe() {
  const link = $("a-link").value.trim();
  const seq = ++probeSeq;
  lastProbe = null;
  syncName();
  checkDuplicates(link);
  if (!/^https?:\/\//i.test(link)) {
    setInfo(link ? "Use an http:// or https:// link." : "Enter the address of the file.");
    return;
  }
  setInfo("Checking link…", { busy: true });
  try {
    // The browser's headers only go with the link they came with (the app checks too).
    const req = { link, headers: link === item.link.trim() ? item.headers : {}, download_page: link === item.link.trim() ? item.download_page : null };
    const info = await invoke("probe", { req });
    if (seq !== probeSeq) return;
    const type = (info.content_type || "").toLowerCase();
    // A web page (a video site) or a stream: the main window's dialog can pick a quality.
    if (info.hls || (type.includes("text/html") && link === item.link.trim())) {
      setInfo("This is a video page: opening it in AB Download Manager…", { busy: true });
      invoke("popup_to_main").catch((e) => setInfo(String(e)));
      return;
    }
    lastProbe = info;
    if (!nameTouched) $("a-name").placeholder = info.suggested_name || "(from server)";
    syncName();
    const size = info.content_length != null ? fmtBytes(info.content_length) : "Unknown size";
    const resume = info.resume_support ? "Resumable" : "Not resumable";
    setInfo([hostOf(info.final_url || link), size, resume].filter(Boolean).join(" · "), { good: true });
  } catch (e) {
    if (seq !== probeSeq) return;
    setInfo(`Could not check the link: ${e}`);
  }
}

let dupSeq = 0;
async function checkDuplicates(link) {
  const seq = ++dupSeq;
  const box = $("a-dup");
  const dups = /^https?:\/\//i.test(link) ? await invoke("find_duplicates", { link }).catch(() => []) : [];
  if (seq !== dupSeq) return;
  if (!dups.length) {
    if (!box.classList.contains("hidden")) { box.classList.add("hidden"); fit(); }
    return;
  }
  const d = dups[0];
  const when = d.complete_time ? `finished ${relTime(d.complete_time)}` : `added ${relTime(d.date_added)}`;
  const file = d.status === "Completed" ? (d.file_exists ? ", file is still there" : ", the file was moved or deleted") : "";
  $("a-dup-text").textContent = `Already in your list: "${d.name}", ${statusText[d.status].toLowerCase()}, ${when}${file}`;
  box.classList.remove("hidden");
  fit();
}

async function submit(start) {
  showError("");
  const btn = $(start ? "a-start" : "a-later");
  btn.classList.add("busy");
  $("a-start").disabled = $("a-later").disabled = true;
  try {
    await invoke("popup_add", { req: request(start) });
  } catch (e) {
    showError(String(e));
    $("a-start").disabled = $("a-later").disabled = false;
  } finally {
    btn.classList.remove("busy");
  }
}

async function initAdd(it) {
  item = it;
  const queues = await invoke("list_queues").catch(() => []);
  $("a-queue").replaceChildren(...queues.map((q) => { const o = el("option", null, q.name); o.value = q.id; return o; }));
  $("a-queue").value = queues.some((q) => q.id === 0) ? 0 : queues[0]?.id ?? 0;
  $("a-link").value = it.link;
  $("a-name").value = it.suggested_name || "";
  nameTouched = !!it.suggested_name;
  $("a-folder").value = settings.default_folder || "";
  $("add").classList.remove("hidden");
  setTitle("Download file info");
  syncName();
  probe();

  let timer = 0;
  $("a-link").addEventListener("input", () => { clearTimeout(timer); timer = setTimeout(probe, 600); });
  $("a-name").addEventListener("input", () => { nameTouched = !!$("a-name").value.trim(); syncName(); });
  $("a-extract").addEventListener("change", () => { $("a-extract-row").dataset.touched = "1"; });
  $("a-browse").addEventListener("click", async () => {
    const f = await invoke("pick_folder").catch(() => null);
    if (f) $("a-folder").value = f;
  });
  $("add").addEventListener("submit", (e) => { e.preventDefault(); submit(true); });
  $("a-later").addEventListener("click", () => submit(false));
  $("a-cancel").addEventListener("click", close);
  $("a-start").focus();
}

// ------------------------------------------------------------------ progress / complete

let dl = null;
let doneShown = false;

function progressOf(d) {
  if (d.status === "Completed") return 1;
  if (d.segments && d.segments[1]) return Math.min(1, d.segments[0] / d.segments[1]);
  return d.content_length ? Math.min(1, d.downloaded / d.content_length) : 0;
}
function busyText(d) {
  if (d.scanning) return "Scanning for viruses";
  if (d.extracting) return "Extracting";
  if (d.processing) return "Processing";
  return null;
}

function renderParts(d) {
  const bar = $("p-parts");
  const parts = d.status === "Completed" ? [[0, 1, 1]] : d.parts || [];
  while (bar.children.length > parts.length) bar.lastChild.remove();
  while (bar.children.length < parts.length) bar.append(el("i"));
  parts.forEach(([from, , cur], k) => {
    const i = bar.children[k];
    i.className = d.status === "Completed" ? "done" : "";
    i.style.left = `${from * 100}%`;
    i.style.width = `${Math.max(0, cur - from) * 100}%`;
  });
  bar.classList.toggle("hidden", !parts.length);

  // One line per connection (part of the file), like IDM's details.
  const list = $("p-conns");
  const rows = d.parts || [];
  while (list.children.length > rows.length) list.lastChild.remove();
  while (list.children.length < rows.length) {
    const li = el("li");
    li.append(el("span", null, `#${list.children.length + 1}`), el("div", "bar"), el("span"));
    li.children[1].append(el("i"));
    list.append(li);
  }
  rows.forEach(([from, to, cur], k) => {
    const li = list.children[k];
    const p = to > from ? Math.min(1, Math.max(0, (cur - from) / (to - from))) : 1;
    const live = d.status === "Downloading" && p < 1;
    li.children[1].className = `bar${p >= 1 ? " done" : live ? " live" : " paused"}`;
    li.children[1].firstChild.style.width = `${p * 100}%`;
    li.children[2].textContent = `${Math.floor(p * 100)}%`;
  });
  $("p-conns").previousElementSibling.textContent = rows.length ? `Connections (${d.status === "Downloading" ? d.active_connections : 0} active of ${rows.length})` : "Connections: none yet";
}

function render(d) {
  dl = d;
  const busy = busyText(d);
  const done = d.status === "Completed" && !busy;
  if (done) return showDone(d);
  const p = progressOf(d);
  const known = d.content_length || d.segments;
  const live = d.status === "Downloading" && !busy;
  const pct = known ? Math.floor(p * 100) : null;
  $("p-name").textContent = d.name;
  $("p-name").title = d.name;
  $("p-host").textContent = d.link;
  $("p-host").title = d.link;
  setBadge($("p-badge"), d.name);
  $("p-pct").textContent = pct != null ? `${pct}%` : "";
  const kicker = $("p-kicker");
  kicker.textContent = busy ? `${busy}…` : d.status === "Error" ? "Download failed" : d.status === "Downloading" ? "Downloading" : statusText[d.status] ?? d.status;
  kicker.className = `p-kicker${d.status === "Error" ? " err" : ""}`;
  setTitle(`${pct != null ? `${pct}% ` : ""}${d.name}`);

  const bar = $("p-bar");
  bar.className = "bar" + (busy ? " busy" : d.status === "Error" ? " err" : live ? (known ? " live" : " live indet") : d.status === "Completed" ? " done" : " paused");
  bar.firstChild.style.width = `${(busy && !known ? 1 : p) * 100}%`;
  renderParts(d);

  const status = $("p-status");
  status.textContent = d.status === "Error" && d.error ? d.error : busy ? `${busy}…` : d.status === "Downloading" ? (d.speed > 0 ? "Receiving data…" : "Connecting…") : statusText[d.status] ?? d.status;
  status.className = d.status === "Error" ? "err" : "";
  $("p-size").textContent = d.content_length != null ? fmtBytes(d.content_length) : d.segments ? `${d.segments[1]} pieces` : "Unknown";
  $("p-down").textContent = d.content_length ? `${fmtBytes(d.downloaded)} (${(p * 100).toFixed(1)}%)` : d.segments ? `${d.segments[0]} of ${d.segments[1]} pieces (${fmtBytes(d.downloaded)})` : fmtBytes(d.downloaded);
  $("p-speed").textContent = live ? fmtSpeed(d.speed) || "0 B/s" : "—";
  $("p-eta").textContent = live && d.eta_seconds != null ? fmtEta(d.eta_seconds) : "—";
  $("p-resume").textContent = d.kind === "Hls" ? "Yes (finished pieces are kept)" : d.resume_support == null ? "Unknown until it starts" : d.resume_support ? "Yes" : "No (restarts from the beginning)";

  const toggle = $("p-toggle");
  const running = d.status === "Downloading";
  toggle.querySelector("use").setAttribute("href", running ? "#i-pause" : d.status === "Error" ? "#i-refresh" : "#i-play");
  toggle.lastChild.textContent = running ? "Pause" : d.status === "Error" ? "Retry" : "Resume";
  toggle.disabled = !!busy;

  const limitOn = $("p-limit-on");
  if (document.activeElement !== $("p-limit") && document.activeElement !== limitOn) {
    limitOn.checked = d.speed_limit > 0;
    $("p-limit").value = d.speed_limit > 0 ? Math.round(d.speed_limit / 1024) : $("p-limit").value || 500;
    $("p-limit").disabled = !limitOn.checked;
  }
}

function showDone(d) {
  if (!settings.app.complete_window) { close(); return; }
  if (doneShown) return;
  doneShown = true;
  setTitle("Download complete");
  $("p-kicker").textContent = "Download complete";
  $("p-kicker").className = "p-kicker ok";
  $("p-name").textContent = d.name;
  $("p-name").title = d.name;
  $("p-host").textContent = d.link;
  setBadge($("p-badge"), d.name);
  $("p-pct").textContent = "100%";
  $("p-bar").className = "bar done";
  $("p-bar").firstChild.style.width = "100%";
  $("p-parts").classList.add("hidden");
  $("p-facts").classList.add("hidden");
  $("p-details").classList.add("hidden");
  $("p-done").classList.remove("hidden");
  $("p-done-size").textContent = fmtBytes(d.content_length ?? d.downloaded);
  const sep = d.folder.includes("/") && !d.folder.includes("\\") ? "/" : "\\";
  const path = `${d.folder.replace(/[\\/]+$/, "")}${sep}${d.name}`;
  $("p-done-path").textContent = path;
  $("p-done-path").title = path;
  const ex = d.extracted;
  const exText = ex?.result === "extracted" ? `Yes, to ${ex.detail}` : ex?.result === "failed" ? `No: ${ex.detail}` : "";
  $("p-done-extra").textContent = exText;
  $("p-done-extra").title = exText;
  $("p-done-extra").classList.toggle("hidden", !exText);
  $("p-done-extra-k").classList.toggle("hidden", !exText);
  $("p-more").classList.add("hidden");
  $("p-toggle").classList.add("hidden");
  $("p-folder").classList.remove("hidden");
  $("p-open").classList.remove("hidden");
  $("p-cancel").textContent = "Close";
  $("p-open").focus();
  fit();
}

async function initProgress(id) {
  const d = await invoke("get_download", { id });
  if (!d) { close(); return; }
  $("prog").classList.remove("hidden");
  render(d);

  listen("downloads-updated", (e) => {
    const next = e.payload.find((x) => x.id === id);
    if (next) render(next);
  });
  listen("downloads-removed", (e) => { if (e.payload.includes(id)) close(); });

  $("p-toggle").addEventListener("click", () => {
    const cmd = dl.status === "Downloading" ? "pause_downloads" : "start_downloads";
    invoke(cmd, { ids: [id] }).catch((e) => { $("p-status").textContent = String(e); });
  });
  // Cancel stops the download (it stays in the list, resumable); Close only closes.
  $("p-cancel").addEventListener("click", async () => {
    if (!doneShown && dl.status === "Downloading") await invoke("pause_downloads", { ids: [id] }).catch(() => {});
    close();
  });
  $("p-more").addEventListener("click", () => {
    const open = $("p-details").classList.toggle("hidden") === false;
    $("p-more").classList.toggle("open", open);
    $("p-more").lastChild.textContent = open ? "Hide details" : "Show details";
    fit();
  });
  const applyLimit = () => {
    const on = $("p-limit-on").checked;
    $("p-limit").disabled = !on;
    const kb = Math.max(1, Number($("p-limit").value) || 0);
    invoke("set_speed_limit", { id, bytesPerSec: on ? kb * 1024 : 0 }).catch(() => {});
  };
  $("p-limit-on").addEventListener("change", applyLimit);
  $("p-limit").addEventListener("change", applyLimit);
  $("p-open").addEventListener("click", () => invoke("open_file", { id }).then(close).catch((e) => { $("p-done-path").textContent = String(e); }));
  $("p-folder").addEventListener("click", () => invoke("show_in_folder", { id }).then(close).catch(() => {}));
  $("p-never").addEventListener("change", async (e) => {
    try {
      const s = await invoke("get_settings");
      s.app.complete_window = !e.target.checked;
      settings = await invoke("save_settings", { settings: s });
    } catch { /* keep the window as it is */ }
  });
}

// ------------------------------------------------------------------ start

document.addEventListener("keydown", (e) => { if (e.key === "Escape") close(); });
document.addEventListener("contextmenu", (e) => { if (!e.target.closest("input")) e.preventDefault(); });
window.addEventListener("dragover", (e) => e.preventDefault());
window.addEventListener("drop", (e) => e.preventDefault());

(async () => {
  const [env, s, info] = await Promise.all([invoke("ui_env").catch(() => ({})), invoke("get_settings"), invoke("popup_info")]);
  settings = s;
  document.documentElement.classList.toggle("mica", !!env.mica);
  applyTheme(s.app.theme);
  listen("settings-changed", async () => {
    settings = await invoke("get_settings").catch(() => settings);
    applyTheme(settings.app.theme);
  });
  if (info.mode === "add") await initAdd(info.item);
  else if (info.mode === "progress") await initProgress(info.id);
  else { close(); return; }
  fit();
  invoke("popup_ready").catch(() => {});
})().catch(() => close());

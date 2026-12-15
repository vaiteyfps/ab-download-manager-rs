// The "download this copied link?" popup. It only shows what the app sends and answers
// with the app's clip_* commands; nothing is added before the New download dialog.
"use strict";

const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;
const $ = (id) => document.getElementById(id);
const LIFE_MS = 12000;
const icons = { file: "i-file", video: "i-video", torrent: "i-magnet" };
const titles = { file: "Download this file?", video: "Download this video?", torrent: "Download this torrent?" };
let hideTimer = null;
let remaining = LIFE_MS;
let started = 0;

function show(offer) {
  if (!offer) return;
  const card = $("card");
  $("badge-use").setAttribute("href", `#${icons[offer.kind] ?? "i-file"}`);
  $("title").textContent = titles[offer.kind] ?? titles.file;
  $("name").textContent = offer.name;
  $("name").title = offer.link;
  $("host").textContent = offer.host;
  card.classList.remove("hidden", "out");
  // Restart the entrance animation and the countdown line.
  card.style.animation = "none";
  void card.offsetWidth;
  card.style.animation = "";
  const t = $("timer");
  t.classList.remove("run");
  void t.offsetWidth;
  t.style.setProperty("--life", `${LIFE_MS}ms`);
  t.classList.add("run");
  remaining = LIFE_MS;
  arm();
}

function arm() {
  clearTimeout(hideTimer);
  started = Date.now();
  hideTimer = setTimeout(() => leave("clip_dismiss"), remaining);
}

function leave(cmd) {
  clearTimeout(hideTimer);
  const card = $("card");
  card.classList.add("out");
  setTimeout(() => {
    card.classList.add("hidden");
    invoke(cmd).catch(() => {});
  }, 230);
}

$("card").addEventListener("mouseenter", () => { clearTimeout(hideTimer); remaining -= Date.now() - started; });
$("card").addEventListener("mouseleave", () => { remaining = Math.max(2500, remaining); arm(); });
$("go").addEventListener("click", () => { clearTimeout(hideTimer); invoke("clip_accept").catch(() => {}); $("card").classList.add("hidden"); });
$("close").addEventListener("click", () => leave("clip_dismiss"));
$("never").addEventListener("click", () => leave("clip_disable"));
document.addEventListener("contextmenu", (e) => e.preventDefault());
document.addEventListener("keydown", (e) => { if (e.key === "Escape") leave("clip_dismiss"); });

listen("clip-offer", (e) => show(e.payload));
invoke("clip_current").then(show).catch(() => {});

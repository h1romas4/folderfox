const api = globalThis.browser ?? chrome;
const text = (id) => api.i18n.getMessage(id);
const $ = (id) => document.getElementById(id);

for (const el of document.querySelectorAll("[data-text]")) el.textContent = text(el.dataset.text);
document.documentElement.lang = api.i18n.getUILanguage();

// The plugin has put out a newer extension: the browser loads it on a reload.
api.storage.local.get({ newer: "" }).then(({ newer }) => {
  if (!newer || newer === api.runtime.getManifest().version) return;
  $("newerText").textContent = api.i18n.getMessage("newer", [newer]);
  $("newer").hidden = false;
});
$("reload").addEventListener("click", () => {
  const firefox = typeof browser !== "undefined" && api.runtime.getURL("").startsWith("moz-extension:");
  api.tabs.create({ url: firefox ? "about:debugging#/runtime/this-firefox" : `chrome://extensions/?id=${api.runtime.id}` });
});

for (const button of document.querySelectorAll("[data-kind]")) {
  button.addEventListener("click", async () => {
    const [tab] = await api.tabs.query({ active: true, currentWindow: true });
    if (!/^https?:/i.test(tab?.url ?? "")) {
      $("status").textContent = text("noPage");
      return;
    }
    const reply = await api.runtime.sendMessage({ type: "page", url: tab.url, kind: button.dataset.kind, tab: tab.id });
    $("status").textContent = text(reply?.ok ? "sent" : "noHost");
    if (reply?.ok) pollStatus(true);
  });
}

// ---- Audio tracks and live progress ----

const cleanTrack = (t) => (/^[A-Za-z0-9_-]{1,32}$/.test(t ?? "") ? t : "");
const cleanFormat = (f) => (["mp3", "m4a", "opus", "flac"].includes(f) ? f : "");
const trackSelect = $("track");
const formatSelect = $("audioFormat");

api.storage.local.get({ audioFormat: "" }).then(({ audioFormat }) => {
  formatSelect.value = cleanFormat(audioFormat);
});
formatSelect.addEventListener("change", () => api.storage.local.set({ audioFormat: cleanFormat(formatSelect.value) }));

async function loadTrackChoices() {
  const [tab] = await api.tabs.query({ active: true, currentWindow: true });
  if (!/^https?:/i.test(tab?.url ?? "")) return;
  let reply = null;
  try {
    reply = await api.runtime.sendMessage({ type: "tracks", url: tab.url, tab: tab.id });
  } catch {
    return;
  }
  const tracks = Array.isArray(reply?.tracks) ? reply.tracks : [];
  const { track: saved } = await api.storage.local.get({ track: "" });
  const chosen = cleanTrack(saved);
  if (tracks.length <= 1 && !chosen) {
    $("trackRow").hidden = true;
    return;
  }
  trackSelect.replaceChildren();
  const add = (value, label) => {
    const option = document.createElement("option");
    option.value = value;
    option.textContent = label;
    trackSelect.append(option);
  };
  add("", text("qualityBest"));
  for (const t of tracks) add(t.id, t.name || t.id);
  if (chosen && !tracks.some((t) => t.id === chosen)) add(chosen, chosen);
  trackSelect.value = chosen;
  $("trackRow").hidden = false;
}

trackSelect.addEventListener("change", () => api.storage.local.set({ track: cleanTrack(trackSelect.value) }));
api.storage.onChanged.addListener((changes, area) => {
  if (area === "local" && changes.track) trackSelect.value = cleanTrack(changes.track.newValue);
  if (area === "local" && changes.audioFormat) formatSelect.value = cleanFormat(changes.audioFormat.newValue);
});
loadTrackChoices();

let pollTimer = null;
let statusBusy = false;
let sawActive = false;
let finishTimer = null;
let activeIds = new Set();

function shareOf(jobs) {
  let done = 0;
  let total = 0;
  for (const j of jobs) {
    if (Number(j.total) > 0) {
      done += Number(j.done) || 0;
      total += Number(j.total) || 0;
    }
  }
  return total > 0 ? Math.min(1, done / total) : null;
}

function showProgress(line, share, indeterminate = false) {
  $("progress").hidden = false;
  $("progressText").textContent = line;
  $("progressText").title = line;
  $("progress").querySelector(".meter").classList.toggle("indet", indeterminate);
  $("progressFill").style.width = indeterminate ? "" : `${Math.round((share ?? 0) * 100)}%`;
}

function hideProgress() {
  $("progress").hidden = true;
}

async function pollStatus(soon = false) {
  if (statusBusy) return;
  if (pollTimer) {
    clearTimeout(pollTimer);
    pollTimer = null;
  }
  statusBusy = true;
  let reply = null;
  try {
    reply = await api.runtime.sendMessage({ type: "status" });
  } catch {
    reply = null;
  }
  statusBusy = false;
  const now = Date.now() / 1000;
  const active = (reply?.jobs || []).filter(
    (j) => ["queued", "paused"].includes(j.phase) || (j.phase === "running" && now - (Number(j.updated) || 0) < 600),
  );
  if (active.length) {
    sawActive = true;
    activeIds = new Set(active.map((j) => j.id));
    if (finishTimer) {
      clearTimeout(finishTimer);
      finishTimer = null;
    }
    const share = shareOf(active);
    const pct = share == null ? null : Math.round(share * 100);
    let line;
    if (active.length === 1) {
      const j = active[0];
      const state = j.phase === "paused" ? text("paused") : text("downloading");
      line = `${state}${pct == null ? "" : ` · ${pct}%`}${j.title ? ` · ${j.title}` : ""}`;
    } else {
      line = api.i18n.getMessage("progressMany", [String(active.length), String(pct ?? 0)]);
    }
    showProgress(line, share, share == null);
    pollTimer = setTimeout(() => pollStatus(), 700);
  } else if (sawActive) {
    sawActive = false;
    const ended = (reply?.jobs || []).find((j) => activeIds.has(j.id));
    const ok = !ended || ended.phase === "done";
    const key = ended?.phase === "failed" ? "buttonFailed" : ended?.phase === "cancelled" ? "buttonCancelled" : "buttonDone";
    activeIds.clear();
    showProgress(text(key), ok ? 1 : 0);
    finishTimer = setTimeout(() => {
      finishTimer = null;
      hideProgress();
    }, 1600);
    pollTimer = setTimeout(() => pollStatus(), 2000);
  } else {
    hideProgress();
    pollTimer = setTimeout(() => pollStatus(), soon ? 700 : 1500);
  }
}
pollStatus(true);

// What each option needs from the browser, asked for when it is switched on.
const NEEDS = {
  intercept: { permissions: ["downloads"] },
  cookies: { permissions: ["cookies"], origins: ["<all_urls>"] },
  media: { permissions: ["webRequest"], origins: ["<all_urls>"] },
  button: { permissions: ["webRequest"], origins: ["<all_urls>"] },
};

/** Gives back what no other option needs. */
async function giveBack(id) {
  const saved = await api.storage.local.get(Object.fromEntries(Object.keys(NEEDS).map((k) => [k, false])));
  const others = Object.keys(NEEDS).filter((k) => k !== id && saved[k]).map((k) => NEEDS[k]);
  const left = (what) => (NEEDS[id][what] ?? []).filter((p) => !others.some((o) => o[what]?.includes(p)));
  const [permissions, origins] = [left("permissions"), left("origins")];
  if (permissions.length || origins.length) await api.permissions.remove({ permissions, origins }).catch(() => {});
}

api.storage.local.get({ intercept: false, cookies: false, media: false, button: false, megabytes: 1 }).then((saved) => {
  $("megabytes").value = saved.megabytes;
  for (const id of Object.keys(NEEDS)) {
    api.permissions.contains(NEEDS[id]).then((has) => { $(id).checked = saved[id] && has; });
    $(id).addEventListener("change", async () => {
      const on = $(id).checked;
      // Saved first: the question of the browser may close this popup.
      api.storage.local.set({ [id]: on });
      if (on && !(await api.permissions.request(NEEDS[id]).catch(() => false))) {
        $(id).checked = false;
        api.storage.local.set({ [id]: false });
      }
      if (!on) giveBack(id);
      if (id === "media") showFiles(on && $(id).checked);
    });
  }
  if (saved.media) api.permissions.contains(NEEDS.media).then(showFiles);
});

api.storage.local.get({ buttonPlace: "center" }).then(({ buttonPlace }) => { $("buttonPlace").value = buttonPlace; });
$("buttonPlace").addEventListener("change", () => api.storage.local.set({ buttonPlace: $("buttonPlace").value }));

$("megabytes").addEventListener("change", () => {
  const value = Math.min(Math.max(Number($("megabytes").value) || 0, 0), 100000);
  $("megabytes").value = value;
  api.storage.local.set({ megabytes: value });
});

// ---- Files of the page ----

function size(bytes) {
  const units = text("units").split(" ");
  let u = 0;
  for (; bytes >= 1024 && u < 3; u++) bytes /= 1024;
  return `${bytes >= 100 || !u ? Math.round(bytes) : bytes.toFixed(1)} ${units[u]}`;
}

function time(seconds) {
  const two = (n) => String(Math.floor(n)).padStart(2, "0");
  const [h, m, s] = [Math.floor(seconds / 3600), Math.floor(seconds / 60) % 60, seconds % 60];
  return h ? `${h}:${two(m)}:${two(s)}` : `${m}:${two(s)}`;
}

/** Runs in the page: its links. */
function linksOfPage() {
  return [...document.querySelectorAll("a[href]")].slice(0, 5000).map((a) => ({ url: a.href, saves: a.hasAttribute("download") }));
}

async function filesOfPage(tab) {
  try {
    const [{ result }] = await api.scripting.executeScript({ target: { tabId: tab.id }, func: linksOfPage });
    const files = result.filter((l) => (/^https?:/i.test(l.url) && (l.saves || FILE_EXT.test(pathOf(l.url)))) || /^magnet:\?/i.test(l.url));
    return [...new Set(files.map((l) => l.url))].slice(0, 300).map((url) => ({ url, kind: "file" }));
  } catch {
    return []; // A page of the browser itself.
  }
}

function nameOf(item, tab) {
  if (item.kind === "stream") return tab.title || item.url;
  if (/^magnet:/i.test(item.url)) return new URLSearchParams(item.url.slice(8)).get("dn") || "magnet";
  const last = pathOf(item.url).split("/").pop();
  try {
    return decodeURIComponent(last) || item.url;
  } catch {
    return last;
  }
}

async function showFiles(on) {
  $("files").hidden = !on;
  if (!on) return;
  const [tab] = await api.tabs.query({ active: true, currentWindow: true });
  if (!tab) return;
  const [reply, files] = await Promise.all([api.runtime.sendMessage({ type: "media", tab: tab.id }), filesOfPage(tab)]);
  const rows = [...(reply?.list ?? []), ...files].map((item) => {
    const row = document.createElement("label");
    const box = Object.assign(document.createElement("input"), { type: "checkbox" });
    const about = document.createElement("span");
    const name = Object.assign(document.createElement("span"), { className: "name", textContent: nameOf(item, tab) });
    const facts = [
      item.kind === "file" ? "" : text(item.kind === "audio" ? "audio" : "video"),
      item.live ? text("live") : "",
      item.seconds && !item.live ? time(item.seconds) : "",
      item.size ? size(item.size) : "",
      /^https?:/i.test(item.url) ? new URL(item.url).host : "",
    ];
    about.append(name, Object.assign(document.createElement("span"), { className: "about", textContent: facts.filter(Boolean).join(" · ") }));
    row.title = item.url;
    row.append(box, about);
    let height = null;
    if (item.kind === "stream") {
      height = document.createElement("select");
      height.append(new Option(text("best"), ""), ...(item.heights ?? []).map((h) => new Option(`${h}p`, h)), new Option(text("audio"), "audio"));
      row.append(height);
    }
    const li = document.createElement("li");
    li.append(row);
    return { li, box, height, item };
  });
  $("found").replaceChildren(...rows.map((r) => r.li));
  $("nothing").hidden = rows.length > 0;
  const chosen = () => rows.filter((r) => r.box.checked);
  const count = () => {
    $("take").hidden = !rows.length;
    $("take").disabled = !chosen().length;
    $("take").textContent = `${text("take")} (${chosen().length})`;
  };
  rows.forEach((r) => r.box.addEventListener("change", count));
  count();
  $("take").onclick = async () => {
    const title = (tab.title ?? "").replace(/\s+/g, " ").trim().slice(0, 150);
    const links = chosen().map(({ item, height }) => {
      const link = { url: item.url, kind: "file", referer: tab.url };
      return item.kind === "stream" ? { ...link, kind: "video", stream: item.url, name: title, quality: height.value } : link;
    });
    const sent = await api.runtime.sendMessage({ type: "links", links });
    $("status").textContent = text(sent?.ok ? "sent" : "noHost");
    if (sent?.ok) pollStatus(true);
  };
}

// Hands links over to FolderFox through native messaging.

// Firefox loads media.js before this file, see the manifest.
if (typeof importScripts === "function") importScripts("media.js");

const api = globalThis.browser ?? chrome;
const HOST = "io.github.kitsuneorg.folderfox";
const text = (id) => api.i18n.getMessage(id);
const isLink = (url) => /^(https?|ftp):\/\//i.test(url ?? "") || /^magnet:\?/i.test(url ?? "");
const cleanTrack = (track) => (/^[A-Za-z0-9_-]{1,32}$/.test(track ?? "") ? track : "");
const cleanFormat = (format) => (["mp3", "m4a", "opus", "flac"].includes(format) ? format : "");

async function cookiesFor(...urls) {
  const { cookies } = await api.storage.local.get({ cookies: false });
  if (!cookies || !api.cookies) return [];
  try {
    const web = [...new Set(urls)].filter((url) => /^https?:/i.test(url ?? ""));
    const all = (await Promise.all(web.map((url) => api.cookies.getAll({ url })))).flat();
    return all.map(({ domain, hostOnly, path, secure, expirationDate, name, value }) =>
      ({ domain, hostOnly, path, secure, expirationDate: expirationDate ?? 0, name, value }));
  } catch {
    return [];
  }
}

/** Throws when FolderFox cannot be reached. */
async function sendAll(wanted) {
  const { track: savedTrack, audioFormat: savedFormat } = await api.storage.local.get({ track: "", audioFormat: "" });
  const links = [];
  for (const { url, kind, referer, name, stream, quality, track, audio_format } of wanted) {
    if (!isLink(url)) throw new Error("not a link");
    const cookies = await cookiesFor(url, stream);
    const chosen = cleanTrack(track ?? savedTrack);
    const format = cleanFormat(audio_format ?? savedFormat);
    links.push({ url, kind, agent: navigator.userAgent, referer, name, stream, quality, track: chosen, audio_format: format, cookies });
  }
  const reply = await api.runtime.sendNativeMessage(HOST, { type: "add", links });
  freshen(reply);
  if (!reply?.ok) throw new Error(reply?.error ?? "no answer");
  return { urls: links.map((l) => l.url) };
}

/**
 * The plugin was updated and has put out the new extension: the browser loads
 * it only when asked (a reload from the extension itself loses an unpacked
 * one), so the badge and the popup tell to.
 */
async function freshen(reply) {
  const theirs = reply?.version;
  if (!theirs) return;
  const newer = theirs === api.runtime.getManifest().version ? "" : theirs;
  const { newer: had } = await api.storage.local.get({ newer: "" });
  if (had === newer) return;
  await api.storage.local.set({ newer });
  await showNewer(newer);
}

async function showNewer(newer) {
  if (newer) await api.action.setBadgeBackgroundColor({ color: "#1565c0" });
  await api.action.setBadgeText({ text: newer ? "↑" : "" });
  await api.action.setTitle({ title: newer ? api.i18n.getMessage("newer", [newer]) : text("name") });
}

api.storage.local.get({ newer: "" }).then(({ newer }) => {
  // Loaded since: the note is over.
  if (newer === api.runtime.getManifest().version) freshen({ version: newer });
  else if (newer) showNewer(newer);
});

/** Asks the plugin for its version now and then. */
async function hello() {
  const { helloAt } = await api.storage.local.get({ helloAt: 0 });
  if (Date.now() - helloAt < 3600_000) return;
  await api.storage.local.set({ helloAt: Date.now() });
  try {
    freshen(await api.runtime.sendNativeMessage(HOST, { type: "hello" }));
  } catch {
    // The browser is not connected to FolderFox.
  }
}
api.runtime.onStartup.addListener(hello);
hello();

const send = (url, kind, extra = {}) => sendAll([{ url, kind, ...extra }]);

// ---- One video instead of a playlist page ----

const YT_HOST = /(^|\.)(youtube\.com|youtu\.be|youtube-nocookie\.com)$/i;

/** The address of the one video in a YouTube link (no list/index), or "". */
function youTubeVideoUrl(raw) {
  try {
    const u = new URL(raw);
    const host = u.hostname.toLowerCase();
    if (!YT_HOST.test(host)) return "";
    const good = (id) => /^[A-Za-z0-9_-]{11}$/.test(id ?? "");
    if (host === "youtu.be" || host.endsWith(".youtu.be")) {
      const id = u.pathname.split("/").filter(Boolean)[0];
      return good(id) ? `https://www.youtube.com/watch?v=${id}` : "";
    }
    const v = u.searchParams.get("v");
    if (v && good(v) && /^\/(?:watch|embed|shorts|live|v)\b/i.test(u.pathname)) {
      const short = /^\/shorts\/([A-Za-z0-9_-]{11})/.exec(u.pathname);
      return short ? `https://www.youtube.com/shorts/${short[1]}` : `https://www.youtube.com/watch?v=${v}`;
    }
    const m = /^\/(?:shorts|embed|live|v)\/([A-Za-z0-9_-]{11})/.exec(u.pathname);
    if (m) return `https://www.youtube.com/watch?v=${m[1]}`;
  } catch {
    // Not an address.
  }
  return "";
}

function isYouTubePlaylistPage(raw) {
  try {
    const u = new URL(raw);
    return YT_HOST.test(u.hostname) && /^\/playlist\/?$/i.test(u.pathname);
  } catch {
    return false;
  }
}

async function pageVideoId(tabId) {
  if (!Number.isInteger(tabId) || !api.scripting?.executeScript) return "";
  const pick = () => {
    const good = (v) => (typeof v === "string" && /^[A-Za-z0-9_-]{11}$/.test(v) ? v : "");
    try {
      const now = good(globalThis.ytInitialPlayerResponse?.videoDetails?.videoId);
      if (now) return now;
    } catch {
      // Page globals are not available.
    }
    const meta = good(document.querySelector('meta[itemprop="videoId"]')?.content);
    if (meta) return meta;
    const chosen = document.querySelector(
      '[selected] a[href*="watch?v="], ytd-playlist-panel-video-renderer[selected] a[href*="watch?v="]',
    );
    const links = chosen ? [chosen] : [...document.querySelectorAll('a[href*="watch?v="]')];
    for (const a of links) {
      try {
        const id = new URL(a.href, location.href).searchParams.get("v");
        if (good(id)) return good(id);
      } catch {
        // Skip a malformed link.
      }
    }
    return "";
  };
  for (const world of ["MAIN", undefined]) {
    try {
      const opts = { target: { tabId }, func: pick };
      if (world) opts.world = world;
      const [{ result }] = await api.scripting.executeScript(opts);
      if (typeof result === "string" && result) return result;
    } catch {
      // Try without the MAIN world (older Firefox).
    }
  }
  return "";
}

/** A video page link for the video playing now, not a whole playlist. */
async function videoTarget(raw, tabId) {
  if (!/^https?:/i.test(raw ?? "")) return raw ?? "";
  const direct = youTubeVideoUrl(raw);
  if (direct) return direct;
  if (!isYouTubePlaylistPage(raw)) return raw;
  const id = await pageVideoId(tabId);
  return id ? `https://www.youtube.com/watch?v=${id}` : raw;
}

async function badge(good) {
  await api.action.setBadgeBackgroundColor({ color: good ? "#2e7d32" : "#b3261e" });
  await api.action.setBadgeText({ text: good ? "+" : "!" });
  setTimeout(() => api.storage.local.get({ newer: "" }).then(({ newer }) => showNewer(newer)), 2500);
}

const sendAndShow = (...args) => send(...args).then(() => badge(true), () => badge(false));

api.runtime.onInstalled.addListener(async () => {
  await api.contextMenus.removeAll();
  const add = (id, title, contexts) => api.contextMenus.create({ id, title: text(title), contexts });
  add("link", "menuLink", ["link"]);
  add("media", "menuMedia", ["image", "video", "audio"]);
  add("video", "menuVideo", ["page"]);
  add("audio", "menuAudio", ["page"]);
  add("pictures", "menuPictures", ["page"]);
  add("account", "menuAccount", ["page"]);
});

api.contextMenus.onClicked.addListener(async (info, tab) => {
  const referer = info.frameUrl || info.pageUrl || tab?.url || "";
  if (info.menuItemId === "link") sendAndShow(info.linkUrl, "auto", { referer });
  // Players build their video out of pieces: then the page is what to send.
  else if (info.menuItemId === "media" && /^https?:/i.test(info.srcUrl ?? "")) sendAndShow(info.srcUrl, "file", { referer });
  else if (info.menuItemId === "media") sendAndShow(info.pageUrl, "video");
  else if (info.menuItemId === "video" || info.menuItemId === "audio" || info.menuItemId === "pictures") {
    const page = info.pageUrl || tab?.url || "";
    sendAndShow(await videoTarget(page, tab?.id), info.menuItemId);
  } else sendAndShow(info.pageUrl, info.menuItemId);
});

async function onDownload(item) {
  const { intercept, megabytes } = await api.storage.local.get({ intercept: false, megabytes: 1 });
  const url = item.finalUrl || item.url;
  const size = Math.max(item.fileSize ?? -1, item.totalBytes ?? -1);
  if (!intercept || item.incognito || item.byExtensionId || item.state !== "in_progress") return;
  if (!/^https?:/i.test(url) || (size >= 0 && size < megabytes * 1024 * 1024)) return;
  // An old entry of the list, shown again when the browser starts.
  if (Date.now() - Date.parse(item.startTime) > 60_000) return;
  try {
    await api.downloads.pause(item.id);
  } catch {
    return; // Already complete.
  }
  try {
    const name = (item.filename ?? "").split(/[\\/]/).pop();
    await send(url, "file", { referer: item.referrer ?? "", name });
    await api.downloads.cancel(item.id);
    await api.downloads.erase({ id: item.id });
    badge(true);
  } catch {
    // The browser finishes it itself.
    api.downloads.resume(item.id).catch(() => {});
    badge(false);
  }
}

let listening = false;
function listen() {
  if (listening || !api.downloads) return;
  listening = true;
  api.downloads.onCreated.addListener(onDownload);
}
listen();
api.permissions.onAdded.addListener(listen);

// ---- What the pages play, when one of the two options is on ----

const memory = new Map();
const key = (tab) => `media:${tab}`;

async function mediaOf(tab) {
  if (!api.storage.session) return memory.get(tab) ?? [];
  return (await api.storage.session.get({ [key(tab)]: [] }))[key(tab)];
}

async function keepMedia(tab, list) {
  if (!api.storage.session) memory.set(tab, list);
  else if (list.length) await api.storage.session.set({ [key(tab)]: list });
  else await api.storage.session.remove(key(tab));
}

// One change after the other, else two answers at once lose one.
let turn = Promise.resolve();
const inTurn = (work) => (turn = turn.then(work).catch(() => {}));

function onAnswer(details) {
  if (details.statusCode >= 400) return;
  const type = details.responseHeaders?.find((h) => h.name.toLowerCase() === "content-type")?.value;
  const kind = classify(details.url, details.type, type);
  const size = kind === "stream" ? 0 : sizeOf(details.responseHeaders);
  if (!kind || (size > 0 && size < SMALLEST)) return;
  const item = { url: details.url, kind, size, frame: details.tabId < 0 ? 0 : details.frameId };
  const keep = (tab) => inTurn(async () => keepMedia(tab, addMedia(await mediaOf(tab), item)));
  if (details.tabId >= 0) return keep(details.tabId);
  // Asked by a service worker of the site (Fansly and other Angular sites
  // send all their requests through one): it belongs to the tabs of the site.
  const origin = originOf(details.initiator ?? details.documentUrl ?? details.originUrl);
  if (origin) api.tabs.query({ url: `${origin}/*` }).then((tabs) => tabs.forEach((t) => keep(t.id)), () => {});
}

function onNewPage(details) {
  inTurn(() => keepMedia(details.tabId, []));
}

let watching = false;
async function watch() {
  const { media, button } = await api.storage.local.get({ media: false, button: false });
  const allowed = await api.permissions.contains({ origins: ["<all_urls>"] });
  const on = (media || button) && allowed && !!api.webRequest;
  if (on && !watching) {
    const all = { urls: ["<all_urls>"] };
    api.webRequest.onBeforeRequest.addListener(onNewPage, { ...all, types: ["main_frame"] });
    api.webRequest.onResponseStarted.addListener(onAnswer, { ...all, types: ["media", "xmlhttprequest", "other"] }, ["responseHeaders"]);
  } else if (!on && watching) {
    api.webRequest?.onBeforeRequest.removeListener(onNewPage);
    api.webRequest?.onResponseStarted.removeListener(onAnswer);
  }
  watching = on;
  const there = (await api.scripting.getRegisteredContentScripts({ ids: ["button"] })).length > 0;
  const wanted = button && allowed;
  if (wanted && !there) {
    await api.scripting.registerContentScripts([
      { id: "button", js: ["button.js"], matches: ["<all_urls>"], allFrames: true, runAt: "document_idle" },
    ]);
  } else if (!wanted && there) {
    await api.scripting.unregisterContentScripts({ ids: ["button"] });
  }
}

const rewatch = () => inTurn(watch);
// A worker is woken by an event only when it listens right from its start.
if (api.webRequest) {
  const all = { urls: ["<all_urls>"] };
  api.webRequest.onBeforeRequest.addListener(onNewPage, { ...all, types: ["main_frame"] });
  api.webRequest.onResponseStarted.addListener(onAnswer, { ...all, types: ["media", "xmlhttprequest", "other"] }, ["responseHeaders"]);
  watching = true;
}
rewatch();
api.permissions.onAdded.addListener(rewatch);
api.permissions.onRemoved.addListener(rewatch);
api.storage.local.onChanged.addListener(rewatch);
api.tabs.onRemoved.addListener((tab) => inTurn(() => keepMedia(tab, [])));

/** Adds what a playlist says about itself. */
async function describe(item) {
  if (item.kind !== "stream") return item;
  try {
    const resp = await fetch(item.url, { credentials: "include", signal: AbortSignal.timeout(4000) });
    const body = await resp.text();
    return body.length > 2_000_000 ? item : { ...item, ...readPlaylist(body, item.url) };
  } catch {
    return item;
  }
}

async function listMedia(tab) {
  return withoutParts(await Promise.all((await mediaOf(tab)).map(describe)));
}

const plain = (title) => (title ?? "").replace(/\s+/g, " ").trim().slice(0, 150);

/** The button over a video was pressed. */
// A page of one video; any other page may be a feed of many.
const ONE_VIDEO = /[?&]v=|\/(?:status|post|posts|video|videos|reel|reels|shorts|clip|clips|embed|v)\/[^/]+/i;

async function grab({ src, link, quality, track, audioFormat }, sender) {
  const page = sender.url;
  if (!/^https?:/i.test(page ?? "")) throw new Error("no page");
  const name = plain(sender.tab.title);
  quality = /^(audio|\d{3,4})$/.test(quality ?? "") ? quality : "";
  const trackValue = track === undefined ? undefined : cleanTrack(track);
  const formatValue = audioFormat === undefined ? undefined : cleanFormat(audioFormat);
  // The card of a feed knows its video; the same site only.
  const own = /^https?:/i.test(link ?? "") && originOf(link) === originOf(page) ? link : "";
  if (/^https?:/i.test(src) && classify(src, "media", "video/mp4") === "video") {
    // The page must not choose another kind of file.
    const ext = VIDEO_EXT.exec(pathOf(src))?.[1] ?? "mp4";
    return send(src, "file", { referer: page, name: name ? `${name}.${ext}` : "" });
  }
  // Players feed a video in pieces: their list is what to load.
  const streams = (await listMedia(sender.tab.id)).filter((m) => m.kind === "stream");
  const here = streams.filter((m) => m.frame === sender.frameId);
  const best = (list) => list.find((m) => m.heights?.length) ?? highest(list);
  const stream = best(here.length ? here : streams)?.url ?? "";
  const extra = { referer: page, quality, track: trackValue, audio_format: formatValue };
  if (own) return send(await videoTarget(own, sender.tab.id), "video", extra);
  // Given a feed, yt-dlp takes every video of it: then only what plays.
  if (!ONE_VIDEO.test(page) && stream) return send(stream, "video", { ...extra, name, stream });
  const target = await videoTarget(page, sender.tab.id);
  return send(target, "video", { ...extra, name, stream });
}

// ---- Tracks of a page and live progress of the plugin ----

const trackCache = new Map();

async function tracksOf(url) {
  if (!/^https?:/i.test(url ?? "")) return [];
  const hit = trackCache.get(url);
  if (hit && Date.now() - hit.at < hit.ttl) return hit.tracks;
  try {
    const cookies = await cookiesFor(url);
    const reply = await api.runtime.sendNativeMessage(HOST, { type: "tracks", url, cookies });
    freshen(reply);
    if (!reply?.ok) return [];
    const tracks = Array.isArray(reply.tracks)
      ? reply.tracks
          .filter((t) => t && cleanTrack(t.id) === t.id && typeof t.name === "string" && t.name)
          .slice(0, 100)
      : [];
    // A missing yt-dlp or a failed page should be asked again soon.
    const ttl = tracks.length ? 30 * 60_000 : 60_000;
    trackCache.set(url, { at: Date.now(), ttl, tracks });
    return tracks;
  } catch {
    return [];
  }
}

async function statusOf() {
  try {
    const reply = await api.runtime.sendNativeMessage(HOST, { type: "status" });
    freshen(reply);
    return { jobs: Array.isArray(reply?.jobs) ? reply.jobs : [] };
  } catch {
    return { jobs: [] };
  }
}

api.runtime.onMessage.addListener((msg, sender, reply) => {
  if (sender.id !== api.runtime.id) return false;
  const answer = (work) => {
    work.then((more) => reply({ ok: true, ...more }), (e) => reply({ ok: false, error: String(e) }));
    return true;
  };
  // Scripts in pages may only do these things.
  if (msg?.type === "grab" && sender.tab) return answer(grab(msg, sender));
  if (msg?.type === "tracks" && sender.tab) {
    const page = sender.url?.startsWith("http") ? sender.url : "";
    const url = typeof msg.url === "string" && msg.url ? msg.url : page;
    return answer(
      videoTarget(url, sender.tab.id)
        .then((target) => tracksOf(target))
        .then((tracks) => ({ tracks })),
    );
  }
  if (msg?.type === "status" && sender.tab) return answer(statusOf());
  if (!sender.url?.startsWith(api.runtime.getURL(""))) return false;
  if (msg?.type === "page") {
    return answer(
      (async () => {
        const tab = msg.tab ?? sender.tab?.id;
        const url = msg.kind === "video" || msg.kind === "audio" ? await videoTarget(msg.url, tab) : msg.url;
        return send(url, msg.kind);
      })(),
    );
  }
  if (msg?.type === "links") return answer(sendAll(msg.links));
  if (msg?.type === "tracks") {
    return answer(
      videoTarget(msg.url, msg.tab)
        .then((target) => tracksOf(target))
        .then((tracks) => ({ tracks })),
    );
  }
  if (msg?.type === "status") return answer(statusOf());
  if (msg?.type === "media") return answer(listMedia(msg.tab).then((list) => ({ list })));
  return false;
});

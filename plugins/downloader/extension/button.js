// A small button over a video. Put into pages only when the option is on.

(() => {
  const api = globalThis.browser ?? chrome;
  if (globalThis.folderfoxButton) return;
  globalThis.folderfoxButton = true;

  const text = (id) => api.i18n.getMessage(id);
  // What the menu offers; "" is what the plugin's settings say.
  const QUALITIES = ["", "2160", "1440", "1080", "720", "480", "360", "audio"];
  const AUDIO_FORMATS = ["", "mp3", "m4a", "opus", "flac"];
  const nameOf = (q) => (q === "" ? text("qualityBest") : q === "audio" ? text("qualityAudio") : `${q}p`);
  const formatName = (f) => (f ? f.toUpperCase() : text("qualityBest"));
  const cleanTrack = (t) => (/^[A-Za-z0-9_-]{1,32}$/.test(t ?? "") ? t : "");
  // The part of an address that names one video.
  const VIDEO_PATH = /^(.*?\/(?:status|post|posts|video|videos|reel|reels|shorts|clip|clips|embed|v)\/[^/]+)/i;

  const host = document.createElement("div");
  // Closed, so that the page can neither restyle nor press it.
  const root = host.attachShadow({ mode: "closed" });
  root.innerHTML = `<style>
    :host { all: initial; position: fixed; z-index: 2147483647; display: none; font: 500 12px/1.3 system-ui, sans-serif; }
    .bar { display: flex; align-items: center; width: max-content; border: 1px solid rgb(255 255 255 / .25); border-radius: 999px;
      background: rgb(20 20 24 / .6); color: #fff; overflow: hidden; opacity: .75; transition: opacity .15s; }
    .bar:hover, .bar.open, .bar.busy { opacity: 1; background: rgb(20 20 24 / .9); }
    button { display: flex; align-items: center; gap: 6px; padding: 5px; border: 0; background: none; color: inherit;
      font: inherit; cursor: pointer; white-space: nowrap; }
    button:hover { background: rgb(255 255 255 / .14); }
    .label, .more { display: none; }
    .bar:hover .grab, .bar.open .grab, .bar.busy .grab { padding-right: 8px; }
    .bar:hover .label, .bar.open .label, .bar.busy .label { display: inline; }
    .bar:hover .more, .bar.open .more { display: flex; padding: 5px 8px; border-left: 1px solid rgb(255 255 255 / .2); }
    .bar.busy .more { display: none; }
    .meter { display: none; width: 44px; height: 4px; margin-right: 6px; border-radius: 999px; background: rgb(255 255 255 / .22); overflow: hidden; flex-shrink: 0; }
    .bar.busy .meter { display: block; }
    .meter i { display: block; width: 0; height: 100%; border-radius: 999px; background: #fff; transition: width .25s ease; }
    .meter.indet i { width: 35%; animation: slide 1s linear infinite; }
    @keyframes slide { from { transform: translateX(-120%); } to { transform: translateX(320%); } }
    svg { width: 15px; height: 15px; flex-shrink: 0; fill: none; stroke: currentColor; stroke-width: 2; stroke-linecap: round; stroke-linejoin: round; }
    .menu { display: none; width: max-content; max-height: 70vh; overflow: auto; margin-top: 4px; padding: 4px; border-radius: 8px; background: rgb(20 20 24 / .94); color: #fff; }
    .menu.open { display: grid; }
    .menu button { padding: 5px 10px; border-radius: 6px; }
    .menu button[aria-checked=true]::after { content: "✓"; margin-left: auto; padding-left: 14px; }
    .sep { margin: 4px 2px; border-top: 1px solid rgb(255 255 255 / .18); }
  </style><div class="bar"><button type="button" class="grab"><svg viewBox="0 0 24 24"><path d="M12 4v11m-5-5 5 5 5-5M5 20h14"/></svg><span class="label"></span></button><span class="meter"><i></i></span><button type="button" class="more" aria-haspopup="menu">▾</button></div><div class="menu" role="menu"></div>`;
  const bar = root.querySelector(".bar");
  const label = root.querySelector(".label");
  const menu = root.querySelector(".menu");
  const meter = root.querySelector(".meter");
  const fill = root.querySelector(".meter i");

  let video = null;
  let hideAt = 0;
  let busy = false;
  let looked = 0;
  let quality = "";
  let track = "";
  let trackName = "";
  let audioFormat = "";
  let tracks = [];
  let tracksFor = "";
  let loadingFor = "";
  let probe = 0;
  let statusTimer = null;
  let side = "center";

  const showLabel = () => {
    let out = text("buttonGrab");
    if (quality === "audio") out += ` · ${text("qualityAudio")}${audioFormat ? ` (${audioFormat.toUpperCase()})` : ""}`;
    else if (quality) out += ` · ${nameOf(quality)}`;
    if (track) out += ` · ${trackName || track}`;
    label.textContent = out;
  };
  const load = () =>
    api.storage.local.get({ quality: "", track: "", audioFormat: "", buttonPlace: "center" }).then((s) => {
      quality = QUALITIES.includes(s.quality) ? s.quality : "";
      track = cleanTrack(s.track);
      audioFormat = AUDIO_FORMATS.includes(s.audioFormat) ? s.audioFormat : "";
      side = ["left", "center", "right"].includes(s.buttonPlace) ? s.buttonPlace : "center";
      const found = tracks.find((t) => t.id === track);
      trackName = found?.name ?? "";
      updateChecks();
      if (!busy) showLabel();
    });
  load();
  api.storage.onChanged.addListener(load);

  function addChoice(what, value, title, before) {
    const item = document.createElement("button");
    item.type = "button";
    item.setAttribute("role", "menuitemradio");
    item.dataset[what] = value;
    item.textContent = title;
    item.addEventListener("click", (e) => {
      if (what === "quality") {
        quality = value;
        api.storage.local.set({ quality: value });
      } else {
        track = value;
        trackName = tracks.find((t) => t.id === value)?.name ?? "";
        api.storage.local.set({ track: value });
      }
      send(e);
    });
    if (what === "track") item.classList.add("track");
    if (before) menu.insertBefore(item, before);
    else menu.append(item);
    return item;
  }
  for (const q of QUALITIES) addChoice("quality", q, nameOf(q));

  const formatSep = document.createElement("div");
  formatSep.className = "sep fmt-sep";
  menu.append(formatSep);
  for (const f of AUDIO_FORMATS) {
    const item = document.createElement("button");
    item.type = "button";
    item.setAttribute("role", "menuitemradio");
    item.dataset.format = f;
    item.textContent = `♪ ${formatName(f)}`;
    item.addEventListener("click", (e) => {
      audioFormat = f;
      quality = "audio";
      api.storage.local.set({ audioFormat: f, quality: "audio" });
      send(e);
    });
    menu.append(item);
  }

  function renderTracks() {
    for (const el of [...menu.querySelectorAll(".track, .sep:not(.fmt-sep)")]) el.remove();
    if (tracks.length <= 1) return;
    const before = menu.querySelector(".fmt-sep");
    const sep = document.createElement("div");
    sep.className = "sep";
    if (before) menu.insertBefore(sep, before);
    else menu.append(sep);
    addChoice("track", "", text("qualityBest"), before);
    for (const t of tracks) addTrackChoice(t, before);
    updateChecks();
  }

  function addTrackChoice(t, before) {
    if (!cleanTrack(t.id) || typeof t.name !== "string" || !t.name) return null;
    const item = document.createElement("button");
    item.type = "button";
    item.setAttribute("role", "menuitemradio");
    item.dataset.track = t.id;
    item.classList.add("track");
    item.textContent = t.name;
    item.addEventListener("click", (e) => {
      track = t.id;
      trackName = t.name;
      api.storage.local.set({ track: t.id });
      send(e);
    });
    if (before) menu.insertBefore(item, before);
    else menu.append(item);
    return item;
  }

  function updateChecks() {
    for (const item of menu.querySelectorAll("button[role=menuitemradio]")) {
      if ("format" in item.dataset) item.setAttribute("aria-checked", String(item.dataset.format === audioFormat));
      else if ("track" in item.dataset) item.setAttribute("aria-checked", String(item.dataset.track === track));
      else item.setAttribute("aria-checked", String(item.dataset.quality === quality));
    }
  }

  const isOpen = () => menu.classList.contains("open");
  const setMeter = (share, indeterminate = false) => {
    meter.classList.toggle("indet", indeterminate);
    fill.style.width = indeterminate ? "" : `${Math.round((share ?? 0) * 100)}%`;
  };
  const clearMeter = () => {
    meter.classList.remove("indet");
    fill.style.width = "0%";
  };
  const stopWatch = () => {
    if (statusTimer) clearTimeout(statusTimer);
    statusTimer = null;
  };
  const end = (key, ms, share = null) => {
    stopWatch();
    label.textContent = text(key);
    setMeter(share);
    setTimeout(() => {
      busy = false;
      bar.classList.remove("busy");
      clearMeter();
      hide();
      showLabel();
    }, ms);
  };

  function hide() {
    host.style.display = "none";
    menu.classList.remove("open");
    bar.classList.remove("open");
    video = null;
  }

  // Players keep their buttons at the bottom and in the top corners: the
  // middle of the top edge is mostly free, and the button is small there.
  function place(v) {
    const r = v.getBoundingClientRect();
    video = v;
    if (!host.isConnected) document.documentElement.append(host);
    host.style.display = "block";
    const [left, right] = [Math.max(r.left, 0), Math.min(r.right, innerWidth)];
    const at = { left: [left + 10, "none"], right: [right - 10, "translateX(-100%)"], center: [(left + right) / 2, "translateX(-50%)"] }[side];
    host.style.left = `${at[0]}px`;
    host.style.transform = at[1];
    host.style.top = `${Math.max(r.top, 0) + 8}px`;
    hideAt = Date.now() + 2500;
    setTimeout(() => { if (!busy && !isOpen() && Date.now() >= hideAt) hide(); }, 2600);
  }

  function under(x, y, path) {
    const found = path.find((n) => n instanceof HTMLVideoElement);
    const all = found ? [found] : [...document.querySelectorAll("video")];
    return all.find((v) => {
      const r = v.getBoundingClientRect();
      return r.width >= 200 && r.height >= 110 && x >= r.left && x <= r.right && y >= r.top && y <= r.bottom;
    });
  }

  /** One video's address, or "" when the link leads elsewhere. */
  function videoKey(href) {
    try {
      const u = new URL(href, location.href);
      if (!/^https?:$/.test(u.protocol)) return "";
      const id = u.searchParams.get("v");
      if (id && /\/watch$/.test(u.pathname)) return `${u.origin}/watch?v=${id}`;
      if (u.hostname === "youtu.be") return `https://www.youtube.com/watch?v=${u.pathname.slice(1)}`;
      const path = VIDEO_PATH.exec(u.pathname)?.[1];
      return path ? u.origin + path : "";
    } catch {
      return "";
    }
  }

  /**
   * The address of this very video when it plays in a feed: the one video
   * link of its card. Given the page itself, the plugin would take all of it.
   */
  function ownLink(v) {
    const here = videoKey(location.href);
    if (here) return "";
    for (let n = v, i = 0; n && i < 12; n = n.parentElement, i++) {
      if (n instanceof HTMLAnchorElement && videoKey(n.href)) return videoKey(n.href);
      const found = new Set([...n.querySelectorAll("a[href]")].map((a) => videoKey(a.href)).filter(Boolean));
      // More than one: this is the feed, not the card.
      if (found.size > 1) return "";
      if (found.size === 1) return [...found][0];
    }
    return "";
  }

  function probeUrl() {
    if (video) {
      const own = ownLink(video);
      if (own) return own;
    }
    return videoKey(location.href) || location.href;
  }

  async function loadTracks(url) {
    if (!url || url === tracksFor || url === loadingFor) return;
    loadingFor = url;
    tracks = [];
    trackName = "";
    tracksFor = "";
    renderTracks();
    if (!busy) showLabel();
    const token = ++probe;
    let reply = null;
    try {
      reply = await api.runtime.sendMessage({ type: "tracks", url });
    } catch {
      reply = null;
    }
    if (token !== probe || loadingFor !== url) return;
    loadingFor = "";
    if (!reply?.ok) return;
    tracksFor = url;
    tracks = Array.isArray(reply.tracks) ? reply.tracks : [];
    trackName = tracks.find((t) => t.id === track)?.name ?? "";
    renderTracks();
    if (!busy) showLabel();
  }

  addEventListener("pointermove", (e) => {
    const now = Date.now();
    if (busy || isOpen() || document.fullscreenElement || now - looked < 120) return;
    looked = now;
    if (e.composedPath()[0] === host) {
      hideAt = now + 2500;
      return;
    }
    const v = under(e.clientX, e.clientY, e.composedPath());
    if (v) place(v);
    else if (video) hide();
  }, { capture: true, passive: true });
  addEventListener("pointerdown", (e) => { if (isOpen() && e.composedPath()[0] !== host) hide(); }, true);
  addEventListener("scroll", () => {
    if (busy) {
      if (video?.isConnected) place(video);
    } else {
      hide();
    }
  }, { capture: true, passive: true });
  addEventListener("fullscreenchange", () => { if (!busy) hide(); }, true);

  root.querySelector(".more").addEventListener("click", (e) => {
    e.preventDefault();
    e.stopPropagation();
    if (busy) return;
    if (!isOpen()) loadTracks(probeUrl());
    updateChecks();
    menu.classList.toggle("open");
    bar.classList.toggle("open", isOpen());
    hideAt = Date.now() + 2500;
  });

  const shareOf = (jobs) => {
    let done = 0;
    let total = 0;
    for (const j of jobs) {
      if (Number(j.total) > 0) {
        done += Number(j.done) || 0;
        total += Number(j.total) || 0;
      }
    }
    return total > 0 ? Math.min(1, done / total) : null;
  };

  async function watch(urls) {
    const began = Date.now();
    const beganSec = Math.floor(began / 1000);
    let seen = false;
    let errors = 0;
    const tick = async () => {
      if (!busy) return;
      let reply = null;
      try {
        reply = await api.runtime.sendMessage({ type: "status", urls });
      } catch {
        reply = null;
      }
      if (!busy) return;
      if (!reply?.ok) {
        errors += 1;
        if (errors >= 3 && Date.now() - began > 4000) {
          end("buttonFailed", 2000);
          return;
        }
        statusTimer = setTimeout(tick, 700);
        return;
      }
      errors = 0;
      const jobs = (reply.jobs || []).filter(
        (j) => urls.includes(j.what) && (Number(j.updated) || 0) >= beganSec - 1,
      );
      if (!jobs.length) {
        if (Date.now() - began > 12000) {
          end(seen ? "buttonFailed" : "buttonSent", 2000, 1);
          return;
        }
        if (!seen) {
          label.textContent = text("buttonQueued");
          setMeter(null, true);
        }
        statusTimer = setTimeout(tick, 700);
        return;
      }
      seen = true;
      const active = jobs.filter((j) => ["queued", "running", "paused"].includes(j.phase));
      if (active.length) {
        const share = shareOf(active);
        const pct = share == null ? null : `${Math.round(share * 100)}%`;
        const phase = active.some((j) => j.phase === "running")
          ? "buttonDownloading"
          : active.some((j) => j.phase === "paused") ? "buttonPaused" : "buttonQueued";
        label.textContent = pct ? `${text(phase)} ${pct}` : text(phase);
        setMeter(share, share == null);
        statusTimer = setTimeout(tick, 600);
        return;
      }
      const latest = jobs.sort((a, b) => (Number(b.updated) || 0) - (Number(a.updated) || 0))[0];
      if (latest.phase === "done") end("buttonDone", 2000, 1);
      else if (latest.phase === "cancelled") end("buttonCancelled", 2000);
      else end("buttonFailed", 2200);
    };
    await tick();
  }

  async function send(e) {
    e.preventDefault();
    e.stopPropagation();
    if (!e.isTrusted || busy || !video) return;
    // A page may hide the button to catch a click.
    if (host.checkVisibility?.({ checkOpacity: true, checkVisibilityCSS: true }) === false) return;
    busy = true;
    menu.classList.remove("open");
    bar.classList.remove("open");
    bar.classList.add("busy");
    setMeter(null, true);
    label.textContent = "…";
    let reply = null;
    try {
      const msg = { type: "grab", src: video.currentSrc || "", link: ownLink(video), quality, track, audioFormat };
      reply = await api.runtime.sendMessage(msg);
    } catch {
      // The extension was updated or switched off; the page needs a reload.
    }
    if (!reply?.ok) {
      end("buttonFailed", 1800);
      return;
    }
    const urls = Array.isArray(reply.urls) ? reply.urls.filter(Boolean) : [];
    if (!urls.length) {
      end("buttonSent", 1800, 1);
      return;
    }
    await watch(urls);
  }
  root.querySelector(".grab").addEventListener("click", send);
})();

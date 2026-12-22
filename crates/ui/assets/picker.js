/* Browse Folder picker: look through a folder (or dropped files), tick, add to the library.
 * The overlay exists only while open, so a closed picker costs nothing. File names and
 * folders are always set as text, never as HTML. */
(function () {
  "use strict";

  const TYPE_KEYS = {
    Scene: "type.scene",
    Video: "type.video",
    Web: "type.web",
    Live2D: "type.live2d",
    Image: "type.image",
  };
  // Thumbnails requested at once: a video still can take seconds, and the protocol threads
  // must stay free for the preview pane.
  const THUMB_PARALLEL = 3;
  const PREVIEW_DELAY_MS = 180;

  let view = null; // the open picker

  const t = (key, fallback, vars) => window.__frameT(key, fallback, vars);
  const post = (action) => window.ipc.postMessage(JSON.stringify({ cmd: "picker", action }));
  const kindLabel = (kind) => (TYPE_KEYS[kind] ? t(TYPE_KEYS[kind], kind) : kind);

  function el(tag, className, text) {
    const node = document.createElement(tag);
    if (className) node.className = className;
    if (text != null) node.textContent = text;
    return node;
  }

  function button(className, label, onClick) {
    const node = el("button", className, label);
    node.type = "button";
    node.addEventListener("click", onClick);
    return node;
  }

  function open() {
    if (view) return view;
    const root = el("div", "picker-overlay");
    const panel = el("div", "picker-panel");
    panel.setAttribute("role", "dialog");
    panel.setAttribute("aria-modal", "true");
    panel.setAttribute("aria-labelledby", "picker-title");

    const head = el("div", "picker-head");
    const titles = el("div", "picker-titles");
    const title = el("h2", "", t("picker.title", "Browse folder"));
    title.id = "picker-title";
    const folder = el("div", "picker-folder");
    titles.append(title, folder);
    const selectAll = button("win-btn btn-sm", t("picker.selectAll", "Select all"), () => tickAll(true));
    const clear = button("win-btn btn-sm", t("picker.clear", "Clear"), () => tickAll(false));
    const other = button("win-btn btn-sm", t("picker.otherFolder", "Choose folder…"), () => post({ op: "choose" }));
    const close = button("win-icon-btn picker-close", "×", () => post({ op: "close" }));
    close.setAttribute("aria-label", t("common.close", "Close"));
    close.title = t("common.close", "Close");
    head.append(titles, selectAll, clear, other, close);

    const body = el("div", "picker-body");
    const scroll = el("div", "picker-scroll grid-scroll");
    const message = el("div", "picker-message");
    message.setAttribute("role", "status");
    const grid = el("div", "wallpaper-grid picker-grid");
    grid.setAttribute("role", "listbox");
    grid.setAttribute("aria-multiselectable", "true");
    grid.setAttribute("aria-label", t("picker.gridAria", "Wallpapers in this folder"));
    scroll.append(message, grid);
    const preview = el("aside", "picker-preview");
    preview.setAttribute("aria-label", t("picker.previewAria", "Preview"));
    body.append(scroll, preview);

    const foot = el("div", "picker-foot");
    const status = el("div", "picker-status");
    status.setAttribute("role", "status");
    const cancel = button("win-btn", t("common.cancel", "Cancel"), () => post({ op: "close" }));
    const add = button("win-btn win-btn-accent", "", addTicked);
    foot.append(status, cancel, add);

    panel.append(head, body, foot);
    root.append(panel);
    document.body.append(root);

    view = {
      root, folder, grid, scroll, message, preview, status, add, selectAll, clear, close,
      phase: "scanning", session: 0, items: [], cards: [], ticked: new Set(), active: -1,
      observer: null, queue: [], loading: 0, previewTimer: null, media: null,
      returnFocus: document.activeElement,
    };
    document.getElementById("app").inert = true;
    window.addEventListener("keydown", onKey, true);
    document.addEventListener("visibilitychange", onVisibility);
    window.addEventListener("blur", hold);
    window.addEventListener("focus", resume);
    close.focus();
    return view;
  }

  function shut() {
    if (!view) return;
    releasePreview();
    resetGrid();
    window.removeEventListener("keydown", onKey, true);
    document.removeEventListener("visibilitychange", onVisibility);
    window.removeEventListener("blur", hold);
    window.removeEventListener("focus", resume);
    view.root.remove();
    document.getElementById("app").inert = false;
    const back = view.returnFocus;
    view = null;
    if (back && back.isConnected) back.focus();
  }

  function resetGrid() {
    if (view.observer) view.observer.disconnect();
    view.observer = null;
    view.queue.length = 0;
    view.loading = 0;
    for (const img of view.grid.querySelectorAll("img")) img.removeAttribute("src");
    view.grid.replaceChildren();
    view.cards = [];
    view.items = [];
    view.ticked.clear();
    view.active = -1;
  }

  function scanning(found) {
    const v = open();
    if (v.phase !== "scanning" || v.items.length) {
      releasePreview();
      resetGrid();
    }
    v.phase = "scanning";
    v.folder.textContent = "";
    v.message.textContent = t("picker.scanning", "Looking for wallpapers… {count} found", { count: found });
    v.message.hidden = false;
    v.preview.replaceChildren();
    v.status.textContent = "";
    update();
  }

  function ready(msg) {
    const v = open();
    releasePreview();
    resetGrid();
    v.phase = "ready";
    v.session = msg.session;
    v.items = msg.items;
    v.folder.textContent = msg.folder || t("picker.dropped", "Dropped items");
    v.folder.title = msg.folder || "";
    v.message.textContent = t("picker.none", "No wallpapers found here.");
    v.message.hidden = v.items.length > 0;
    v.status.textContent = notes(msg);
    v.observer = new IntersectionObserver(onSight, { root: v.scroll, rootMargin: "240px" });
    const fragment = document.createDocumentFragment();
    v.items.forEach((item, index) => {
      const card = makeCard(item, index);
      v.cards.push(card);
      fragment.append(card);
    });
    v.grid.append(fragment);
    for (const card of v.cards) v.observer.observe(card);
    update();
    if (v.items.length) {
      setActive(0);
      v.cards[0].focus();
    }
  }

  function notes(msg) {
    const out = [];
    if (msg.itemLimit) out.push(t("picker.itemLimit", "Showing the first {count} wallpapers. Choose a smaller folder to see the rest.", { count: msg.itemLimit }));
    if (msg.folderLimit) out.push(t("picker.folderLimit", "Stopped after {count} folders.", { count: msg.folderLimit }));
    if (msg.depthLimit) out.push(t("picker.depthLimit", "Folders more than {count} levels down were not searched.", { count: msg.depthLimit }));
    if (msg.unreadable) out.push(t("picker.unreadable", "Folders that could not be read: {count}", { count: msg.unreadable }));
    if (msg.skippedLinks) out.push(t("picker.skippedLinks", "Links leading outside this folder, skipped: {count}", { count: msg.skippedLinks }));
    if (msg.skippedNames) out.push(t("picker.skippedNames", "Skipped names that are not valid Unicode: {count}", { count: msg.skippedNames }));
    return out.join(" ");
  }

  function placeholder(item) {
    return el("div", "wp-card-placeholder", kindLabel(item.kind));
  }

  function makeCard(item, index) {
    const card = el("div", "wp-card picker-card");
    card.dataset.index = String(index);
    card.tabIndex = -1;
    card.setAttribute("role", "option");

    const slot = el("div", "wp-card-media-slot");
    slot.append(placeholder(item));
    const tick = el("span", "picker-tick");
    tick.setAttribute("aria-hidden", "true");
    const footer = el("div", "wp-card-footer");
    footer.append(el("div", "wp-card-title", item.title));
    card.append(slot, footer);
    if (item.inLibrary) {
      card.classList.add("is-in-library");
      card.setAttribute("aria-disabled", "true");
      card.append(el("span", "picker-badge", t("picker.inLibrary", "In library")));
    } else {
      card.append(tick);
    }
    label(card, item, false);

    tick.addEventListener("click", (e) => {
      e.stopPropagation();
      setActive(index);
      card.focus();
      toggle(index);
    });
    card.addEventListener("click", () => {
      setActive(index);
      card.focus();
    });
    card.addEventListener("dblclick", () => toggle(index));
    return card;
  }

  function label(card, item, ticked) {
    const parts = [item.title, kindLabel(item.kind)];
    if (item.inLibrary) parts.push(t("picker.inLibrary", "In library"));
    card.setAttribute("aria-label", parts.join(", "));
    card.setAttribute("aria-selected", ticked ? "true" : "false");
    card.classList.toggle("is-ticked", ticked);
  }

  // ---- lazy thumbnails ----

  function onSight(entries) {
    for (const entry of entries) {
      const index = Number(entry.target.dataset.index);
      const at = view.queue.indexOf(index);
      if (!entry.isIntersecting) {
        if (at >= 0) view.queue.splice(at, 1);
      } else if (at < 0 && view.items[index].thumb && !view.cards[index].dataset.loaded) {
        view.queue.push(index);
      }
    }
    pump();
  }

  function pump() {
    const current = view;
    while (current.loading < THUMB_PARALLEL && current.queue.length) {
      const index = current.queue.shift();
      const card = current.cards[index];
      if (card.dataset.loaded) continue;
      card.dataset.loaded = "1";
      current.loading += 1;
      const img = el("img", "wp-card-img");
      img.alt = "";
      img.decoding = "async";
      const done = (ok) => {
        if (view !== current || current.cards[index] !== card) return;
        current.loading -= 1;
        if (ok) card.querySelector(".wp-card-media-slot").replaceChildren(img);
        pump();
      };
      img.addEventListener("load", () => done(true));
      img.addEventListener("error", () => done(false));
      img.src = current.items[index].thumb;
    }
  }

  // ---- ticking ----

  function toggle(index) {
    const item = view.items[index];
    if (!item || item.inLibrary) return;
    if (!view.ticked.delete(item.id)) view.ticked.add(item.id);
    label(view.cards[index], item, view.ticked.has(item.id));
    update();
  }

  function tickAll(on) {
    view.ticked.clear();
    view.items.forEach((item, index) => {
      const ticked = on && !item.inLibrary;
      if (ticked) view.ticked.add(item.id);
      label(view.cards[index], item, ticked);
    });
    update();
  }

  function update() {
    const count = view.ticked.size;
    view.add.textContent = count
      ? t("picker.add", "Add {count} to library", { count })
      : t("picker.addNone", "Add to library");
    view.add.disabled = count === 0;
    view.selectAll.disabled = !view.items.some((i) => !i.inLibrary);
    view.clear.disabled = count === 0;
    const tickButton = view.preview.querySelector(".picker-tick-btn");
    if (tickButton) syncTickButton(tickButton, view.items[view.active]);
  }

  function addTicked() {
    if (!view.ticked.size) return;
    const ids = [...view.ticked].sort((a, b) => a - b);
    view.add.disabled = true;
    post({ op: "add", session: view.session, ids });
  }

  // ---- preview pane ----

  function releasePreview() {
    if (!view) return;
    clearTimeout(view.previewTimer);
    const media = view.media;
    view.media = null;
    if (!media) return;
    if (media.abort) media.abort.abort();
    const node = media.node;
    if (node) {
      if (node.pause) node.pause();
      node.removeAttribute("src");
      if (node.load) node.load();
      node.remove();
    }
    if (media.url) URL.revokeObjectURL(media.url);
  }

  function setActive(index) {
    if (index === view.active) return;
    const old = view.cards[view.active];
    if (old) {
      old.classList.remove("is-selected");
      old.tabIndex = -1;
    }
    view.active = index;
    const card = view.cards[index];
    card.classList.add("is-selected");
    card.tabIndex = 0;
    showPreview(view.items[index]);
  }

  function syncTickButton(node, item) {
    const ticked = view.ticked.has(item.id);
    node.disabled = item.inLibrary;
    node.setAttribute("aria-pressed", ticked ? "true" : "false");
    node.textContent = item.inLibrary
      ? t("picker.inLibrary", "In library")
      : ticked ? t("picker.ticked", "✓ Selected") : t("picker.tick", "Select");
  }

  function showPreview(item, playing = true) {
    releasePreview();
    const stage = el("div", "picker-stage");
    if (item.thumb) {
      const still = el("img", "picker-still");
      still.alt = "";
      still.src = item.thumb;
      stage.append(still);
    } else {
      stage.append(placeholder(item));
    }
    const name = el("div", "picker-name", item.title);
    const meta = el("div", "picker-meta", kindLabel(item.kind));
    const where = el("div", "picker-where", item.folder);
    const note = el("div", "picker-note");
    if (item.tooLarge) note.textContent = t("picker.tooLarge", "Too large to play here. It can still be added.");
    const tickButton = button("win-btn picker-tick-btn", "", () => toggle(view.active));
    syncTickButton(tickButton, item);
    view.preview.replaceChildren(stage, name, meta, where, note, tickButton);
    if (playing) view.previewTimer = setTimeout(() => play(item, stage, meta, note), PREVIEW_DELAY_MS);
  }

  function describe(meta, item, width, height, seconds) {
    const parts = [kindLabel(item.kind)];
    if (width && height) parts.push(`${width} × ${height}`);
    if (Number.isFinite(seconds) && seconds > 0) {
      const total = Math.round(seconds);
      parts.push(`${Math.floor(total / 60)}:${String(total % 60).padStart(2, "0")}`);
    }
    meta.textContent = parts.join(" · ");
  }

  /** Loads the moving picture of the active item; nothing else in the picker moves. */
  function play(item, stage, meta, note) {
    if (!view || document.hidden) return;
    if (item.media) {
      playVideo(item, stage, meta, note);
    } else if (item.full) {
      const img = el("img", "picker-full");
      img.alt = item.title;
      view.media = { node: img };
      img.addEventListener("load", () => {
        stage.replaceChildren(img);
        if (item.ownPicture) describe(meta, item, img.naturalWidth, img.naturalHeight);
      });
      img.src = item.full;
    }
  }

  function playVideo(item, stage, meta, note) {
    const media = { abort: new AbortController() };
    view.media = media;
    const cannot = () => {
      note.textContent = t("picker.noPlayback", "This format cannot be played here. It can still be added.");
    };
    // WebKitGTK cannot stream media from the app's own protocol, so the file is fetched.
    fetch(item.media, { signal: media.abort.signal })
      .then((response) => {
        if (!response.ok) throw new Error(String(response.status));
        return response.blob();
      })
      .then((blob) => {
        if (!view || view.media !== media) return;
        const video = el("video", "picker-full");
        video.muted = true;
        video.defaultMuted = true;
        video.loop = true;
        video.autoplay = true;
        video.playsInline = true;
        video.setAttribute("aria-label", item.title);
        video.addEventListener("loadedmetadata", () =>
          describe(meta, item, video.videoWidth, video.videoHeight, video.duration));
        video.addEventListener("error", () => {
          if (view && view.media === media) cannot();
        });
        media.url = URL.createObjectURL(blob);
        media.node = video;
        // In the page before it gets its source: WebKit does not run a detached video.
        stage.append(video);
        video.addEventListener("canplay", () => video.play().catch((error) => {
          note.textContent = String(error);
        }));
        video.src = media.url;
      })
      .catch((error) => {
        if (error.name !== "AbortError" && view && view.media === media) cannot();
      });
  }

  // A minimized window is not reported as hidden on Wayland, so losing focus also stops
  // the moving picture; the still stays in its place.
  function hold() {
    if (!view || view.active < 0) return;
    const facts = view.preview.querySelector(".picker-meta")?.textContent;
    showPreview(view.items[view.active], false);
    if (facts) view.preview.querySelector(".picker-meta").textContent = facts;
  }

  function resume() {
    if (!view || view.active < 0 || view.media || document.hidden) return;
    showPreview(view.items[view.active]);
  }

  function onVisibility() {
    if (document.hidden) hold();
    else resume();
  }

  // ---- keyboard ----

  function columns() {
    const first = view.cards[0];
    let count = 0;
    while (count < view.cards.length && view.cards[count].offsetTop === first.offsetTop) count += 1;
    return Math.max(count, 1);
  }

  function move(to) {
    const index = Math.max(0, Math.min(view.cards.length - 1, to));
    setActive(index);
    view.cards[index].focus();
    view.cards[index].scrollIntoView({ block: "nearest" });
  }

  function onKey(e) {
    if (!view) return;
    // The app's own shortcuts (Space pauses the wallpaper) stay out of the picker.
    e.stopPropagation();
    if (e.key === "Escape") {
      e.preventDefault();
      post({ op: "close" });
      return;
    }
    const inGrid = e.target.closest && e.target.closest(".picker-grid");
    const onControl = e.target.closest && e.target.closest("button") && !inGrid;
    if (onControl || !view.cards.length) return;
    const steps = { ArrowLeft: -1, ArrowRight: 1, ArrowUp: -columns(), ArrowDown: columns() };
    if (e.key in steps) move(view.active + steps[e.key]);
    else if (e.key === "Home") move(0);
    else if (e.key === "End") move(view.cards.length - 1);
    else if (e.key === " ") toggle(view.active);
    else if (e.key === "Enter") addTicked();
    else return;
    e.preventDefault();
  }

  window.__framePicker = function (msg) {
    if (msg.state === "scanning") scanning(msg.found);
    else if (msg.state === "ready") ready(msg);
    else if (msg.state === "error" && view) {
      view.status.textContent = msg.message;
      view.add.disabled = view.ticked.size === 0;
    } else if (msg.state === "closed") {
      shut();
      if (msg.added) document.querySelector('.folder-tab[data-view="installed"]').click();
    }
  };

  document.addEventListener("DOMContentLoaded", () => {
    document.getElementById("btn-browse-folder").addEventListener("click", () => {
      document.getElementById("import-menu").hidden = true;
      const toggleButton = document.getElementById("btn-import");
      toggleButton.classList.remove("is-open", "is-active");
      toggleButton.setAttribute("aria-expanded", "false");
      post({ op: "choose" });
    });
    document.getElementById("btn-empty-add").addEventListener("click", () => post({ op: "choose" }));
  });
})();

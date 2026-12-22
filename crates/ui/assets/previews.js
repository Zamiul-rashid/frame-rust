/**
 * Loads the remote preview pictures of the Discover grid: only for cards in or near view, a few
 * at a time per host, with one retry, and revealing the first screenful in one go.
 */
(function () {
  "use strict";

  const PER_HOST = 8;
  const TRIES = 2;
  const RETRY_MS = 1000;
  /** A request that neither loads nor fails is given up after this long. */
  const STALL_MS = 20000;
  /** The first screenful waits this long for its slowest picture. */
  const HOLD_MS = 1000;

  /** Cards of one render of the grid, keyed by their element. */
  const jobs = new WeakMap();
  const hosts = new Map();
  let observer = null;
  let group = null;

  function hostOf(url) {
    const match = /^[a-z]+:\/\/([^/?#]+)/i.exec(url);
    return match ? match[1].toLowerCase() : "";
  }

  function pump(name) {
    const host = hosts.get(name);
    while (host.busy < PER_HOST && host.queue.length > 0) {
      const job = host.queue.shift();
      // The user moved to another page: ask again only if this card comes back.
      if (!job.card.isConnected) {
        job.state = "idle";
        observer.observe(job.card);
        continue;
      }
      host.busy += 1;
      start(job, host, name);
    }
  }

  function start(job, host, name) {
    job.tries += 1;
    const img = job.img;
    let timer = 0;
    const finish = (ok) => {
      clearTimeout(timer);
      img.onload = null;
      img.onerror = null;
      host.busy -= 1;
      if (ok) {
        settle(job, "done");
      } else {
        img.removeAttribute("src");
        if (job.tries < TRIES) {
          setTimeout(() => enqueue(job), RETRY_MS);
        } else {
          settle(job, "failed");
        }
      }
      pump(name);
    };
    img.onload = () => finish(img.naturalWidth > 0);
    img.onerror = () => finish(false);
    timer = setTimeout(() => finish(false), STALL_MS);
    img.src = job.url;
  }

  function enqueue(job) {
    job.state = "queued";
    const name = hostOf(job.url);
    let host = hosts.get(name);
    if (!host) {
      host = { busy: 0, queue: [] };
      hosts.set(name, host);
    }
    host.queue.push(job);
    pump(name);
  }

  function settle(job, state) {
    job.state = state;
    if (group && group.waiting.delete(job)) {
      group.ready.push(job);
      if (group.waiting.size === 0) release();
      else if (!group.timer) group.timer = setTimeout(release, HOLD_MS);
      return;
    }
    show(job);
  }

  function release() {
    const done = group;
    if (!done) return;
    group = null;
    clearTimeout(done.timer);
    done.ready.forEach(show);
  }

  function show(job) {
    job.card.classList.remove("is-loading");
    job.card.classList.toggle("is-broken", job.state === "failed");
    if (job.state === "done") job.done(job.img);
  }

  function onIntersect(entries) {
    const near = entries.filter((e) => e.isIntersecting && jobs.get(e.target));
    if (near.length === 0) return;
    // The first cards that come into view are revealed together.
    const first = group && group.open ? group : null;
    for (const entry of near) {
      const job = jobs.get(entry.target);
      observer.unobserve(entry.target);
      if (job.state !== "idle") continue;
      const root = entry.rootBounds;
      const rect = entry.boundingClientRect;
      // `rootBounds` includes the margin of one screen on either side.
      const third = root ? root.height / 3 : 0;
      const visible = Boolean(root) && rect.top < root.bottom - third && rect.bottom > root.top + third;
      job.visible = visible;
      if (first && visible) first.waiting.add(job);
    }
    if (first) first.open = false;
    const queued = near.map((e) => jobs.get(e.target)).filter((job) => job.state === "idle");
    queued.sort((a, b) => Number(b.visible) - Number(a.visible));
    queued.forEach(enqueue);
  }

  window.FramePreviews = {
    /** Starts a new page: its first visible cards are held back and shown together. */
    newPage(scroller) {
      release();
      if (!observer) {
        observer = new IntersectionObserver(onIntersect, { root: scroller, rootMargin: "100% 0px" });
      }
      group = { open: true, waiting: new Set(), ready: [], timer: 0 };
    },

    /**
     * Loads `url` into `img` once `card` is near the view, then calls `done(img)`. The card
     * carries `is-loading` until then and `is-broken` if the picture cannot be had.
     */
    add(card, img, url, done) {
      const job = { card, img, url, done, state: "idle", tries: 0, visible: false };
      jobs.set(card, job);
      card.classList.add("is-loading");
      observer.observe(card);
    },

    /** Asks once more for a picture that failed. */
    retry(card) {
      const job = jobs.get(card);
      if (!job || job.state !== "failed") return;
      job.tries = 0;
      card.classList.remove("is-broken");
      card.classList.add("is-loading");
      enqueue(job);
    },
  };
})();

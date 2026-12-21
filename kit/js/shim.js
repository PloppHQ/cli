// Plopp SDK and localStorage replacement. The per-app server injects this as the first
// script of every page (kit/src/server.rs, boot_script), right after
// `window.__PLOPP__ = { token, app, rev, snapshot }`.
// It must never contain a closing script tag or an HTML comment opener (a Rust test checks this).
((win) => {
  const P = win.__PLOPP__;
  delete win.__PLOPP__;
  const give = (w, storage, sdk) => {
    Object.defineProperty(w, 'localStorage', { value: storage, configurable: false, enumerable: true });
    Object.defineProperty(w, 'plopp', { value: sdk, configurable: false, enumerable: true });
  };
  // One store per app: a bundle page in a frame of the app uses the store of the
  // frame above it, so both always see the same data. Reading the frame above throws when that frame
  // is Plopp's window (another origin); then this is the app's top frame and it makes the store.
  try {
    const up = win.parent;
    if (up !== win && up.plopp && up.localStorage) {
      give(win, up.localStorage, up.plopp);
      return;
    }
  } catch (e) {
    // the frame above is on another origin
  }
  const MAX_BODY_BYTES = 32 * 1024 * 1024; // the server's request body limit (no storage quota)
  const KEEPALIVE_BYTES = 60000; // browsers refuse keepalive bodies over 64 KiB in flight (Fetch spec)
  // One request carries writes worth up to this many characters, or one bigger write. JSON escaping
  // and UTF-8 make at most 6 bytes of one character, so a batch stays under 24 MB plus a little.
  const BATCH_CHARS = 4 * 1024 * 1024;
  const OP_CHARS = 64; // counted per write for its seq, key and value framing
  const RETRY_MS = 1000;
  const source = P.app.mode === 'app' ? 'tab' : P.app.mode;
  // A browser can send the last writes of a page only after it asked for the next one (WebKit on iOS: 0.4 s later),
  // so the next page's data can miss them. The page leaves them here; the next page goes on as the same client,
  // with the same numbers, and the host applies each of them once and in order.
  const HANDOVER = '__plopp.unconfirmed';
  const HANDOVER_MS = 60000; // a page that loads later starts without them: they were sent, or are out of date
  const handed = (() => {
    try {
      const text = win.sessionStorage.getItem(HANDOVER);
      if (!text) return null;
      win.sessionStorage.removeItem(HANDOVER);
      const h = JSON.parse(text);
      return h.app === P.app.id && Date.now() - h.at < HANDOVER_MS ? h : null;
    } catch (e) {
      return null; // not allowed here
    }
  })();
  // getRandomValues, not randomUUID: it also works outside secure contexts.
  const client = handed ? handed.client : Array.from(win.crypto.getRandomValues(new Uint8Array(16)), (b) => b.toString(16).padStart(2, '0')).join('');
  const enc = new TextEncoder();
  const data = new Map(Object.entries(P.snapshot));
  const queue = []; // writes the host has not confirmed, oldest first
  const pending = new Map(); // key -> seq of its last write, until the event stream has shown that write
  const listeners = new Set();
  let seq = handed ? handed.seq : 0;
  let inFlight = 0;
  let retry = null;
  let scheduled = false;

  const emit = (keys, from) => {
    if (!keys.length) return;
    for (const fn of [...listeners]) {
      try {
        fn({ keys, source: from });
      } catch (e) {
        console.error(e);
      }
    }
  };

  const confirm = (lastSeq) => {
    while (queue.length && queue[0].seq <= lastSeq) queue.shift();
  };
  const settle = (lastSeq) => {
    confirm(lastSeq);
    for (const [key, s] of pending) if (s <= lastSeq) pending.delete(key);
  };

  // Every request carries the oldest unconfirmed writes. The host applies only seq numbers it has not
  // seen from this client, so overlapping or repeated requests keep the order and apply once.
  const send = (final) => {
    const ops = [];
    let size = 0;
    for (const op of queue) {
      size += OP_CHARS + op.key.length + (op.value === null ? 0 : op.value.length);
      if (ops.length && size > BATCH_CHARS) break;
      ops.push(op);
    }
    const body = JSON.stringify({ client, source, ops });
    const keepalive = final && body.length <= KEEPALIVE_BYTES && enc.encode(body).length <= KEEPALIVE_BYTES;
    inFlight++;
    return win
      .fetch('/__plopp/kv', {
        method: 'POST',
        keepalive,
        headers: { 'content-type': 'application/json', 'x-plopp-token': P.token },
        body,
      })
      .then((r) => {
        if (r.status >= 500) throw new Error(`status ${r.status}`);
        if (!r.ok) {
          console.error(`Plopp: the host refused a storage write (${r.status})`);
          // The event stream never shows these writes.
          for (const op of ops) if (pending.get(op.key) === op.seq) pending.delete(op.key);
        }
        confirm(ops[ops.length - 1].seq);
      })
      .catch(() => {
        if (retry === null) {
          retry = win.setTimeout(() => {
            retry = null;
            pump();
          }, RETRY_MS);
        }
      })
      .finally(() => {
        inFlight--;
        pump();
      });
  };

  const pump = () => {
    if (queue.length && !inFlight && retry === null) send(false);
  };

  // True when the write, sent alone, makes a request body over the server's limit.
  const tooLarge = (key, value) => {
    if ((key.length + value.length) * 6 + 256 <= MAX_BODY_BYTES) return false;
    const body = JSON.stringify({ client, source, ops: [{ seq: seq + 1, key, value }] });
    return body.length > MAX_BODY_BYTES || enc.encode(body).length > MAX_BODY_BYTES;
  };

  const write = (key, value) => {
    queue.push({ seq: ++seq, key, value });
    pending.set(key, seq);
    if (!scheduled) {
      scheduled = true;
      queueMicrotask(() => {
        scheduled = false;
        pump();
      });
    }
  };

  // Sends now, also while a request is in flight, until nothing is left or the host cannot be reached.
  const flush = async () => {
    while (queue.length) {
      const first = queue[0].seq;
      await send(true);
      if (queue.length && queue[0].seq === first) return false;
    }
    return true;
  };

  const api = {
    getItem: (k) => {
      k = String(k);
      return data.has(k) ? data.get(k) : null;
    },
    setItem: (k, v) => {
      k = String(k);
      v = String(v);
      if (tooLarge(k, v)) {
        throw new DOMException(`Plopp: the value of "${k}" is too large to save (over 32 MB)`, 'QuotaExceededError');
      }
      data.set(k, v);
      write(k, v);
    },
    removeItem: (k) => {
      k = String(k);
      if (data.delete(k)) write(k, null);
    },
    clear: () => {
      for (const k of [...data.keys()]) api.removeItem(k);
    },
    key: (i) => [...data.keys()][i] ?? null,
    get length() {
      return data.size;
    },
  };

  const store = new Proxy(api, {
    get(t, p) {
      if (p in t) return t[p];
      return typeof p === 'string' && data.has(p) ? data.get(p) : undefined;
    },
    set(t, p, v) {
      if (typeof p === 'string') api.setItem(p, v);
      return true;
    },
    deleteProperty(t, p) {
      if (typeof p === 'string') api.removeItem(p);
      return true;
    },
    has(t, p) {
      return p in t || data.has(p);
    },
    ownKeys() {
      return [...data.keys()];
    },
    getOwnPropertyDescriptor(t, p) {
      return typeof p === 'string' && data.has(p) ? { value: data.get(p), writable: true, enumerable: true, configurable: true } : undefined;
    },
  });

  // Changes from other frames, widgets, actions or the CLI. A key with a write of ours that the event stream has
  // not shown yet keeps its local value: the stream is in rev order, so what it shows before that write is older.
  // The answer to the request does not settle a write: it can come before an older event (two connections).
  const apply = (ops, from) => {
    const keys = [];
    for (const { key, value } of ops) {
      if (pending.has(key)) continue;
      const before = data.has(key) ? data.get(key) : null;
      if (before === value) continue;
      if (value === null) data.delete(key);
      else data.set(key, value);
      keys.push(key);
    }
    emit(keys, from);
  };

  const replace = (all) => {
    const ops = [];
    for (const key of data.keys()) if (!Object.hasOwn(all, key)) ops.push({ key, value: null });
    for (const [key, value] of Object.entries(all)) ops.push({ key, value });
    apply(ops, 'host');
  };

  if (handed) {
    for (const op of handed.ops) {
      if (op.value === null) data.delete(op.key);
      else data.set(op.key, op.value);
      queue.push(op);
      pending.set(op.key, op.seq);
    }
    queueMicrotask(pump);
  }

  // `since` beyond every revision: after a handover the stream starts with a snapshot, which says what the host has.
  const events = new win.EventSource(`/__plopp/events?token=${encodeURIComponent(P.token)}&since=${handed ? Number.MAX_SAFE_INTEGER : P.rev}&client=${client}`);
  events.addEventListener('change', (m) => {
    const c = JSON.parse(m.data);
    if (c.client === client) settle(c.seq);
    else apply(c.ops, c.source);
  });
  // A snapshot can replace our own echo (a new connection, or a stream that fell behind); its `seq`
  // tells which of our writes it already contains.
  events.addEventListener('snapshot', (m) => {
    const s = JSON.parse(m.data);
    settle(s.seq);
    replace(s.data);
  });

  win.addEventListener('pagehide', (e) => {
    if (!queue.length) return;
    // A page that the browser keeps (`persisted`) can come back, as this client: it hands nothing on.
    if (!e.persisted) {
      try {
        win.sessionStorage.setItem(HANDOVER, JSON.stringify({ app: P.app.id, at: Date.now(), client, seq, ops: queue }));
      } catch (err) {
        // full or not allowed: the request below still carries the writes
      }
    }
    send(true);
  });
  // Plopp's window asks before it removes the frame (closing a tab):
  // { plopp: 'flush', id } -> { plopp: 'flushed', id, ok }.
  win.addEventListener('message', (e) => {
    if (win.parent === win || e.source !== win.parent || !e.data || e.data.plopp !== 'flush') return;
    flush().then((ok) => win.parent.postMessage({ plopp: 'flushed', id: e.data.id, ok }, '*'));
  });

  const call = async (method, op, query, body) => {
    const r = await win.fetch(`/__plopp/files/${op}?${query}`, { method, headers: { 'x-plopp-token': P.token }, body });
    if (!r.ok) throw new Error(`plopp.files.${op}: ${(await r.text()) || r.status}`);
    return r;
  };
  // Sent as they are, also when they come from another frame of the app (there `instanceof` is false).
  const isBytes = (d) => ArrayBuffer.isView(d) || ['Blob', 'File', 'ArrayBuffer'].includes(Object.prototype.toString.call(d).slice(8, -1));
  const at = (path) => `path=${encodeURIComponent(path)}`;
  const files = {
    list: async (path = '') => (await call('GET', 'list', at(path))).json(),
    read: async (path, as = 'text') => {
      const r = await call('GET', 'read', at(path));
      if (as === 'bytes') return new Uint8Array(await r.arrayBuffer());
      return as === 'json' ? r.json() : r.text();
    },
    write: async (path, d) => {
      const body = typeof d === 'string' || isBytes(d) ? d : JSON.stringify(d);
      // Checked here: the server refuses such a request with a text about the request, not about the file.
      const bytes = typeof body !== 'string' ? (body?.byteLength ?? body?.size ?? 0) : body.length * 3 <= MAX_BODY_BYTES ? 0 : enc.encode(body).length;
      if (bytes > MAX_BODY_BYTES) throw new Error(`plopp.files.write: "${path}" is too large to save (over 32 MB)`);
      await call('PUT', 'write', at(path), body);
    },
    remove: async (path) => {
      await call('POST', 'remove', at(path));
    },
    pick: async (folderId) => (await call('POST', 'pick', `folder=${encodeURIComponent(folderId)}`)).json(),
  };

  const plopp = Object.freeze({
    app: Object.freeze({ ...P.app }),
    files: Object.freeze(files),
    // later parts of the SDK: present so apps written for later versions do not crash.
    actions: Object.freeze({ handle: (id, fn) => () => {} }), // returns an unsubscribe function
    widget: null,
    on(event, fn) {
      if (event !== 'change') throw new TypeError(`plopp.on: unknown event "${event}"`);
      listeners.add(fn);
      return () => {
        listeners.delete(fn);
      };
    },
  });

  // Links to other websites. The app's frame stays on the app: a click on a link to
  // another origin, and `window.open` with such a link, go to the host instead, which opens http:,
  // https: and mailto: links in the user's browser or mail program and nothing else. Links inside
  // the app, and links that only run in the page (javascript:, blob:, data:, about:), are left alone.
  const OPENED_OUTSIDE = ['http:', 'https:', 'mailto:'];
  const IN_PAGE = ['javascript:', 'blob:', 'data:', 'about:'];
  // True when the link leads out of the app; then the caller must not follow it.
  const leaves = (href, base) => {
    let url;
    try {
      url = new URL(href, base);
    } catch (e) {
      return false;
    }
    if (url.origin === win.location.origin || IN_PAGE.includes(url.protocol)) return false;
    if (OPENED_OUTSIDE.includes(url.protocol)) {
      win
        .fetch('/__plopp/open', { method: 'POST', headers: { 'content-type': 'application/json', 'x-plopp-token': P.token }, body: JSON.stringify({ url: url.href }) })
        .then((r) => {
          if (!r.ok) console.error(`Plopp: the host did not open the link (${r.status})`);
        })
        .catch(() => {});
    }
    return true;
  };
  const guardLinks = (w, doc) => {
    const onClick = (e) => {
      if (e.type === 'auxclick' && e.button !== 1) return; // only the middle button; not a right click
      const link = e.target && e.target.closest && e.target.closest('a[href], area[href]');
      if (link && !e.defaultPrevented && leaves(link.getAttribute('href'), doc.baseURI)) e.preventDefault();
    };
    doc.addEventListener('click', onClick);
    doc.addEventListener('auxclick', onClick); // the middle mouse button
    const open = w.open;
    if (typeof open === 'function') {
      w.open = function (url, ...rest) {
        return url != null && leaves(String(url), doc.baseURI) ? null : open.call(w, url, ...rest);
      };
    }
  };

  // Frames the app makes itself on its own origin (srcdoc, about:blank, blob:) get no boot script.
  // This frame hands them its store: when the frame element is added, when it loads, and when the
  // app reads `contentWindow`. A frame on another origin throws on the first access and is left alone.
  const watched = new WeakSet();
  const hooked = new WeakSet();
  const share = (w) => {
    try {
      if (!w || w === win) return;
      if (w.localStorage !== store) give(w, store, plopp);
      watch(w);
    } catch (e) {
      // another origin
    }
  };
  const watch = (w) => {
    const doc = w.document;
    if (!doc || !w.MutationObserver || watched.has(doc)) return;
    watched.add(doc);
    guardLinks(w, doc);
    const read = Object.getOwnPropertyDescriptor(w.HTMLIFrameElement.prototype, 'contentWindow');
    const adopt = (el) => {
      share(read.get.call(el));
      if (hooked.has(el)) return;
      hooked.add(el);
      el.addEventListener('load', () => share(read.get.call(el)));
    };
    const frames = (node) => (node.nodeType === 1 ? [...(node.matches('iframe') ? [node] : []), ...node.querySelectorAll('iframe')] : []);
    if (!read.get.plopp) {
      const get = function () {
        const child = read.get.call(this);
        share(child);
        return child;
      };
      get.plopp = true;
      Object.defineProperty(w.HTMLIFrameElement.prototype, 'contentWindow', { ...read, get });
      const readDoc = Object.getOwnPropertyDescriptor(w.HTMLIFrameElement.prototype, 'contentDocument');
      if (readDoc) {
        Object.defineProperty(w.HTMLIFrameElement.prototype, 'contentDocument', {
          ...readDoc,
          get() {
            share(read.get.call(this));
            return readDoc.get.call(this);
          },
        });
      }
    }
    new w.MutationObserver((records) => {
      for (const r of records) for (const node of r.addedNodes) frames(node).forEach(adopt);
    }).observe(doc, { childList: true, subtree: true });
    if (doc.documentElement) frames(doc.documentElement).forEach(adopt);
  };

  give(win, store, plopp);
  watch(win);
})(window);

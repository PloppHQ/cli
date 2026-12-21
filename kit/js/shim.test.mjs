// Unit tests for shim.js. Run: node --test kit/js/shim.test.mjs
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { runInNewContext } from 'node:vm';

const SRC = readFileSync(new URL('./shim.js', import.meta.url), 'utf8');
const CLIENT = '07'.repeat(16); // what the fake getRandomValues produces

// Runs the shim against a fake window. fetch calls stay pending until the test resolves or rejects them.
function boot({ snapshot = { seed: 'from-snapshot' }, rev = 3, above = null, dom = null, id = 'com.x.todo', session = null } = {}) {
  const calls = [];
  const handlers = {};
  const posted = [];
  const timers = [];
  const parent = above || { postMessage: (msg, origin) => posted.push({ msg, origin }) };
  const win = {
    __PLOPP__: { token: 'tok', app: { id, name: 'Todo', version: '1.0', host: 'This Mac', mode: 'app' }, rev, snapshot },
    parent,
    crypto: { getRandomValues: (a) => a.fill(7) },
    location: { href: 'http://127.0.0.1:4000/sub/page.html', origin: 'http://127.0.0.1:4000' },
    EventSource: class {
      constructor(url) {
        this.url = url;
        this.handlers = {};
        win.es = this;
      }
      addEventListener(type, fn) {
        this.handlers[type] = fn;
      }
      emit(type, obj) {
        this.handlers[type]({ data: JSON.stringify(obj) });
      }
    },
    setTimeout: (fn, ms) => timers.push({ fn, ms }),
    addEventListener: (type, fn) => {
      handlers[type] = fn;
    },
    fetch: (url, init) =>
      new Promise((resolve, reject) => {
        const json = init.headers['content-type'] === 'application/json';
        calls.push({ url, init, body: json ? JSON.parse(init.body) : init.body, resolve, reject });
      }),
  };
  if (session) win.sessionStorage = session;
  Object.assign(win, dom);
  new Function('window', SRC)(win);
  return { win, calls, posted, timers, fire: (type, ev = {}) => handlers[type](ev) };
}

const tick = () => new Promise((r) => setImmediate(r));
const res = (status = 204, body = '') => ({
  ok: status < 300,
  status,
  text: async () => body,
  json: async () => JSON.parse(body),
  arrayBuffer: async () => {
    const u = new TextEncoder().encode(body);
    return u.buffer.slice(u.byteOffset, u.byteOffset + u.byteLength);
  },
});

test('localStorage reads the snapshot synchronously and behaves like Storage', () => {
  const { win } = boot();
  const ls = win.localStorage;
  assert.equal(ls.getItem('seed'), 'from-snapshot');
  assert.equal(ls.seed, 'from-snapshot');
  assert.ok('seed' in ls);
  assert.deepEqual(Object.keys(ls), ['seed']);
  assert.equal(ls.length, 1);
  assert.equal(ls.key(0), 'seed');
  assert.equal(ls.key(5), null);
  assert.equal(ls.getItem('nope'), null);
  ls.n = 5;
  assert.equal(ls.getItem('n'), '5');
  delete ls.n;
  assert.equal(ls.getItem('n'), null);
  ls.clear();
  assert.equal(ls.length, 0);
});

test('writes in one tick go out as one ordered batch', async () => {
  const { win, calls } = boot();
  win.localStorage.setItem('a', '1');
  win.localStorage.setItem('a', '2');
  win.localStorage.b = 'x';
  win.localStorage.removeItem('seed');
  win.localStorage.removeItem('missing'); // no write for a key that is not there
  await tick();
  assert.equal(calls.length, 1);
  assert.equal(calls[0].url, '/__plopp/kv');
  assert.equal(calls[0].init.method, 'POST');
  assert.equal(calls[0].init.headers['x-plopp-token'], 'tok');
  assert.equal(calls[0].init.keepalive, false);
  assert.deepEqual(calls[0].body, {
    client: CLIENT,
    source: 'tab',
    ops: [
      { seq: 1, key: 'a', value: '1' },
      { seq: 2, key: 'a', value: '2' },
      { seq: 3, key: 'b', value: 'x' },
      { seq: 4, key: 'seed', value: null },
    ],
  });
});

test('one request at a time; the next carries only unconfirmed writes', async () => {
  const { win, calls } = boot();
  win.localStorage.setItem('a', '1');
  await tick();
  win.localStorage.setItem('b', '2');
  await tick();
  assert.equal(calls.length, 1, 'waits for the first request');
  calls[0].resolve(res());
  await tick();
  assert.equal(calls.length, 2);
  assert.deepEqual(calls[1].body.ops, [{ seq: 2, key: 'b', value: '2' }]);
});

test('page hide sends at once, also while a request is in flight, with keepalive', async () => {
  const { win, calls, fire } = boot();
  win.localStorage.setItem('a', '1');
  await tick();
  win.localStorage.setItem('b', '2');
  fire('pagehide');
  assert.equal(calls.length, 2);
  assert.deepEqual(calls[1].body.ops.map((o) => o.seq), [1, 2], 'carries all unconfirmed writes in order');
  assert.equal(calls[1].init.keepalive, true);
  await tick();
  assert.equal(calls.length, 2, 'no extra request');
});

test('a value over 64 KiB is sent without keepalive, so the browser does not refuse it', () => {
  const { win, calls, fire } = boot();
  win.localStorage.setItem('big', 'x'.repeat(70000));
  fire('pagehide');
  assert.equal(calls[0].init.keepalive, false);
  assert.equal(calls[0].body.ops[0].value.length, 70000);
});

test('the flush message answers after the host confirmed everything', async () => {
  const { win, calls, posted, fire } = boot();
  win.localStorage.setItem('big', 'x'.repeat(100 * 1024));
  fire('message', { source: {}, data: { plopp: 'flush', id: 1 } }); // not from Plopp's window: ignored
  fire('message', { source: win.parent, data: { plopp: 'flush', id: 7 } });
  assert.equal(calls.length, 1);
  assert.equal(calls[0].init.keepalive, false);
  await tick();
  assert.equal(calls.length, 1);
  assert.deepEqual(posted, []);
  calls[0].resolve(res());
  await tick();
  assert.deepEqual(posted, [{ msg: { plopp: 'flushed', id: 7, ok: true }, origin: '*' }]);
});

test('a failed request is retried after a second with the same writes', async () => {
  const { win, calls, timers } = boot();
  win.localStorage.setItem('a', '1');
  await tick();
  calls[0].reject(new TypeError('Load failed'));
  await tick();
  assert.deepEqual(timers.map((t) => t.ms), [1000]);
  win.localStorage.setItem('b', '2');
  await tick();
  assert.equal(calls.length, 1, 'waits for the retry');
  timers[0].fn();
  await tick();
  assert.deepEqual(calls[1].body.ops.map((o) => o.seq), [1, 2]);
});

test('a refused batch (4xx, e.g. 413 for a body over 32 MB) is dropped and logged', async (t) => {
  const error = t.mock.method(console, 'error', () => {});
  const { win, calls } = boot();
  win.localStorage.setItem('a', '1');
  await tick();
  calls[0].resolve(res(413, 'too large'));
  await tick();
  assert.equal(error.mock.callCount(), 1);
  win.localStorage.setItem('b', '2');
  await tick();
  assert.deepEqual(calls[1].body.ops.map((o) => o.seq), [2]);
});

test('there is no quota: a 20 MB value is stored and sent', async () => {
  const { win, calls } = boot();
  win.localStorage.setItem('big', 'x'.repeat(20 * 1024 * 1024));
  assert.equal(win.localStorage.getItem('big').length, 20 * 1024 * 1024);
  await tick();
  assert.equal(calls[0].body.ops[0].value.length, 20 * 1024 * 1024);
});

test('a value that cannot fit into one request throws QuotaExceededError and changes nothing', async () => {
  const { win, calls } = boot();
  win.localStorage.setItem('k', 'old');
  const MB = 1024 * 1024;
  assert.throws(() => win.localStorage.setItem('k', 'x'.repeat(32 * MB)), { name: 'QuotaExceededError' });
  assert.throws(() => win.localStorage.setItem('k', '\u0000'.repeat(6 * MB)), { name: 'QuotaExceededError' }, '36 MB once escaped as JSON');
  assert.throws(() => win.localStorage.setItem('k', 'é'.repeat(17 * MB)), { name: 'QuotaExceededError' }, '34 MB as UTF-8');
  assert.throws(() => { win.localStorage.k = 'x'.repeat(32 * MB); }, { name: 'QuotaExceededError' });
  assert.equal(win.localStorage.getItem('k'), 'old');
  win.localStorage.setItem('fits', 'x'.repeat(32 * MB - 1024));
  await tick();
  assert.deepEqual(calls[0].body.ops.map((o) => [o.seq, o.key]), [[1, 'k']], 'the refused writes queued nothing');
  calls[0].resolve(res());
  await tick();
  assert.deepEqual(calls[1].body.ops.map((o) => [o.seq, o.key]), [[2, 'fits']]);
});

test('many small writes are split so each request stays under the body limit', async () => {
  const { win, calls } = boot();
  for (let i = 0; i < 70000; i++) win.localStorage.setItem(`k${i}`, 'v');
  await tick();
  const first = calls[0].body.ops.length;
  assert.ok(first > 1000 && first < 70000, `first request carries ${first} writes`);
  assert.ok(new TextEncoder().encode(calls[0].init.body).length < 32 * 1024 * 1024);
  calls[0].resolve(res());
  await tick();
  assert.equal(calls[1].body.ops[0].seq, first + 1);
  assert.equal(first + calls[1].body.ops.length, 70000);
});

test('changes from other frames update the store and call listeners; own echoes are ignored', () => {
  const { win } = boot();
  const seen = [];
  win.plopp.on('change', (e) => seen.push(e));
  win.es.emit('change', { rev: 4, client: 'other', source: 'tab', ops: [{ key: 'a', value: '1' }, { key: 'seed', value: null }] });
  assert.equal(win.localStorage.getItem('a'), '1');
  assert.equal(win.localStorage.getItem('seed'), null);
  win.es.emit('change', { rev: 5, client: CLIENT, seq: 1, source: 'tab', ops: [{ key: 'a', value: 'echo' }] });
  assert.equal(win.localStorage.getItem('a'), '1');
  assert.deepEqual(seen, [{ keys: ['a', 'seed'], source: 'tab' }]);
});

test('a newer write by another frame wins after our own echo, even before our request returns', async () => {
  const { win, calls } = boot();
  const seen = [];
  win.plopp.on('change', (e) => seen.push(e));
  win.localStorage.setItem('a', 'mine');
  await tick();
  win.es.emit('change', { rev: 4, client: CLIENT, seq: 1, source: 'tab', ops: [{ key: 'a', value: 'mine' }] });
  win.es.emit('change', { rev: 5, client: 'other', seq: 1, source: 'tab', ops: [{ key: 'a', value: 'theirs' }] });
  assert.equal(win.localStorage.getItem('a'), 'theirs');
  assert.deepEqual(seen, [{ keys: ['a'], source: 'tab' }]);
  calls[0].resolve(res());
  await tick();
  assert.equal(win.localStorage.getItem('a'), 'theirs');
  assert.equal(calls.length, 1);
});

test('a key with an unconfirmed local write keeps its local value', () => {
  const { win } = boot();
  const seen = [];
  win.plopp.on('change', (e) => seen.push(e));
  win.localStorage.setItem('a', 'mine');
  win.es.emit('change', { rev: 4, client: 'other', source: 'cli', ops: [{ key: 'a', value: 'theirs' }, { key: 'b', value: 'x' }] });
  assert.equal(win.localStorage.getItem('a'), 'mine');
  assert.equal(win.localStorage.getItem('b'), 'x');
  assert.deepEqual(seen, [{ keys: ['b'], source: 'cli' }]);
});

test('a snapshot event replaces the data except unconfirmed keys', () => {
  const { win } = boot({ snapshot: { seed: 'old', gone: '1' } });
  const seen = [];
  win.plopp.on('change', (e) => seen.push(e));
  win.localStorage.setItem('p', 'mine');
  win.es.emit('snapshot', { rev: 9, seq: 0, data: { seed: 'new', q: '1' } });
  assert.deepEqual(Object.fromEntries(Object.keys(win.localStorage).map((k) => [k, win.localStorage[k]])), { seed: 'new', p: 'mine', q: '1' });
  assert.deepEqual(seen, [{ keys: ['gone', 'seed', 'q'], source: 'host' }]);
});

test('a snapshot confirms our writes it contains, so a newer write by another frame wins', async () => {
  const { win, calls } = boot();
  const seen = [];
  win.plopp.on('change', (e) => seen.push(e));
  win.localStorage.setItem('k', 'A');
  await tick();
  win.es.emit('snapshot', { rev: 7, seq: 1, data: { k: 'B', seed: 'from-snapshot' } });
  assert.equal(win.localStorage.getItem('k'), 'B');
  assert.deepEqual(seen, [{ keys: ['k'], source: 'host' }]);
  calls[0].resolve(res());
  await tick();
  assert.equal(win.localStorage.getItem('k'), 'B');
  assert.equal(calls.length, 1);
});

// The request and the event stream are two connections: the answer to a write can come before an older event.
test('a snapshot from before our write does not take back the confirmed value', async () => {
  const { win, calls } = boot();
  win.localStorage.setItem('k', 'mine');
  await tick();
  calls[0].resolve(res());
  await tick();
  win.es.emit('snapshot', { rev: 4, seq: 0, data: { seed: 'from-snapshot' } });
  assert.equal(win.localStorage.getItem('k'), 'mine');
  win.es.emit('change', { rev: 5, client: CLIENT, seq: 1, source: 'tab', ops: [{ key: 'k', value: 'mine' }] });
  win.es.emit('change', { rev: 6, client: 'other', seq: 1, source: 'tab', ops: [{ key: 'k', value: 'theirs' }] });
  assert.equal(win.localStorage.getItem('k'), 'theirs', 'a later write by another client wins');
});

test("another client's older write does not take back our confirmed value", async () => {
  const { win, calls } = boot();
  win.localStorage.setItem('k', 'mine');
  await tick();
  calls[0].resolve(res());
  await tick();
  win.es.emit('change', { rev: 4, client: 'other', seq: 1, source: 'tab', ops: [{ key: 'k', value: 'older' }] });
  assert.equal(win.localStorage.getItem('k'), 'mine');
});

test('changes to the key of a refused write arrive again', async (t) => {
  t.mock.method(console, 'error', () => {});
  const { win, calls } = boot();
  win.localStorage.setItem('k', 'mine');
  await tick();
  calls[0].resolve(res(413, 'too large'));
  await tick();
  win.es.emit('change', { rev: 4, client: 'other', seq: 1, source: 'tab', ops: [{ key: 'k', value: 'theirs' }] });
  assert.equal(win.localStorage.getItem('k'), 'theirs');
});

// A browser can send the last write of a page after it asked for the next page (WebKit on iOS: 0.4 s later).
const session = () => {
  const m = new Map();
  return { getItem: (k) => m.get(k) ?? null, setItem: (k, v) => m.set(k, String(v)), removeItem: (k) => m.delete(k), size: () => m.size };
};

test('the next page starts with the writes that the last page could not confirm', async () => {
  const s = session();
  const first = boot({ session: s });
  first.win.localStorage.setItem('a', '1');
  first.win.localStorage.removeItem('seed');
  first.fire('pagehide');
  const next = boot({ session: s });
  assert.equal(s.size(), 0, 'used once');
  assert.equal(next.win.localStorage.getItem('a'), '1');
  assert.equal(next.win.localStorage.getItem('seed'), null);
  next.win.localStorage.setItem('a', '2');
  await tick();
  // The same client and numbers: the host applies a write that arrives twice, or late, only once and in order.
  assert.deepEqual(next.calls[0].body, {
    client: CLIENT,
    source: 'tab',
    ops: [{ seq: 1, key: 'a', value: '1' }, { seq: 2, key: 'seed', value: null }, { seq: 3, key: 'a', value: '2' }],
  });
  // Its data can be older than those writes, so it asks for a snapshot; that one decides.
  assert.match(next.win.es.url, /since=9007199254740991&/);
  next.win.es.emit('snapshot', { rev: 8, seq: 3, data: { a: 'theirs' } });
  assert.equal(next.win.localStorage.getItem('a'), 'theirs');
});

test('writes are handed on only to the same app, soon after, and never from a page the browser keeps', (t) => {
  const s = session();
  const leave = (ev) => {
    const { win, fire } = boot({ session: s });
    win.localStorage.setItem('a', '1');
    fire('pagehide', ev);
  };
  leave();
  assert.equal(boot({ session: s, id: 'com.x.other' }).win.localStorage.getItem('a'), null, 'another app on the same port');
  leave();
  t.mock.timers.enable({ apis: ['Date'], now: Date.now() + 61_000 });
  assert.equal(boot({ session: s }).win.localStorage.getItem('a'), null, 'too old');
  t.mock.timers.reset();
  leave({ persisted: true });
  assert.equal(s.size(), 0, 'that page comes back as the same client');
});

test('a page whose session storage is full or not allowed still sends its writes', () => {
  const full = { getItem: () => { throw new Error('no'); }, setItem: () => { throw new Error('full'); }, removeItem: () => {} };
  const { win, calls, fire } = boot({ session: full });
  win.localStorage.setItem('a', '1');
  fire('pagehide');
  assert.equal(calls[0].init.keepalive, true);
});

test('the event stream asks for changes after the boot revision', () => {
  const { win } = boot({ rev: 3 });
  assert.equal(win.es.url, `/__plopp/events?token=tok&since=3&client=${CLIENT}`);
});

test('plopp.on returns an unsubscribe function and knows only "change"', () => {
  const { win } = boot();
  let n = 0;
  const off = win.plopp.on('change', () => n++);
  win.es.emit('change', { rev: 4, client: 'other', source: 'tab', ops: [{ key: 'a', value: '1' }] });
  off();
  win.es.emit('change', { rev: 5, client: 'other', source: 'tab', ops: [{ key: 'a', value: '2' }] });
  assert.equal(n, 1);
  assert.throws(() => win.plopp.on('open', () => {}), TypeError);
});

test('plopp.files builds requests and decodes answers', async () => {
  const { win, calls } = boot();
  const f = win.plopp.files;
  let p = f.list('notes/a b');
  assert.equal(calls[0].url, '/__plopp/files/list?path=notes%2Fa%20b');
  assert.equal(calls[0].init.method, 'GET');
  assert.equal(calls[0].init.headers['x-plopp-token'], 'tok');
  calls[0].resolve(res(200, '[{"name":"x","dir":false,"size":1,"modified":"2026-10-10T00:00:00Z"}]'));
  assert.equal((await p)[0].name, 'x');
  p = f.read('a.json', 'json');
  calls[1].resolve(res(200, '{"n":1}'));
  assert.deepEqual(await p, { n: 1 });
  p = f.read('a.bin', 'bytes');
  calls[2].resolve(res(200, 'hi'));
  assert.deepEqual(await p, new Uint8Array([104, 105]));
  p = f.write('o.json', { a: 1 });
  assert.equal(calls[3].init.method, 'PUT');
  assert.equal(calls[3].body, '{"a":1}');
  calls[3].resolve(res());
  await p;
  p = f.write('b.bin', new Uint8Array([1, 2]));
  assert.ok(calls[4].body instanceof Uint8Array);
  calls[4].resolve(res());
  await p;
  p = f.remove('o.json');
  assert.equal(calls[5].url, '/__plopp/files/remove?path=o.json');
  assert.equal(calls[5].init.method, 'POST');
  calls[5].resolve(res());
  await p;
  p = f.pick('exports');
  assert.equal(calls[6].url, '/__plopp/files/pick?folder=exports');
  calls[6].resolve(res(200, '{"granted":true,"name":"Exports"}'));
  assert.deepEqual(await p, { granted: true, name: 'Exports' });
  p = f.read('../x');
  calls[7].resolve(res(403, '"../x" is outside the app\'s folders'));
  await assert.rejects(p, /plopp\.files\.read: "\.\.\/x" is outside/);
});

test('plopp.files.write sends a File, a Blob and an ArrayBuffer as they are, also from another frame', async () => {
  const { win, calls } = boot();
  const other = runInNewContext('new Uint8Array([1, 2]).buffer');
  const data = [new File(['ab'], 'a.png', { type: 'image/png' }), new Blob(['ab']), new Uint8Array([1, 2]).buffer, other, new DataView(new ArrayBuffer(2))];
  for (const d of data) win.plopp.files.write('a', d);
  win.plopp.files.write('a', { size: 1, byteLength: 1 });
  await tick();
  data.forEach((d, i) => assert.equal(calls[i].body, d));
  assert.equal(calls[5].body, '{"size":1,"byteLength":1}', 'any other object is JSON');
});

test('plopp.files.write refuses a file over 32 MB and names it; one of 32 MB is sent', async () => {
  const { win, calls } = boot();
  const MB = 1024 * 1024;
  const tooLarge = { message: 'plopp.files.write: "photos/a.jpg" is too large to save (over 32 MB)' };
  await assert.rejects(win.plopp.files.write('photos/a.jpg', new Uint8Array(32 * MB + 1)), tooLarge);
  await assert.rejects(win.plopp.files.write('photos/a.jpg', 'x'.repeat(32 * MB + 1)), tooLarge);
  await assert.rejects(win.plopp.files.write('photos/a.jpg', 'é'.repeat(17 * MB)), tooLarge, '34 MB as UTF-8');
  for (const d of [new File([new Uint8Array(32 * MB + 1)], 'a.jpg'), new Blob([new Uint8Array(32 * MB + 1)]), new ArrayBuffer(32 * MB + 1)]) {
    await assert.rejects(win.plopp.files.write('photos/a.jpg', d), tooLarge);
  }
  assert.equal(calls.length, 0, 'nothing is sent');
  win.plopp.files.write('photos/a.jpg', new Uint8Array(32 * MB));
  win.plopp.files.write('a.txt', 'é'.repeat(16 * MB));
  win.plopp.files.write('empty', undefined);
  await tick();
  assert.deepEqual(calls.map((c) => c.url), ['/__plopp/files/write?path=photos%2Fa.jpg', '/__plopp/files/write?path=a.txt', '/__plopp/files/write?path=empty']);
});

test('later SDK parts are no-op stubs, so apps written for them do not crash', () => {
  const { win } = boot();
  let called = false;
  const off = win.plopp.actions.handle('add', () => {
    called = true;
  });
  assert.equal(typeof off, 'function');
  assert.equal(off(), undefined);
  assert.equal(called, false);
  assert.equal(win.plopp.widget, null);
  assert.ok(Object.isFrozen(win.plopp.actions));
});

test('plopp.app is frozen and the boot data is removed from window', () => {
  const { win } = boot();
  assert.deepEqual({ ...win.plopp.app }, { id: 'com.x.todo', name: 'Todo', version: '1.0', host: 'This Mac', mode: 'app' });
  assert.ok(Object.isFrozen(win.plopp.app) && Object.isFrozen(win.plopp));
  assert.equal(win.__PLOPP__, undefined);
});

// A fake document with frame elements, enough for the part of the shim that hands the store to child frames.
function dom() {
  const d = { observers: [] };
  d.HTMLIFrameElement = class {
    constructor(child) {
      this.child = child;
      this.nodeType = 1;
    }
    matches() {
      return true;
    }
    querySelectorAll() {
      return [];
    }
    addEventListener(type, fn) {
      this[`on${type}`] = fn;
    }
    get contentWindow() {
      return this.child;
    }
  };
  d.MutationObserver = class {
    constructor(fn) {
      d.observers.push(fn);
    }
    observe() {}
  };
  d.listeners = {};
  d.document = {
    documentElement: { nodeType: 1, matches: () => false, querySelectorAll: () => [] },
    baseURI: 'http://127.0.0.1:4000/sub/page.html',
    addEventListener: (type, fn) => {
      d.listeners[type] = fn;
    },
  };
  return d;
}
// A window on another origin: every access throws, as in a browser.
const foreign = () => new Proxy({}, { get: () => { throw new Error('SecurityError'); }, defineProperty: () => { throw new Error('SecurityError'); } });

test('a bundle page in a frame of the app uses the store of the frame above it', () => {
  const top = boot();
  const child = boot({ above: top.win, snapshot: { seed: 'stale copy' } });
  assert.equal(child.win.localStorage, top.win.localStorage);
  assert.equal(child.win.plopp, top.win.plopp);
  assert.equal(child.win.__PLOPP__, undefined);
  assert.equal(child.win.es, undefined, 'no second event stream');
  child.win.localStorage.setItem('from-child', '1');
  assert.equal(top.win.localStorage.getItem('from-child'), '1');
  assert.equal(child.win.localStorage.getItem('seed'), 'from-snapshot');
});

test('the top frame of an app makes its own store when the frame above is on another origin', () => {
  const { win } = boot({ above: foreign() });
  assert.equal(win.localStorage.getItem('seed'), 'from-snapshot');
  assert.ok(win.es, 'it opens the event stream');
});

test('frames the app makes itself get the store when added, when read and when loaded', () => {
  const d = dom();
  const { win } = boot({ dom: d });
  // added to the document
  const added = new d.HTMLIFrameElement({});
  d.observers[0]([{ addedNodes: [added, { nodeType: 3 }] }]);
  assert.equal(added.child.localStorage, win.localStorage);
  assert.equal(added.child.plopp, win.plopp);
  // read through contentWindow before the observer ran
  const fresh = new d.HTMLIFrameElement({});
  assert.equal(fresh.contentWindow.localStorage, win.localStorage);
  // the frame loaded another page of the same origin: a new window object
  added.child = {};
  added.onload();
  assert.equal(added.child.localStorage, win.localStorage);
  // a frame on another origin is left alone, without an error
  const other = new d.HTMLIFrameElement(foreign());
  d.observers[0]([{ addedNodes: [other] }]);
  assert.ok(other.contentWindow);
});

test('frames inside a frame the app made get the store too', () => {
  const d = dom();
  const { win } = boot({ dom: d });
  const inner = dom();
  const child = new d.HTMLIFrameElement({ ...inner });
  d.observers[0]([{ addedNodes: [child] }]);
  const grandchild = new inner.HTMLIFrameElement({});
  inner.observers[0]([{ addedNodes: [grandchild] }]);
  assert.equal(grandchild.child.localStorage, win.localStorage);
});

// A click on a link element with this `href` attribute; `prevented` tells if the shim stopped the browser from following it.
function click(d, href, type = 'click', button = type === 'auxclick' ? 1 : 0) {
  const ev = { type, button, defaultPrevented: false, prevented: false, target: { closest: (sel) => (sel.includes('a[href]') && href !== null ? { getAttribute: () => href } : null) } };
  ev.preventDefault = () => {
    ev.prevented = true;
  };
  d.listeners[type](ev);
  return ev.prevented;
}
const openCalls = (calls) => calls.filter((c) => c.url === '/__plopp/open');

test('a click on a link to another website is stopped and sent to the host with the token', () => {
  const d = dom();
  const { calls } = boot({ dom: d });
  assert.equal(click(d, 'https://example.com/docs?a=1#b'), true);
  assert.equal(click(d, 'mailto:a@example.com'), true);
  assert.equal(click(d, '//example.com/x'), true, 'a link without a scheme takes the scheme of the page');
  assert.equal(click(d, 'http://127.0.0.1:4001/'), true, 'another app is another origin');
  assert.equal(click(d, 'https://example.com/middle', 'auxclick'), true);
  const sent = openCalls(calls);
  assert.deepEqual(sent.map((c) => c.body.url), ['https://example.com/docs?a=1#b', 'mailto:a@example.com', 'http://example.com/x', 'http://127.0.0.1:4001/', 'https://example.com/middle']);
  for (const c of sent) {
    assert.equal(c.init.method, 'POST');
    assert.equal(c.init.headers['x-plopp-token'], 'tok');
  }
});

test('links inside the app and links that run in the page are left alone', () => {
  const d = dom();
  const { calls } = boot({ dom: d });
  for (const href of ['other.html', '/index.html', '#top', '?page=2', 'http://127.0.0.1:4000/x', 'javascript:void(0)', 'blob:http://127.0.0.1:4000/1', 'data:text/plain,hi', 'about:blank', '']) {
    assert.equal(click(d, href), false, href);
  }
  assert.equal(click(d, null), false, 'a click that is not on a link');
  assert.equal(openCalls(calls).length, 0);
});

test('only the middle button opens a link on auxclick; a right click does not', () => {
  const d = dom();
  const { calls } = boot({ dom: d });
  assert.equal(click(d, 'https://example.com/right', 'auxclick', 2), false);
  assert.equal(openCalls(calls).length, 0);
  assert.equal(click(d, 'https://example.com/middle', 'auxclick', 1), true);
  assert.deepEqual(openCalls(calls).map((c) => c.body.url), ['https://example.com/middle']);
});

test('links with other schemes are stopped and nothing is sent', () => {
  const d = dom();
  const { calls } = boot({ dom: d });
  for (const href of ['file:///etc/passwd', 'tel:+491234', 'ftp://example.com/x', 'x-apple.systempreferences:x', 'plopp://open/x', 'ssh://host']) {
    assert.equal(click(d, href), true, href);
  }
  assert.equal(openCalls(calls).length, 0);
});

test('a click the app handled itself is not sent', () => {
  const d = dom();
  const { calls } = boot({ dom: d });
  const ev = { defaultPrevented: true, preventDefault() {}, target: { closest: () => ({ getAttribute: () => 'https://example.com/' }) } };
  d.listeners.click(ev);
  assert.equal(openCalls(calls).length, 0);
});

test('window.open with a link to another website goes to the host; inside the app it works as before', () => {
  const d = dom();
  const opened = [];
  d.open = function (...args) {
    opened.push(args);
    return 'a window';
  };
  const { win, calls } = boot({ dom: d });
  assert.equal(win.open('https://example.com/', '_blank'), null);
  assert.equal(win.open('file:///etc/passwd'), null);
  assert.equal(win.open('page2.html', 'help'), 'a window');
  assert.equal(win.open(), 'a window');
  assert.deepEqual(opened, [['page2.html', 'help'], [undefined]]);
  assert.deepEqual(openCalls(calls).map((c) => c.body.url), ['https://example.com/']);
});

test('frames the app made send their outside links to the host too', () => {
  const d = dom();
  const { calls } = boot({ dom: d });
  const inner = dom();
  d.observers[0]([{ addedNodes: [new d.HTMLIFrameElement({ ...inner })] }]);
  assert.equal(click(inner, 'https://example.com/from-a-frame'), true);
  assert.deepEqual(openCalls(calls).map((c) => c.body.url), ['https://example.com/from-a-frame']);
});

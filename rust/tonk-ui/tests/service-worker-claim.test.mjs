import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import vm from "node:vm";

const HERE = dirname(fileURLToPath(import.meta.url));
const SERVICE_WORKER = join(HERE, "..", "assets", "service_worker.js");
const INDEX = join(HERE, "..", "index.html");

function eventTarget(initial = {}) {
  const listeners = new Map();
  return Object.assign(initial, {
    addEventListener(type, listener) {
      const registered = listeners.get(type) ?? new Set();
      registered.add(listener);
      listeners.set(type, registered);
    },
    removeEventListener(type, listener) {
      listeners.get(type)?.delete(listener);
    },
    dispatch(type, event = {}) {
      return Promise.all(
        [...(listeners.get(type) ?? [])].map((listener) => listener(event)),
      );
    },
  });
}

class FakeCacheStorage {
  constructor() {
    this.markerReads = 0;
  }
  async open() {
    return {
      async add() {},
      async match() {},
      async put() {},
      async keys() { return []; },
      async delete() { return false; },
    };
  }
  async keys() { return []; }
  async match(request) {
    const raw = typeof request === "string" ? request : request?.url;
    if (raw?.includes(".tonk-generation-")) this.markerReads += 1;
  }
  async delete() { return false; }
}

function loadServiceWorker({
  executingRole = "active",
  waitingAtStartup = false,
  retirementFailures = 0,
  holdTimers = false,
} = {}) {
  const timers = new Map();
  let nextTimer = 0;
  let claims = 0;
  let activationRequests = 0;
  let retirementAttempts = 0;
  let retirements = 0;
  let dataFetches = 0;
  const logs = [];
  const successorMessages = [];
  const executingWorker = {};
  const activeWorker = executingRole === "active" ? executingWorker : {};
  const waitingWorker = executingRole === "waiting"
    ? executingWorker
    : { postMessage(message) { successorMessages.push(message); } };
  const registration = eventTarget({
    active: activeWorker,
    installing: null,
    waiting: waitingAtStartup ? waitingWorker : null,
  });
  const scope = eventTarget({
    location: {
      href: "https://tonk.test/service_worker.js",
      origin: "https://tonk.test",
    },
    registration,
    serviceWorker: executingWorker,
    navigator: { onLine: true },
    async skipWaiting() { activationRequests += 1; },
    clients: {
      async claim() { claims += 1; },
      async matchAll() { return []; },
    },
  });
  const source = readFileSync(SERVICE_WORKER, "utf8").replace(
    /^import init, \* as glue from "\.\/worker\.js";$/m,
    "const init = async () => {}; const glue = { activate: async () => ({ onactivate: async () => {}, onupdatefound: async () => recordRetirement(), onfetch: async () => recordDataFetch() }) };",
  );
  const cacheStorage = new FakeCacheStorage();
  const quietConsole = {
    log(...args) { logs.push(args.join(" ")); },
    warn(...args) { logs.push(args.join(" ")); },
    error(...args) { logs.push(args.join(" ")); },
  };
  vm.runInNewContext(
    source,
    {
      self: scope,
      caches: cacheStorage,
      fetch: async (input) => {
        const raw = typeof input === "string" ? input : input.url;
        if (new URL(raw, "https://tonk.test").pathname === "/worker_bg.wasm") {
          return new Response(new Uint8Array([0]));
        }
        return new Response("", { status: 404 });
      },
      console: quietConsole,
      navigator: scope.navigator,
      Response,
      Request,
      AbortController,
      URL,
      Date,
      setTimeout: holdTimers ? callback => {
        const id = ++nextTimer;
        timers.set(id, callback);
        return id;
      } : setTimeout,
      clearTimeout: holdTimers ? id => timers.delete(id) : clearTimeout,
      recordRetirement() {
        retirementAttempts += 1;
        if (retirementAttempts <= retirementFailures) throw new Error("release failed");
        retirements += 1;
      },
      recordDataFetch() {
        dataFetches += 1;
        return new Response(retirements > 0 ? "after-release" : "before-release");
      },
    },
    { filename: SERVICE_WORKER },
  );
  return {
    scope,
    claims: () => claims,
    activationRequests: () => activationRequests,
    retirementAttempts: () => retirementAttempts,
    timers,
    retirements: () => retirements,
    dataFetches: () => dataFetches,
    successorMessages,
    markerReads: () => cacheStorage.markerReads,
    logs,
  };
}

/// Whether every promise settles before `ms` elapses. An outgoing worker's
/// pending `waitUntil` is exactly what holds a `skipWaiting` successor out of
/// activation, so a lifetime that outlasts this window is the regression.
async function settlesWithin(promises, ms) {
  let timer;
  const held = new Promise((resolve) => {
    timer = setTimeout(() => resolve(false), ms);
  });
  const settled = Promise.allSettled(promises).then(() => true);
  try {
    return await Promise.race([settled, held]);
  } finally {
    clearTimeout(timer);
  }
}

function activationBlock() {
  const html = readFileSync(INDEX, "utf8");
  const blocks = [...html.matchAll(/<script type="module">([\s\S]*?)<\/script>/g)]
    .map((match) => match[1])
    .filter((block) => block.includes("const serviceWorkerActivation"));
  assert.equal(blocks.length, 1);
  return blocks[0];
}

function evictionRecoveryBlock() {
  const source = readFileSync(SERVICE_WORKER, "utf8");
  const match = source.match(
    /function evictionRecoveryResponse\(\)[\s\S]*?<script>\n([\s\S]*?)\n<\/script>/,
  );
  assert.ok(match, "the worker must author one executable eviction recovery script");
  return match[1];
}

async function evictionRecoveryHarness({ mode, guarded = false } = {}) {
  const storage = new Map();
  if (guarded) storage.set("tonk:sw-eviction-reload", "1");
  const timers = new Map();
  let nextTimer = 1;
  let reloads = 0;
  let reloadedBeforeReplacement = false;
  let updates = 0;
  const retry = eventTarget({ hidden: true });
  const status = { textContent: "" };
  const incumbent = {};
  const successor = {};
  let serviceWorkers;
  const candidate = eventTarget({ state: "installing" });
  const registration = eventTarget({
    active: incumbent,
    installing: null,
    waiting: null,
    async update() {
      updates += 1;
      if (mode === "rejected") throw new TypeError("offline");
      if (mode === "success") {
        registration.installing = candidate;
        await registration.dispatch("updatefound");
        registration.installing = null;
        registration.active = successor;
        candidate.state = "activated";
        serviceWorkers.controller = successor;
        await serviceWorkers.dispatch("controllerchange");
        return;
      }
      if (mode === "redundant") {
        registration.installing = candidate;
        await registration.dispatch("updatefound");
        candidate.state = "redundant";
        await candidate.dispatch("statechange");
        return;
      }
      if (mode === "timeout") {
        registration.installing = candidate;
        await registration.dispatch("updatefound");
      }
    },
  });
  serviceWorkers = eventTarget({
    controller: incumbent,
    async getRegistration() {
      return mode === "unavailable" ? null : registration;
    },
  });
  vm.runInNewContext(
    evictionRecoveryBlock(),
    {
      navigator: { serviceWorker: serviceWorkers },
      document: {
        getElementById(id) { return id === "retry" ? retry : status; },
      },
      sessionStorage: {
        getItem(key) { return storage.get(key) ?? null; },
        setItem(key, value) { storage.set(key, String(value)); },
        removeItem(key) { storage.delete(key); },
      },
      location: {
        reload() {
          reloads += 1;
          reloadedBeforeReplacement ||= serviceWorkers.controller !== successor;
        },
      },
      setTimeout(callback) {
        const id = nextTimer++;
        timers.set(id, callback);
        return id;
      },
      clearTimeout(id) { timers.delete(id); },
    },
    { filename: SERVICE_WORKER },
  );
  await new Promise(setImmediate);
  return {
    retry,
    status,
    storage,
    serviceWorkers,
    registration,
    successor,
    timerIds: () => [...timers.keys()],
    reloads: () => reloads,
    reloadedBeforeReplacement: () => reloadedBeforeReplacement,
    updates: () => updates,
    fireTimeouts() {
      const callbacks = [...timers.values()];
      timers.clear();
      callbacks.forEach((callback) => callback());
    },
  };
}

class FakeBroadcastChannel {
  addEventListener() {}
  close() {}
}

function pageHarness({
  mode,
  alignmentReload = false,
  updateFails = false,
  updatePending = false,
  pageBuild,
  successorPageBuild,
  healthFails = false,
  registerHangs = false,
} = {}) {
  const messages = [];
  const fetched = [];
  const remounts = [];
  const sitesParent = {
    removeChild(site) { remounts.push(`remove:${site.id}`); },
    insertBefore(site) { remounts.push(`insert:${site.id}`); },
  };
  const sites = [{ id: "site", parentNode: sitesParent, nextSibling: null }];
  const storage = new Map();
  if (alignmentReload) storage.set("tonk:sw-upgrade-reload", "1");
  let reloads = 0;
  let updates = 0;
  let resolveUpdate;
  let resolveReady;
  const incumbent = mode === "cold" ? null : eventTarget({
    state: "activated",
    postMessage(message) { messages.push(message); },
  });
  let serviceWorkers;
  const incoming = eventTarget({
    state: mode === "cold" || mode === "warm-update" ? "installing" : "activated",
    postMessage(message) {
      messages.push(message);
      if (message?.type === "claim") {
        serviceWorkers.controller = incoming;
        void serviceWorkers.dispatch("controllerchange");
      }
    },
  });
  const registration = eventTarget({
    active: incumbent,
    installing: mode === "warm-update" || mode === "cold" ? incoming : null,
    waiting: null,
    async update() {
      updates += 1;
      if (updateFails) throw new TypeError("offline");
      if (updatePending) {
        await new Promise((resolve) => { resolveUpdate = resolve; });
      }
    },
  });
  const ready = mode === "cold"
    ? new Promise((resolve) => { resolveReady = resolve; })
    : Promise.resolve(registration);
  serviceWorkers = eventTarget({
    controller: incumbent,
    ready,
    // A register() call joins the registration's job queue, behind an
    // update job an earlier document started; on a stalled network that
    // job never finishes.
    async register() {
      if (registerHangs) await new Promise(() => {});
      return registration;
    },
    async getRegistration() { return mode === "cold" ? undefined : registration; },
  });
  const self = eventTarget({
    tonkBootLife() {},
    async fetch(input) {
      fetched.push(String(input));
      return new Response("ok");
    },
  });
  const frames = [];
  // The page's repeated activation request and its hold deadline, driven by
  // the test.
  const repeats = new Map();
  const deadlines = new Map();
  let nextRepeat = 0;
  const document = eventTarget({
    visibilityState: "visible",
    querySelector(selector) {
      if (selector === 'meta[name="tonk-page-build"]') {
        return pageBuild ? { content: pageBuild } : null;
      }
      return { textContent: "", setAttribute() {} };
    },
    querySelectorAll(selector) {
      return selector === "tonk-site" ? sites : [];
    },
    createElement(tag) {
      const frame = eventTarget({ tag, attributes: {}, removed: false });
      frame.setAttribute = (name, value) => { frame.attributes[name] = value; };
      frame.remove = () => { frame.removed = true; };
      return frame;
    },
    documentElement: { append(frame) { frames.push(frame); } },
  });
  const fetch = async (url) => {
    assert.equal(url, "/api/health");
    if (healthFails) throw new TypeError("worker unreachable");
    return new Response(JSON.stringify({ page: successorPageBuild ?? "0".repeat(16) }));
  };
  vm.runInNewContext(
    activationBlock(),
    {
      self,
      window: self,
      document,
      fetch,
      Response,
      navigator: { serviceWorker: serviceWorkers },
      BroadcastChannel: FakeBroadcastChannel,
      sessionStorage: {
        getItem(key) { return storage.get(key) ?? null; },
        setItem(key, value) { storage.set(key, String(value)); },
        removeItem(key) { storage.delete(key); },
      },
      location: {
        href: "https://tonk.test/",
        origin: "https://tonk.test",
        reload() { reloads += 1; },
      },
      URL,
      Request,
      Response,
      console: { log() {}, warn() {}, error() {} },
      Event,
      Number,
      Promise,
      setTimeout(callback, delay) {
        const timers = delay === 1_000 ? repeats : delay === 10_000 ? deadlines : null;
        if (!timers) return setTimeout(callback, delay);
        nextRepeat += 1;
        timers.set(`timer-${nextRepeat}`, callback);
        return `timer-${nextRepeat}`;
      },
      clearTimeout(id) {
        if (repeats.delete(id) || deadlines.delete(id)) return;
        clearTimeout(id);
      },
    },
    { filename: INDEX },
  );
  return {
    incoming,
    registration,
    serviceWorkers,
    storage,
    messages,
    fetched,
    frames,
    tickRepeats: () => {
      const due = [...repeats.entries()];
      repeats.clear();
      for (const [, callback] of due) callback();
    },
    expireHold: () => {
      const due = [...deadlines.entries()];
      deadlines.clear();
      for (const [, callback] of due) callback();
    },
    fetch: (...args) => self.fetch(...args),
    remounts,
    reloads: () => reloads,
    updates: () => updates,
    releaseUpdate: () => resolveUpdate?.(),
    activateColdWorker() {
      registration.installing = null;
      registration.active = incoming;
      incoming.state = "activated";
      resolveReady(registration);
    },
    async activateWarmWorker() {
      registration.installing = null;
      registration.active = incoming;
      incoming.state = "activated";
      serviceWorkers.controller = incoming;
      await serviceWorkers.dispatch("controllerchange");
      await incoming.dispatch("statechange");
    },
    ready: () => self.serviceWorkerActivates(),
  };
}

function multiPageReplacementHarness() {
  const incumbent = eventTarget({ state: "activated", postMessage() {} });
  const incoming = eventTarget({ state: "installing", postMessage() {} });
  const registration = eventTarget({
    active: incumbent,
    installing: incoming,
    waiting: null,
    async update() {},
  });
  const serviceWorkers = eventTarget({
    controller: incumbent,
    ready: Promise.resolve(registration),
    async register() { return registration; },
    async getRegistration() { return registration; },
  });
  const pages = Array.from({ length: 2 }, () => {
    const storage = new Map();
    let reloads = 0;
    const self = eventTarget({ tonkBootLife() {} });
    vm.runInNewContext(
      activationBlock(),
      {
        self,
        window: self,
        document: eventTarget({
          visibilityState: "visible",
          querySelector() { return { textContent: "", setAttribute() {} }; },
        }),
        navigator: { serviceWorker: serviceWorkers },
        BroadcastChannel: FakeBroadcastChannel,
        sessionStorage: {
          getItem(key) { return storage.get(key) ?? null; },
          setItem(key, value) { storage.set(key, String(value)); },
          removeItem(key) { storage.delete(key); },
        },
        location: { reload() { reloads += 1; } },
        console: { log() {}, warn() {}, error() {} },
        Event,
        Number,
        Promise,
        setTimeout,
        clearTimeout,
      },
      { filename: INDEX },
    );
    return { reloads: () => reloads, storage };
  });
  return {
    pages,
    async activateSuccessor() {
      registration.installing = null;
      registration.active = incoming;
      incoming.state = "activated";
      serviceWorkers.controller = incoming;
      await serviceWorkers.dispatch("controllerchange");
      await incoming.dispatch("statechange");
      await new Promise(setImmediate);
    },
  };
}

test("the activate handler does not call clients.claim", async () => {
  const { scope, claims } = loadServiceWorker();
  // This harness executes the authored activate handler; it does not simulate
  // the browser's controller-replacement algorithm for already-controlled clients.
  scope.onactivate({});
  await new Promise(setImmediate);
  assert.equal(claims(), 0);
});

test("a failed successor install leaves the incumbent operational", async () => {
  const { scope, retirements } = loadServiceWorker();
  const candidate = eventTarget({ state: "installing" });
  scope.registration.installing = candidate;
  await scope.registration.dispatch("updatefound");
  candidate.state = "redundant";
  await candidate.dispatch("statechange");
  assert.equal(retirements(), 0);
});

test("an installed successor retires the incumbent exactly once", async () => {
  const { scope, retirements } = loadServiceWorker();
  const candidate = eventTarget({ state: "installing" });
  scope.registration.installing = candidate;
  await scope.registration.dispatch("updatefound");
  candidate.state = "installed";
  scope.registration.waiting = candidate;
  await candidate.dispatch("statechange");
  await candidate.dispatch("statechange");
  assert.equal(retirements(), 1);
});

test("an update-aware page can wake the incumbent to retire for a waiting successor", async () => {
  const result = loadServiceWorker();
  result.scope.registration.waiting = {};
  const pending = [];
  result.scope.onmessage({
    data: { type: "retire-if-superseded" },
    waitUntil(promise) { pending.push(promise); },
  });
  await Promise.all(pending);
  assert.equal(result.retirements(), 1);
});

test("retirement releases scheduled offline work and prevents rearming it", async () => {
  const result = loadServiceWorker({ holdTimers: true });
  const lifetimes = [];
  const ready = {
    data: { type: "content-ready" },
    waitUntil(promise) { lifetimes.push(promise); },
  };
  result.scope.onmessage(ready);
  assert.equal(result.timers.size, 1);
  let settled = false;
  lifetimes[0].then(() => { settled = true; });
  result.scope.registration.waiting = {};
  const retirement = [];
  result.scope.onmessage({
    data: { type: "retire-if-superseded" },
    waitUntil(promise) { retirement.push(promise); },
  });
  await Promise.all(retirement);
  await new Promise(setImmediate);
  assert.equal(result.timers.size, 0, "retirement must cancel the idle timer");
  assert.equal(settled, true, "the outgoing event lifetime must settle");
  result.scope.onmessage(ready);
  assert.equal(result.timers.size, 0, "late content-ready must not rearm a retired worker");
  assert.equal(lifetimes.length, 1, "late content-ready must not extend retirement");
});

test("only an installed successor repeats the activation request", async () => {
  const result = loadServiceWorker();
  const pending = [];
  const request = () => result.scope.onmessage({
    data: { type: "activate-if-installed" },
    waitUntil(promise) { pending.push(promise); },
  });
  request();
  assert.equal(result.activationRequests(), 0);
  result.scope.registration.waiting = {};
  request();
  assert.equal(result.activationRequests(), 0);
  result.scope.registration.active = {};
  result.scope.registration.waiting = result.scope.serviceWorker;
  request();
  await Promise.all(pending);
  assert.equal(result.activationRequests(), 1);
});

test("a failed stream release is retried on the next incumbent fetch", async () => {
  const result = loadServiceWorker({ retirementFailures: 1 });
  const candidate = eventTarget({ state: "installing" });
  result.scope.registration.installing = candidate;
  await result.scope.registration.dispatch("updatefound");
  candidate.state = "installed";
  result.scope.registration.waiting = candidate;
  await candidate.dispatch("statechange");
  assert.equal(result.retirementAttempts(), 1);
  assert.equal(result.retirements(), 0);

  const pending = [];
  let response;
  result.scope.onfetch({
    request: new Request("https://tonk.test/api/repository/profile:tonk/branch/main/query"),
    waitUntil(promise) { pending.push(promise); },
    respondWith(promise) { response = Promise.resolve(promise); },
  });
  assert.equal(await (await response).text(), "after-release");
  await Promise.all(pending);
  assert.equal(result.retirementAttempts(), 2);
  assert.equal(result.retirements(), 1);
  assert.equal(result.dataFetches(), 1);
});

test("a successor's arrival releases the incumbent's deferred offline fill at once", async () => {
  const result = loadServiceWorker();
  const pending = [];
  const waitUntil = (promise) => { pending.push(promise); };
  result.scope.onmessage({ data: { type: "content-ready" }, waitUntil });
  result.scope.onfetch({
    request: {
      method: "GET",
      mode: "navigate",
      url: "https://tonk.test/",
      headers: new Headers(),
    },
    clientId: "",
    resultingClientId: "incumbent-document",
    waitUntil,
    respondWith(promise) { Promise.resolve(promise).catch(() => {}); },
  });
  assert.ok(pending.length > 0, "a navigation defers the offline fill onto its lifetime");

  const candidate = eventTarget({ state: "installing" });
  result.scope.registration.installing = candidate;
  await result.scope.registration.dispatch("updatefound");

  assert.equal(
    await settlesWithin(pending, 1_000),
    true,
    "the outgoing worker must not keep its lifetime extended for its own offline fill",
  );
  assert.equal(result.markerReads(), 0, "a superseded generation must not fill or prune caches");
});

test("an incumbent with a successor on the way schedules no offline fill", async () => {
  for (const slot of ["installing", "waiting"]) {
    const result = loadServiceWorker();
    result.scope.registration[slot] = eventTarget({ state: slot === "waiting" ? "installed" : "installing" });
    const pending = [];
    result.scope.onmessage({
      data: { type: "connectivity" },
      waitUntil(promise) { pending.push(promise); },
    });
    assert.equal(await settlesWithin(pending, 1_000), true, slot);
    assert.equal(result.markerReads(), 0, slot);
  }
});

test("only the restarted active incumbent retires for a waiting successor", async () => {
  const waiting = loadServiceWorker({ executingRole: "waiting", waitingAtStartup: true });
  const active = loadServiceWorker({ executingRole: "active", waitingAtStartup: true });
  await new Promise(setImmediate);
  assert.equal(waiting.retirements(), 0, waiting.logs.join("\n"));
  assert.equal(active.retirements(), 1, active.logs.join("\n"));
});

test("claim takes control and activate messages no longer gate adoption", async () => {
  const result = loadServiceWorker();
  const pending = [];
  result.scope.onmessage({
    data: { type: "claim" },
    waitUntil(promise) { pending.push(promise); },
  });
  result.scope.onmessage({
    data: { type: "activate" },
    waitUntil(promise) { pending.push(promise); },
  });
  await Promise.all(pending);
  assert.equal(result.claims(), 1);
  assert.equal(result.activationRequests(), 0);
});

test("a cold first install waits for activation, then claims", async () => {
  const result = pageHarness({ mode: "cold" });
  await new Promise(setImmediate);
  assert.deepEqual(result.messages, []);
  result.activateColdWorker();
  await result.ready();
  assert.deepEqual(result.messages.map((message) => message.type), ["claim", "connectivity"]);
});

test("a controlled page becomes ready while its update continues in the background", async () => {
  const result = pageHarness({ mode: "warm", updatePending: true });
  let ready = false;
  const readiness = result.ready().then(() => { ready = true; });
  while (result.updates() === 0) await new Promise(setImmediate);
  await new Promise(setImmediate);

  assert.equal(
    ready,
    true,
    "the current coherent page must not wait for update caching",
  );

  result.releaseUpdate();
  await readiness;
});

test("successor activation replaces the controller and causes one guarded reload", async () => {
  const result = pageHarness({ mode: "warm-update" });
  await new Promise(setImmediate);
  await result.activateWarmWorker();
  assert.deepEqual(
    result.messages.map((message) => message.type),
    ["connectivity"],
    "the incumbent page becomes live before its successor finishes",
  );
  assert.equal(result.storage.get("tonk:sw-upgrade-reload"), "1");
  assert.equal(result.reloads(), 1);
});

/// Marks when the page's IO gate opens.
const watchGate = (result) => {
  const gate = { open: false };
  result.ready().then(() => { gate.open = true; });
  return gate;
};

const installSuccessor = async (result) => {
  result.registration.installing = null;
  result.registration.waiting = result.incoming;
  result.incoming.state = "installed";
  await result.incoming.dispatch("statechange");
};

test("a page holds its IO while a successor waits to take over", async () => {
  const result = pageHarness({ mode: "warm-update" });
  await new Promise(setImmediate);
  await installSuccessor(result);

  const gate = watchGate(result);
  for (let turn = 0; turn < 5; turn++) await new Promise(setImmediate);
  assert.equal(gate.open, false, "new IO waits for the successor");

  await result.activateWarmWorker();
  for (let turn = 0; turn < 5; turn++) await new Promise(setImmediate);
  assert.equal(gate.open, true);
});

test("a page holding its IO asks Chrome to activate the successor again", async () => {
  const result = pageHarness({ mode: "warm-update" });
  await new Promise(setImmediate);
  await installSuccessor(result);

  assert.equal(result.frames.length, 1, "one navigation when the hold starts");
  const [frame] = result.frames;
  assert.equal(frame.tag, "iframe");
  assert.equal(frame.src, "/api/health");
  assert.equal(frame.hidden, true);
  await frame.dispatch("load");
  assert.equal(frame.removed, true);

  // A navigation that lands while the incumbent stops restarts it, so the
  // request repeats until the successor takes over.
  result.tickRepeats();
  assert.equal(result.frames.length, 2);

  await result.activateWarmWorker();
  for (let turn = 0; turn < 5; turn++) await new Promise(setImmediate);
  result.tickRepeats();
  assert.equal(result.frames.length, 2, "no navigation after the successor took over");
});

test("a successor that never takes over stops holding the page", async () => {
  const result = pageHarness({ mode: "warm-update" });
  await new Promise(setImmediate);
  await installSuccessor(result);
  const gate = watchGate(result);
  await new Promise(setImmediate);
  assert.equal(gate.open, false);

  result.expireHold();
  const after = watchGate(result);
  for (let turn = 0; turn < 5; turn++) await new Promise(setImmediate);
  assert.equal(after.open, true, "new IO proceeds once the hold expires");
  result.tickRepeats();
  assert.equal(result.frames.length, 1, "no more activation requests after the hold");
});

test("a warm page does not wait behind another document's stuck update check", async () => {
  const result = pageHarness({ mode: "warm", registerHangs: true });
  let ready = false;
  result.ready().then(() => { ready = true; });
  for (let turn = 0; turn < 10; turn++) await new Promise(setImmediate);
  assert.equal(ready, true, "readiness must not queue behind the registration's update job");
});

test("a page without a waiting successor opens its IO at once", async () => {
  const result = pageHarness({ mode: "warm" });
  await result.ready();
  const gate = watchGate(result);
  for (let turn = 0; turn < 3; turn++) await new Promise(setImmediate);
  assert.equal(gate.open, true);
  assert.equal(result.frames.length, 0);
});

test("a successor with the same page build keeps the document and its guests", async () => {
  const page = "a".repeat(16);
  const result = pageHarness({ mode: "warm-update", pageBuild: page, successorPageBuild: page });
  await new Promise(setImmediate);
  await result.activateWarmWorker();
  await result.ready();
  for (let turn = 0; turn < 5; turn++) await new Promise(setImmediate);
  assert.equal(result.reloads(), 0);
  assert.deepEqual(result.remounts, [], "a deploy must not rebuild a running guest");
  assert.equal(result.storage.has("tonk:sw-upgrade-reload"), false);
});

test("a successor with a different page build reloads once", async () => {
  const result = pageHarness({
    mode: "warm-update",
    pageBuild: "a".repeat(16),
    successorPageBuild: "b".repeat(16),
  });
  await new Promise(setImmediate);
  await result.activateWarmWorker();
  for (let turn = 0; turn < 5; turn++) await new Promise(setImmediate);
  assert.equal(result.reloads(), 1);
  assert.deepEqual(result.remounts, []);
  assert.equal(result.storage.get("tonk:sw-upgrade-reload"), "1");
});

test("an unreadable successor page build falls back to one reload", async () => {
  const page = "a".repeat(16);
  const result = pageHarness({
    mode: "warm-update",
    pageBuild: page,
    successorPageBuild: page,
    healthFails: true,
  });
  await new Promise(setImmediate);
  await result.activateWarmWorker();
  for (let turn = 0; turn < 5; turn++) await new Promise(setImmediate);
  assert.equal(result.reloads(), 1);
  assert.deepEqual(result.remounts, []);
});

test("a first-install document adopts a later successor", async () => {
  const page = "a".repeat(16);
  const result = pageHarness({ mode: "cold", pageBuild: page, successorPageBuild: page });
  await new Promise(setImmediate);
  result.activateColdWorker();
  await result.ready();
  assert.deepEqual(result.remounts, [], "first control is not a replacement");

  const successor = eventTarget({ state: "activated", postMessage() {} });
  result.serviceWorkers.controller = successor;
  await result.serviceWorkers.dispatch("controllerchange");
  for (let turn = 0; turn < 5; turn++) await new Promise(setImmediate);
  assert.equal(result.reloads(), 0);
  assert.deepEqual(result.remounts, [], "a deploy must not rebuild a running guest");
});

test("an installed successor asks the incumbent to release its streams", async () => {
  const result = pageHarness({ mode: "warm-update" });
  await new Promise(setImmediate);
  result.registration.installing = null;
  result.registration.waiting = result.incoming;
  result.incoming.state = "installed";
  await result.incoming.dispatch("statechange");
  assert.deepEqual(
    result.messages.map((message) => message.type),
    ["connectivity", "activate-if-installed", "retire-if-superseded"],
  );
});

test("new page requests wait while an installed successor replaces the incumbent", async () => {
  const result = pageHarness({ mode: "warm-update" });
  await result.ready();
  result.registration.installing = null;
  result.registration.waiting = result.incoming;
  result.incoming.state = "installed";
  await result.incoming.dispatch("statechange");
  let resumed = false;
  const request = result.ready().then(() => { resumed = true; });
  await new Promise(setImmediate);
  assert.equal(resumed, false, "new requests must not restart the retiring worker");
  await result.activateWarmWorker();
  await request;
  assert.equal(resumed, true);
});

test("requests held for a successor that never takes over go through when the hold ends", async () => {
  const result = pageHarness({ mode: "warm-update" });
  await result.ready();
  result.registration.installing = null;
  result.registration.waiting = result.incoming;
  result.incoming.state = "installed";
  await result.incoming.dispatch("statechange");
  let resumed = false;
  result.ready().then(() => { resumed = true; });
  await new Promise(setImmediate);
  assert.equal(resumed, false, "the request is held while the successor waits");
  result.expireHold();
  await new Promise(setImmediate);
  assert.equal(resumed, true, "the end of the hold must release the held request");
  await result.activateWarmWorker();
});

test("an installed successor still nudges the incumbent when waiting appears after statechange", async () => {
  const result = pageHarness({ mode: "warm-update" });
  await new Promise(setImmediate);
  result.registration.installing = null;
  result.incoming.state = "installed";
  await result.incoming.dispatch("statechange");
  result.registration.waiting = result.incoming;
  for (let attempt = 0; attempt < 10 &&
      !result.messages.some(message => message.type === "retire-if-superseded"); attempt++) {
    await new Promise(resolve => setTimeout(resolve, 100));
  }
  assert.ok(
    result.messages.some(message => message.type === "retire-if-superseded"),
    "the page must retry after waiting becomes visible",
  );
  await result.activateWarmWorker();
});

test("two update-aware documents each reload once on one controller replacement", async () => {
  const result = multiPageReplacementHarness();
  await new Promise(setImmediate);
  await result.activateSuccessor();
  for (const page of result.pages) {
    assert.equal(page.storage.get("tonk:sw-upgrade-reload"), "1");
    assert.equal(page.reloads(), 1);
  }
});

test("the alignment reload consumes its guard without another update check", async () => {
  const result = pageHarness({ mode: "warm", alignmentReload: true });
  await result.ready();
  assert.equal(result.storage.has("tonk:sw-upgrade-reload"), false);
  assert.equal(result.updates(), 0);
  assert.equal(result.reloads(), 0);
});

test("eviction recovery reloads once only after controller replacement", async () => {
  const result = await evictionRecoveryHarness({ mode: "success" });
  assert.equal(result.updates(), 1);
  assert.equal(result.reloads(), 1);
  assert.equal(result.reloadedBeforeReplacement(), false);
  assert.equal(result.storage.get("tonk:sw-eviction-reload"), "1");
});

test("eviction recovery exposes retry without destructive fallback", async () => {
  for (const mode of ["unchanged", "rejected", "redundant", "unavailable", "timeout"]) {
    const result = await evictionRecoveryHarness({ mode });
    if (mode === "timeout") result.fireTimeouts();
    assert.equal(result.reloads(), 0, mode);
    assert.equal(result.retry.hidden, false, mode);
    assert.match(result.status.textContent, /check your connection and try again/i, mode);
    assert.equal(result.storage.has("tonk:sw-eviction-reload"), false, mode);
  }
});

test("eviction recovery's retry reloads when the successor took over after the failure", async () => {
  const result = await evictionRecoveryHarness({ mode: "timeout" });
  result.fireTimeouts();
  result.registration.installing = null;
  result.registration.active = result.successor;
  result.serviceWorkers.controller = result.successor;
  await result.retry.dispatch("click");
  assert.equal(result.reloads(), 1);
  assert.equal(result.storage.has("tonk:sw-eviction-reload"), false);
});

test("eviction recovery resets its stall timeout while install progress arrives", async () => {
  const result = await evictionRecoveryHarness({ mode: "timeout" });
  const before = result.timerIds();
  assert.equal(before.length, 1);

  await result.serviceWorkers.dispatch("message", {
    data: {
      type: "tonk-install-progress",
      build: "b".repeat(16),
      phase: "verify-worker",
      completed: 1024,
      total: 1024,
    },
  });
  const after = result.timerIds();
  assert.equal(after.length, 1);
  assert.notEqual(after[0], before[0], "install progress must re-arm the stall timeout");
  assert.equal(result.retry.hidden, true);

  result.registration.installing = null;
  result.registration.active = result.successor;
  result.serviceWorkers.controller = result.successor;
  await result.serviceWorkers.dispatch("controllerchange");
  assert.equal(result.reloads(), 1);
  assert.equal(result.reloadedBeforeReplacement(), false);
});

test("eviction recovery consumes a prior reload guard without another update", async () => {
  const result = await evictionRecoveryHarness({ mode: "success", guarded: true });
  assert.equal(result.updates(), 0);
  assert.equal(result.reloads(), 0);
  assert.equal(result.storage.has("tonk:sw-eviction-reload"), false);
  assert.equal(result.retry.hidden, false);
});

test("an offline load-time update check keeps the active worker", async () => {
  const result = pageHarness({ mode: "warm", updateFails: true });
  await result.ready();
  assert.equal(result.updates(), 1);
  assert.equal(result.reloads(), 0);
  assert.deepEqual(result.messages.map((message) => message.type), ["connectivity"]);
});

// Tests for the service worker's update/recovery decisions.
//
// These pin the lifecycle behaviours from the SW audit — the ones whose
// failure mode is "Safari is stuck on an old version and no reload
// helps". They are hard to observe in a live browser (they need two
// builds and a half-finished swap), so they are pinned here instead.
//
// The REAL `assets/service_worker.js` is executed, not a copy: it is
// loaded as a module with a stub `ServiceWorkerGlobalScope` installed
// on `globalThis` first. The `import init from "./worker.js"` at its
// top is redirected to a stub through a tiny loader hook, so no wasm is
// needed. Testing the shipped artifact is the point — a copy would
// drift from what actually runs.
import { test, describe, before, mock } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { dirname, join } from "node:path";

const HERE = dirname(fileURLToPath(import.meta.url));
const SW_PATH = join(HERE, "..", "assets", "service_worker.js");
const CACHE_RS_PATH = join(HERE, "..", "..", "tonk-worker", "src", "cache.rs");
// Ceiling for "the background fill got as far as requesting the shell". Only a
// fill that never starts should reach it, so it is generous enough that a
// contended runner cannot trip it on timing alone.
const FILL_START_TIMEOUT_MS = 30_000;
const source = readFileSync(SW_PATH, "utf8");

/** A minimal Cache/CacheStorage good enough for the decisions here. */
class FakeCache {
  #entries = new Map();
  mutations = [];
  async match(request) {
    const key = typeof request === "string" ? request : request.url;
    return this.#entries.get(key)?.clone() ?? undefined;
  }
  async put(request, response) {
    const key = typeof request === "string" ? request : request.url;
    this.mutations.push({ type: "put", key });
    this.#entries.set(key, response.clone());
  }
  async add(request) {
    const key = typeof request === "string" ? request : request.url;
    this.#entries.set(key, new Response("stub"));
  }
  async keys() {
    return [...this.#entries.keys()].map((url) => ({ url }));
  }
  async delete(request) {
    const key = typeof request === "string" ? request : request.url;
    this.mutations.push({ type: "delete", key });
    return this.#entries.delete(key);
  }
  resetMutations() {
    this.mutations.length = 0;
  }
}

class FakeCacheStorage {
  caches = new Map();
  async open(name) {
    if (!this.caches.has(name)) this.caches.set(name, new FakeCache());
    return this.caches.get(name);
  }
  async keys() {
    return [...this.caches.keys()];
  }
  async match(request, options = {}) {
    const cache = this.caches.get(options.cacheName);
    return cache?.match(request);
  }
  async delete(name) {
    return this.caches.delete(name);
  }
}

/** Evaluate the shipped SW source with the given environment. */
async function loadServiceWorker({ fetchImpl, registration } = {}) {
  const listeners = new Map();
  const scope = {
    location: { href: "https://tonk.test/service_worker.js", origin: "https://tonk.test" },
    registration: registration ?? { active: {}, waiting: null, installing: null, addEventListener() {} },
    serviceWorker: {},
    skipWaiting: async () => {},
    clients: { claim: async () => {}, matchAll: async () => [] },
    addEventListener: (type, fn) => listeners.set(type, fn),
  };

  const caches = new FakeCacheStorage();
  const fetchFn = fetchImpl ?? (async () => new Response("", { status: 404 }));

  // Strip the wasm-glue import; everything under test is below it.
  const body = source.replace(
    /^import init, \* as glue from "\.\/worker\.js";$/m,
    "const init = async () => {}; const glue = { activate: async () => ({}) };",
  );
  // Expose the internals under test without altering the shipped file.
  const instrumented =
    body +
    "\nexport { isShellCacheable, SHELL_CACHE, WORKER_CACHE, RUNTIME_CACHE, BUILD_ID, fetchVerifiedWorkerWasm, digestOf };\n";

  const module = await import(
    "data:text/javascript;base64," + Buffer.from(instrumented).toString("base64")
  );
  return { module, caches, scope, fetchFn };
}

/** Install globals the SW module reads at evaluation time. */
/// `httpCache`, by path, is what the page's own requests left in the browser.
function withGlobals({ fetchImpl, registration, BroadcastChannelImpl, httpCache = {} } = {}) {
  const caches = new FakeCacheStorage();
  const listeners = new Map();
  const self = {
    location: { href: "https://tonk.test/service_worker.js", origin: "https://tonk.test" },
    registration: registration ?? { active: {}, waiting: null, installing: null, addEventListener() {} },
    serviceWorker: {},
    skipWaiting: async () => {},
    clients: { claim: async () => {}, matchAll: async () => [] },
    addEventListener: (type, fn) => listeners.set(type, fn),
  };
  globalThis.self = self;
  globalThis.caches = caches;
  const network = fetchImpl ?? (async () => new Response("", { status: 404 }));
  globalThis.fetch = async (input, init) => {
    if (init?.cache !== "only-if-cached") return network(input, init);
    assert.equal(init.mode, "same-origin", "a browser refuses any other mode");
    const kept = httpCache[new URL(input).pathname];
    if (kept === undefined) throw new TypeError("Failed to fetch");
    return new Response(kept);
  };
  globalThis.BroadcastChannel = BroadcastChannelImpl ?? class {
    postMessage() {}
    close() {}
  };
  // Capture the worker's own log lines so a test can assert WHICH path
  // ran, not just that the result looked right.
  const logs = [];
  const realLog = console.log;
  console.log = (...args) => {
    logs.push(args.join(" "));
    realLog(...args);
  };
  return { self, caches, listeners, logs };
}


/**
 * Load the shipped SW with a chosen build id + wasm hash and export the
 * named internals. Keeps each test's setup to one call.
 */
let loadSerial = 0;

async function loadWith({
  buildId = "testbuild",
  wasmHash = "0000000000000000",
  restHash = "none",
  assetManifestHash = "dev",
  assetPaths = ["/", "/ui-abc.js"],
  activateSource = "async () => ({})",
  initSource = "async () => {}",
  navigationNetworkMs = null,
  exports = [],
}) {
  let patched = source;
  if (navigationNetworkMs != null) {
    patched = patched.replace(
      /^const NAVIGATION_NETWORK_MS = .*$/m,
      `const NAVIGATION_NETWORK_MS = ${navigationNetworkMs};`,
    );
  }
  const body = patched
    .replace(/^const BUILD_ID = .*$/m, `const BUILD_ID = "${buildId}";`)
    .replace(/^const WORKER_WASM_HASH = .*$/m, `const WORKER_WASM_HASH = "${wasmHash}";`)
    .replace(/^const WORKER_REST_HASH = .*$/m, `const WORKER_REST_HASH = "${restHash}";`)
    .replace(
      /^const ASSET_MANIFEST_HASH = .*$/m,
      `const ASSET_MANIFEST_HASH = "${assetManifestHash}";`,
    )
    .replace(
      /^const ASSET_PATHS = .*$/m,
      `const ASSET_PATHS = ${JSON.stringify(assetPaths)};`,
    )
    .replace(
      /^import init, \* as glue from "\.\/worker\.js";$/m,
      `const init = ${initSource}; const glue = { activate: ${activateSource}, ...globalThis.__restGlue };`,
    );
  const withExports =
    body +
    `\n// isolated test module ${loadSerial++}\nexport { ${exports.join(", ")} };\n`;
  return import(
    "data:text/javascript;base64," + Buffer.from(withExports).toString("base64")
  );
}

/**
 * An `init` for `loadWith` that stands in for the wasm glue: it starts from
 * `sound` and nothing else, as compiling does, and records what it was given.
 */
function wasmGlue(sound) {
  const given = [];
  globalThis.__initWasm = async ({ module_or_path }) => {
    const response = module_or_path instanceof Response;
    const bytes = new Uint8Array(
      response ? await module_or_path.arrayBuffer() : module_or_path,
    );
    given.push({ response, bytes });
    if (Buffer.compare(bytes, sound) !== 0) {
      throw new WebAssembly.CompileError("unexpected end of the wasm");
    }
  };
  return { given, initSource: "(options) => globalThis.__initWasm(options)" };
}

async function sha256Hex(bytes) {
  const digest = await crypto.subtle.digest("SHA-256", bytes);
  return Array.from(new Uint8Array(digest))
    .map((byte) => byte.toString(16).padStart(2, "0"))
    .join("");
}

const utf8 = (text) => new TextEncoder().encode(text);

async function putGenerationMarker(
  caches,
  {
    buildId,
    manifest,
    state = "adopted",
    nonce = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
  },
) {
  const metadata = `TONK_GENERATION_${buildId}`;
  const markerUrl = `https://tonk.test/.tonk-generation-${buildId}`;
  const shellStage = `TONK_SHELL_STAGE_${buildId}_${nonce}`;
  const workerStage = `TONK_WORKER_STAGE_${buildId}_${nonce}`;
  await (await caches.open(metadata)).put(
    markerUrl,
    new Response(JSON.stringify({
      version: 1,
      build: buildId,
      manifest,
      state,
      nonce,
      shellStage,
      workerStage,
    })),
  );
  return { metadata, markerUrl, shellStage, workerStage };
}

async function markGenerationAdopted(caches, options) {
  return (await putGenerationMarker(caches, options)).metadata;
}

describe("shell cache eligibility", () => {
  const req = (url, extra = {}) => ({
    method: "GET",
    mode: "no-cors",
    cache: "default",
    url,
    ...extra,
  });

  test("refuses another origin", async () => {
    withGlobals();
    const { module } = await loadServiceWorker();
    assert.equal(
      module.isShellCacheable(req("https://evil.test/app.js"), "/app.js"),
      false,
    );
  });

  test("refuses a host merely prefixed by our origin", async () => {
    // `https://tonk.test.evil.test/` starts with our origin as a
    // string; only a real origin comparison rejects it.
    withGlobals();
    const { module } = await loadServiceWorker();
    assert.equal(
      module.isShellCacheable(req("https://tonk.test.evil.test/app.js"), "/app.js"),
      false,
    );
  });

  test("accepts our own hashed asset", async () => {
    withGlobals();
    const module = await loadWith({ exports: ["isShellCacheable"] });
    assert.equal(
      module.isShellCacheable(req("https://tonk.test/ui-abc.js"), "/ui-abc.js"),
      true,
    );
  });

  test("accepts only exact members of the stamped immutable graph", async () => {
    withGlobals();
    const module = await loadWith({
      assetPaths: ["/", "/ui-abc.js"],
      exports: ["isShellCacheable"],
    });

    assert.equal(
      module.isShellCacheable(req("https://tonk.test/ui-abc.js"), "/ui-abc.js"),
      true,
    );
    for (const path of [
      "/.well-known/tonk",
      "/customer/account",
      "/ucan/delegate",
      "/unpublished.js",
    ]) {
      assert.equal(
        module.isShellCacheable(req(`https://tonk.test${path}`), path),
        false,
        `${path} must reach the live edge/Rust route instead of a retained shell cache`,
      );
    }
  });

  test("never caches the data plane", async () => {
    withGlobals();
    const { module } = await loadServiceWorker();
    assert.equal(
      module.isShellCacheable(req("https://tonk.test/api/health"), "/api/health"),
      false,
    );
  });

  test("honors an explicit cache bypass", async () => {
    withGlobals();
    const { module } = await loadServiceWorker();
    assert.equal(
      module.isShellCacheable(
        req("https://tonk.test/library/core.clj", { cache: "no-store" }),
        "/library/core.clj",
      ),
      false,
    );
  });
});

describe("exact fetch routing", () => {
  function fetchEvent(request, clientId = "") {
    let response;
    return {
      event: {
        request,
        clientId,
        waitUntil() {},
        respondWith(value) {
          response = Promise.resolve(value);
        },
      },
      response: () => response,
    };
  }

  test("delegates an OPTIONS health request to the common CORS boundary", async () => {
    const { self } = withGlobals({
      fetchImpl: async () => new Response(new Uint8Array([0])),
    });
    await loadWith({
      wasmHash: "dev",
      activateSource: `async () => ({
        onfetch: async event => new Response(event.request.method, { status: 209 }),
      })`,
    });
    const fetch = fetchEvent(
      new Request("https://tonk.test/api/health", { method: "OPTIONS" }),
    );

    self.onfetch(fetch.event);

    const response = await fetch.response();
    assert.equal(response.status, 209);
    assert.equal(await response.text(), "OPTIONS");
  });

  test("adds CORS to the JavaScript health shortcut", async () => {
    const { self } = withGlobals({
      fetchImpl: async () => new Response(new Uint8Array([0]), { status: 200 }),
    });
    await loadWith({});
    const fetch = fetchEvent(new Request("https://tonk.test/api/health"));

    self.onfetch(fetch.event);

    const response = await fetch.response();
    assert.equal(response.status, 200);
    assert.equal(response.headers.get("access-control-allow-origin"), "*");
    assert.equal((await response.json()).build, "testbuild");
  });

  test("serves the root shell for controlled application routes", async () => {
    const { self, caches } = withGlobals();
    self.clients.get = async (clientId) => ({ clientId, frameType: "top-level" });
    const mod = await loadWith({
      buildId: "published-build",
      wasmHash: "dev",
      assetPaths: ["/"],
      activateSource: 'async () => { throw new Error("application navigation booted Rust"); }',
      exports: ["SHELL_CACHE"],
    });
    const cache = await caches.open(mod.SHELL_CACHE);
    await cache.put("/", new Response("APP SHELL"));

    const app = fetchEvent(
      {
        method: "GET",
        mode: "navigate",
        url: "https://tonk.test/spaces/local",
      },
      "controlled-top-level",
    );
    self.onfetch(app.event);
    assert.equal(await (await app.response()).text(), "APP SHELL");
  });

  test("tool invite navigation serves its static document without booting Rust", async () => {
    const { self, caches } = withGlobals();
    self.clients.get = async () => ({ frameType: "top-level" });
    const mod = await loadWith({
      buildId: "published-build",
      wasmHash: "dev",
      assetPaths: ["/", "/agent/"],
      activateSource: 'async () => { throw new Error("tool landing booted Rust"); }',
      exports: ["SHELL_CACHE"],
    });
    const cache = await caches.open(mod.SHELL_CACHE);
    await cache.put("/", new Response("APP SHELL"));
    await cache.put("https://tonk.test/agent/", new Response("TOOL INSTRUCTIONS"));
    const landing = fetchEvent({
      method: "GET",
      mode: "navigate",
      url: "https://tonk.test/agent/?agent=fixture",
    }, "controlled-top-level");
    self.onfetch(landing.event);
    assert.equal(await (await landing.response()).text(), "TOOL INSTRUCTIONS");
  });

  test("lets a controlled iframe load the provider's view-frame document", async () => {
    const { self } = withGlobals();
    self.clients.get = async () => ({ frameType: "nested" });
    await loadWith({ wasmHash: "dev" });
    const request = fetchEvent({
      method: "GET", mode: "navigate", url: "https://tonk.test/view-frame",
    }, "controlled-frame");
    self.onfetch(request.event);
    assert.equal(request.response(), undefined, "browser should fetch the frame from the provider");
  });

  test("development tool landing uses the server without a stamped manifest", async () => {
    const { self } = withGlobals({
      fetchImpl: async () => new Response("DEV TOOL INSTRUCTIONS"),
    });
    await loadWith({
      buildId: "dev",
      wasmHash: "dev",
      activateSource: 'async () => { throw new Error("tool landing booted Rust"); }',
    });
    const landing = fetchEvent({
      method: "GET",
      mode: "navigate",
      url: "https://tonk.test/agent/",
    });
    self.onfetch(landing.event);
    assert.equal(await (await landing.response()).text(), "DEV TOOL INSTRUCTIONS");
  });

  test("doctor remains reachable when Rust initialization has failed", async () => {
    const { self, caches } = withGlobals();
    self.clients.get = async () => ({ frameType: "top-level" });
    const mod = await loadWith({
      buildId: "published-build",
      wasmHash: "dev",
      assetPaths: ["/", "/doctor.mjs"],
      exports: ["SHELL_CACHE", "workerHealth"],
    });
    const cache = await caches.open(mod.SHELL_CACHE);
    await cache.put("/", new Response("APP SHELL"));
    await cache.put("https://tonk.test/doctor.mjs", new Response("DOCTOR MODULE"));
    mod.workerHealth.state = "failed";
    mod.workerHealth.error = "broken wasm";
    for (const path of ["/doctor", "/doctor/"]) {
      const visit = fetchEvent({ method: "GET", mode: "navigate", url: `https://tonk.test${path}` }, "top-level");
      self.onfetch(visit.event);
      assert.equal(await (await visit.response()).text(), "APP SHELL");
    }
    const asset = fetchEvent(new Request("https://tonk.test/doctor.mjs"), "top-level");
    self.onfetch(asset.event);
    assert.equal(await (await asset.response()).text(), "DOCTOR MODULE");
    const api = fetchEvent(new Request("https://tonk.test/api/profile"));
    self.onfetch(api.event);
    assert.equal((await api.response()).status, 503);
  });

  test("a trial that found an earlier Tonk's profile says so, and not that it failed", async () => {
    const { self } = withGlobals();
    const mod = await loadWith({
      buildId: "published-build",
      wasmHash: "dev",
      assetPaths: ["/"],
      exports: ["workerHealth", "TRIAL_REFUSAL"],
    });
    const rust = readFileSync(join(HERE, "..", "..", "dialog-reactor", "src", "trial.rs"), "utf8");
    assert.ok(rust.includes(mod.TRIAL_REFUSAL), "the worker's refusal is told by its words");
    const shown = async (error) => {
      mod.workerHealth.state = "failed";
      mod.workerHealth.error = error;
      const visit = fetchEvent({ method: "GET", mode: "navigate", url: "https://tonk.test/" }, "top-level");
      self.onfetch(visit.event);
      return (await visit.response()).text();
    };
    const trial = await shown(`Failed to initialize the worker: an earlier tonk wrote this, and ${mod.TRIAL_REFUSAL}`);
    assert.match(trial, /This is a trial version of Tonk/);
    assert.match(trial, /Nothing was changed/);
    assert.doesNotMatch(trial, /failed to start/);
    assert.match(await shown("broken wasm"), /Tonk failed to start/);
  });

  test("a trial says what it found at each load, also when the network is away", async () => {
    const { self } = withGlobals({
      fetchImpl: async () => new Response(new Uint8Array([0])),
    });
    const mod = await loadWith({
      buildId: "published-build",
      wasmHash: "dev",
      assetPaths: ["/"],
      activateSource:
        'async () => { throw new Error("an earlier tonk wrote this, and this build is a trial"); }',
      exports: ["workerHealth", "activateWorker"],
    });
    await assert.rejects(() => mod.activateWorker(), /this build is a trial/);
    globalThis.fetch = async () => { throw new TypeError("the network is away"); };
    for (let load = 0; load < 3; load += 1) {
      mod.workerHealth.lastAttemptAt = 0; // past the holdoff
      const visit = fetchEvent({ method: "GET", mode: "navigate", url: "https://tonk.test/" }, "top-level");
      self.onfetch(visit.event);
      assert.match(await (await visit.response()).text(), /This is a trial version of Tonk/);
    }
    assert.equal(mod.workerHealth.attempts, 1);
  });

  test("delegates live edge routes instead of turning them into retained-cache 503s", async () => {
    const { self } = withGlobals({
      fetchImpl: async () => new Response(new Uint8Array([0])),
    });
    await loadWith({
      buildId: "published-build",
      wasmHash: "dev",
      assetPaths: ["/", "/ui-abc.js"],
      activateSource:
        'async () => ({ onfetch: async () => new Response("RUST OR NETWORK") })',
    });
    const live = fetchEvent({
      method: "GET",
      mode: "cors",
      cache: "default",
      url: "https://tonk.test/.well-known/tonk",
    });
    self.onfetch(live.event);
    assert.equal(await (await live.response()).text(), "RUST OR NETWORK");
  });

  test("delegates a nested client's exact-name subresource to Rust before shell lookup", async () => {
    const { self, caches } = withGlobals({
      fetchImpl: async () => new Response(new Uint8Array([0])),
    });
    self.clients.get = async (clientId) => ({ clientId, frameType: "nested" });
    const mod = await loadWith({
      buildId: "published-build",
      wasmHash: "dev",
      assetPaths: ["/", "/ui-abc.js"],
      activateSource:
        'async () => ({ onfetch: async event => new Response(`RUST:${event.clientId}`) })',
      exports: ["SHELL_CACHE"],
    });
    const cache = await caches.open(mod.SHELL_CACHE);
    const request = {
      method: "GET",
      mode: "cors",
      cache: "default",
      url: "https://tonk.test/ui-abc.js",
    };
    await cache.put(request, new Response("TOP-LEVEL ASSET"));

    const guest = fetchEvent(request, "guest-client");
    self.onfetch(guest.event);
    assert.equal(await (await guest.response()).text(), "RUST:guest-client");
  });

  test("looks up one stable top-level client only once", async () => {
    const { self, caches } = withGlobals();
    let lookups = 0;
    self.clients.get = async (clientId) => {
      lookups += 1;
      return { id: clientId, frameType: "top-level" };
    };
    const paths = ["/one.js", "/two.js", "/three.js"];
    const mod = await loadWith({
      buildId: "published-build",
      wasmHash: "dev",
      assetPaths: ["/", ...paths],
      activateSource: 'async () => { throw new Error("top-level asset booted Rust"); }',
      exports: ["SHELL_CACHE"],
    });
    const cache = await caches.open(mod.SHELL_CACHE);
    for (const path of paths) {
      await cache.put(`https://tonk.test${path}`, new Response(path));
      const fetch = fetchEvent({
        method: "GET",
        mode: "cors",
        cache: "default",
        url: `https://tonk.test${path}`,
      }, "stable-top-level");
      self.onfetch(fetch.event);
      assert.equal(await (await fetch.response()).text(), path);
    }
    assert.equal(lookups, 1);
  });

  test("looks up one stable nested client only once and always delegates", async () => {
    const { self } = withGlobals({
      fetchImpl: async () => new Response(new Uint8Array([0]), { status: 200 }),
    });
    let lookups = 0;
    self.clients.get = async (clientId) => {
      lookups += 1;
      return { id: clientId, frameType: "nested" };
    };
    await loadWith({
      buildId: "published-build",
      wasmHash: "dev",
      assetPaths: ["/", "/one.js", "/two.js"],
      activateSource: 'async () => ({ onfetch: async event => new Response(`RUST:${event.request.url}`) })',
    });
    for (const path of ["/one.js", "/two.js"]) {
      const fetch = fetchEvent({
        method: "GET",
        mode: "cors",
        cache: "default",
        url: `https://tonk.test${path}`,
      }, "stable-nested");
      self.onfetch(fetch.event);
      assert.equal(await (await fetch.response()).text(), `RUST:https://tonk.test${path}`);
    }
    assert.equal(lookups, 1);
  });

  test("unconditional Rust routes perform no client lookup", async () => {
    const { self } = withGlobals({
      fetchImpl: async () => new Response(new Uint8Array([0]), { status: 200 }),
    });
    let lookups = 0;
    self.clients.get = async () => {
      lookups += 1;
      return { frameType: "top-level" };
    };
    await loadWith({
      buildId: "published-build",
      wasmHash: "dev",
      assetPaths: ["/", "/known.js"],
      activateSource: 'async () => ({ onfetch: async () => new Response("RUST") })',
    });
    for (const request of [
      { method: "GET", mode: "cors", cache: "default", url: "https://tonk.test/api/data" },
      { method: "POST", mode: "cors", cache: "default", url: "https://tonk.test/known.js" },
      { method: "GET", mode: "cors", cache: "default", url: "https://tonk.test/unpublished.js" },
    ]) {
      const fetch = fetchEvent(request, "unused-client");
      self.onfetch(fetch.event);
      assert.equal(await (await fetch.response()).text(), "RUST");
    }
    assert.equal(lookups, 0);
  });

  test("missing and rejected client lookups remain fail-closed and retryable", async () => {
    for (const first of ["missing", "rejected"]) {
      const { self, caches } = withGlobals({
        fetchImpl: async () => new Response(new Uint8Array([0]), { status: 200 }),
      });
      let lookups = 0;
      self.clients.get = async () => {
        lookups += 1;
        if (lookups === 1) {
          if (first === "rejected") throw new Error("lookup unavailable");
          return null;
        }
        return { frameType: "top-level" };
      };
      const mod = await loadWith({
        buildId: "published-build",
        wasmHash: "dev",
        assetPaths: ["/", "/known.js"],
        activateSource: 'async () => ({ onfetch: async () => new Response("RUST") })',
        exports: ["SHELL_CACHE"],
      });
      await (await caches.open(mod.SHELL_CACHE)).put(
        "https://tonk.test/known.js",
        new Response("CACHED"),
      );
      const request = {
        method: "GET",
        mode: "cors",
        cache: "default",
        url: "https://tonk.test/known.js",
      };
      const firstFetch = fetchEvent(request, `retry-${first}`);
      self.onfetch(firstFetch.event);
      assert.equal(await (await firstFetch.response()).text(), "RUST");
      const secondFetch = fetchEvent(request, `retry-${first}`);
      self.onfetch(secondFetch.event);
      assert.equal(await (await secondFetch.response()).text(), "CACHED");
      const thirdFetch = fetchEvent(request, `retry-${first}`);
      self.onfetch(thirdFetch.event);
      assert.equal(await (await thirdFetch.response()).text(), "CACHED");
      assert.equal(lookups, 2, first);
    }
  });
});

describe("cache naming", () => {
  test("scopes runtime and generation caches to the build", async () => {
    // Per-build names are what make an install atomic: the incoming
    // worker populates its OWN caches, so the still-serving old worker
    // never observes a half-written one.
    withGlobals();
    const { module } = await loadServiceWorker();
    assert.ok(module.SHELL_CACHE.endsWith(module.BUILD_ID));
    assert.ok(module.WORKER_CACHE.endsWith(module.BUILD_ID));
    assert.ok(module.RUNTIME_CACHE.endsWith(module.BUILD_ID));
    assert.notEqual(module.SHELL_CACHE, module.WORKER_CACHE);
    assert.notEqual(module.RUNTIME_CACHE, module.WORKER_CACHE);
  });

  test("accepts only exact lifecycle-owned cache names", async () => {
    withGlobals();
    const mod = await loadWith({
      exports: [
        "parseFinalShellGeneration",
        "parseFinalWorkerGeneration",
        "parseRuntimeGeneration",
        "parseGenerationMarkerCache",
        "parseShellStageGeneration",
        "parseWorkerStageGeneration",
      ],
    });
    const build = "0123456789abcdef";
    const nonce = "a".repeat(32);
    assert.equal(mod.parseFinalShellGeneration(`TONK_SHELL_${build}`), build);
    assert.equal(mod.parseFinalWorkerGeneration(`TONK_WORKER_${build}`), build);
    assert.equal(mod.parseRuntimeGeneration(`TONK_RUNTIME_${build}`), build);
    assert.equal(mod.parseGenerationMarkerCache(`TONK_GENERATION_${build}`), build);
    assert.equal(mod.parseShellStageGeneration(`TONK_SHELL_STAGE_${build}_${nonce}`), build);
    assert.equal(mod.parseWorkerStageGeneration(`TONK_WORKER_STAGE_${build}_${nonce}`), build);

    for (const name of [
      `TONK_SHELL_${build.toUpperCase()}`,
      "TONK_SHELL_01234567",
      `TONK_SHELL_${build}_extra`,
      `TONK_SHELL_STAGE_${build}_${nonce}_extra`,
      `TONK_WORKER_STAGE_${build}_short`,
      `TONK_RUNTIMES_${build}`,
      `TONK_GENERATIONS_${build}`,
      "tonk-sw-upgrade-sentinel",
    ]) {
      assert.equal(mod.parseFinalShellGeneration(name), null, name);
      assert.equal(mod.parseFinalWorkerGeneration(name), null, name);
      assert.equal(mod.parseRuntimeGeneration(name), null, name);
      assert.equal(mod.parseGenerationMarkerCache(name), null, name);
      assert.equal(mod.parseShellStageGeneration(name), null, name);
      assert.equal(mod.parseWorkerStageGeneration(name), null, name);
    }
  });

  test("activation prunes obsolete generations and retains current and unrelated caches", async () => {
    const build = "bbbbbbbbbbbbbbbb";
    const old = "aaaaaaaaaaaaaaaa";
    const oldest = "9999999999999999";
    const { self, caches } = withGlobals();
    const mod = await loadWith({
      buildId: build,
      exports: ["SHELL_CACHE", "WORKER_CACHE", "GENERATION_CACHE"],
    });
    await markGenerationAdopted(caches, { buildId: build, manifest: "dev" });
    await (await caches.open(mod.SHELL_CACHE)).put("/", new Response("current"));
    await caches.open(mod.WORKER_CACHE);
    const currentNonce = "b".repeat(32);
    const currentStages = [
      `TONK_SHELL_STAGE_${build}_${currentNonce}`,
      `TONK_WORKER_STAGE_${build}_${currentNonce}`,
    ];
    const obsolete = [
      `TONK_SHELL_${old}`,
      `TONK_WORKER_${old}`,
      `TONK_RUNTIME_${old}`,
      `TONK_GENERATION_${old}`,
      `TONK_SHELL_STAGE_${old}_${"c".repeat(32)}`,
      `TONK_WORKER_STAGE_${old}_${"c".repeat(32)}`,
      `TONK_SHELL_${oldest}`,
      `TONK_WORKER_${oldest}`,
      `TONK_RUNTIME_${oldest}`,
      `TONK_GENERATION_${oldest}`,
      `TONK_SHELL_STAGE_${oldest}_${"d".repeat(32)}`,
      `TONK_WORKER_STAGE_${oldest}_${"d".repeat(32)}`,
    ];
    await Promise.all([...currentStages, ...obsolete].map((name) => caches.open(name)));
    const sentinel = await caches.open("tonk-sw-upgrade-sentinel");
    await sentinel.put("/sentinel", new Response("preserved"));

    const pending = [];
    self.onactivate({ waitUntil: (promise) => pending.push(promise) });
    await Promise.all(pending);

    assert.deepEqual(
      new Set(await caches.keys()),
      new Set([
        mod.SHELL_CACHE,
        mod.WORKER_CACHE,
        mod.GENERATION_CACHE,
        ...currentStages,
        "tonk-sw-upgrade-sentinel",
      ]),
    );
    assert.equal(await (await sentinel.match("/sentinel")).text(), "preserved");
  });

  test("one failed deletion cannot reject activation or skip other obsolete caches", async () => {
    const build = "bbbbbbbbbbbbbbbb";
    const old = "aaaaaaaaaaaaaaaa";
    const { self, caches, logs } = withGlobals();
    await loadWith({ buildId: build });
    await markGenerationAdopted(caches, { buildId: build, manifest: "dev" });
    const rejected = `TONK_SHELL_${old}`;
    const deleted = `TONK_WORKER_${old}`;
    await caches.open(rejected);
    await caches.open(deleted);
    const realDelete = caches.delete.bind(caches);
    caches.delete = async (name) => {
      if (name === rejected) throw new Error("storage deletion failed");
      return realDelete(name);
    };

    const pending = [];
    self.onactivate({ waitUntil: (promise) => pending.push(promise) });
    await Promise.all(pending);

    assert.equal(caches.caches.has(rejected), true);
    assert.equal(caches.caches.has(deleted), false);
    assert.ok(logs.some((line) => line.includes(rejected) && line.includes("storage deletion failed")));
  });

  test("activation refuses to prune without an adopted current marker", async () => {
    const build = "bbbbbbbbbbbbbbbb";
    const oldCache = "TONK_SHELL_aaaaaaaaaaaaaaaa";
    const { self, caches } = withGlobals();
    await loadWith({ buildId: build });
    await (await caches.open(oldCache)).put("/", new Response("incumbent"));

    const pending = [];
    self.onactivate({ waitUntil: (promise) => pending.push(promise) });
    await Promise.all(pending);

    assert.equal(await (await caches.match("/", { cacheName: oldCache })).text(), "incumbent");
  });
});

describe("immutable generation install", () => {
  test("a first install activates after verifying only its worker runtime", async () => {
    const buildId = "first-install-build";
    const wasm = new Uint8Array([9, 8, 7, 6]);
    const wasmHash = (await sha256Hex(wasm)).slice(0, 16);
    const fetches = [];
    const { self, caches } = withGlobals({
      registration: { active: null, waiting: null, installing: {}, addEventListener() {} },
      fetchImpl: async (input, init) => {
        const path = new URL(typeof input === "string" ? input : input.url).pathname;
        fetches.push({ path, cache: init?.cache });
        if (path === "/worker_bg.wasm") {
          return new Response(wasm, {
            status: 200,
            headers: { "content-type": "application/wasm" },
          });
        }
        throw new Error(`the offline asset graph blocked first activation: ${path}`);
      },
    });
    let activationRequests = 0;
    self.skipWaiting = async () => {
      activationRequests += 1;
    };
    const mod = await loadWith({
      buildId,
      wasmHash,
      exports: ["RUNTIME_CACHE", "WORKER_WASM_URL"],
    });

    let install;
    self.oninstall({ waitUntil: (promise) => { install = promise; } });
    await install;

    assert.equal(activationRequests, 1);
    assert.deepEqual(fetches, [{ path: "/worker_bg.wasm", cache: "no-store" }]);
    const runtime = await caches.open(mod.RUNTIME_CACHE);
    assert.deepEqual(
      new Uint8Array(await (await runtime.match(mod.WORKER_WASM_URL)).arrayBuffer()),
      wasm,
    );
  });

  test("a successor replacing an unadopted first-install incumbent pins only its worker runtime", async () => {
    const buildId = "2222222222222222";
    const priorBuild = "1111111111111111";
    const wasm = new Uint8Array([0x00, 0x61, 0x73, 0x6d, 9, 8, 7]);
    const wasmHash = (await sha256Hex(wasm)).slice(0, 16);
    const fetches = [];
    const { self, caches } = withGlobals({
      registration: { active: {}, waiting: null, installing: {}, addEventListener() {} },
      fetchImpl: async (input) => {
        const path = new URL(typeof input === "string" ? input : input.url).pathname;
        fetches.push(path);
        throw new Error(`unexpected network fetch during bootstrap replacement: ${path}`);
      },
    });
    const priorRuntime = await caches.open(`TONK_RUNTIME_${priorBuild}`);
    await priorRuntime.put("https://tonk.test/worker_bg.wasm", new Response(wasm, { status: 200 }));
    // Downloads that do not include the page cannot open it offline.
    await caches.open(`TONK_DOWNLOAD_${priorBuild}_${"a".repeat(64)}`);
    let activationRequests = 0;
    self.skipWaiting = async () => { activationRequests += 1; };
    const mod = await loadWith({
      buildId,
      wasmHash,
      exports: ["RUNTIME_CACHE", "SHELL_CACHE", "WORKER_WASM_URL"],
    });

    let install;
    self.oninstall({ waitUntil: (promise) => { install = promise; } });
    await install;

    assert.equal(activationRequests, 1);
    assert.deepEqual(fetches, []);
    const runtime = await caches.open(mod.RUNTIME_CACHE);
    assert.deepEqual(
      new Uint8Array(await (await runtime.match(mod.WORKER_WASM_URL)).arrayBuffer()),
      wasm,
    );
    assert.equal((await caches.keys()).includes(mod.SHELL_CACHE), false);
  });

  test("a successor replacing an incumbent with a shell cache still installs the full offline graph", async () => {
    const buildId = "2222222222222222";
    const priorBuild = "1111111111111111";
    const wasm = new Uint8Array([0x00, 0x61, 0x73, 0x6d, 4, 5, 6]);
    const wasmHash = (await sha256Hex(wasm)).slice(0, 16);
    const shellBody = "successor shell";
    const manifestText = JSON.stringify({
      version: 1,
      build: buildId,
      assets: { "/": await sha256Hex(utf8(shellBody)) },
    });
    const manifestHash = await sha256Hex(utf8(manifestText));
    const { self, caches } = withGlobals({
      registration: { active: {}, waiting: null, installing: {}, addEventListener() {} },
      fetchImpl: async (input) => {
        const path = new URL(typeof input === "string" ? input : input.url).pathname;
        if (path === "/worker_bg.wasm") return new Response(wasm, { status: 200 });
        if (path === "/asset-manifest.json") return new Response(manifestText, { status: 200 });
        if (path === "/") return new Response(shellBody, { status: 200 });
        return new Response("", { status: 404 });
      },
    });
    await caches.open(`TONK_RUNTIME_${priorBuild}`);
    await caches.open(`TONK_SHELL_${priorBuild}`);
    const mod = await loadWith({
      buildId,
      wasmHash,
      assetManifestHash: manifestHash,
      assetPaths: ["/"],
      exports: ["SHELL_CACHE", "GENERATION_CACHE"],
    });

    let install;
    self.oninstall({ waitUntil: (promise) => { install = promise; } });
    await install;

    assert.equal(await (await caches.match("/", { cacheName: mod.SHELL_CACHE })).text(), shellBody);
    assert.ok((await caches.keys()).includes(mod.GENERATION_CACHE));
  });

  test("a successor replacing an unadopted incumbent that holds its page installs the full offline graph", async () => {
    const buildId = "2222222222222222";
    const priorBuild = "1111111111111111";
    const wasm = new Uint8Array([0x00, 0x61, 0x73, 0x6d, 4, 5, 6]);
    const wasmHash = (await sha256Hex(wasm)).slice(0, 16);
    const shellBody = "successor shell";
    const manifestText = JSON.stringify({
      version: 1,
      build: buildId,
      assets: { "/": await sha256Hex(utf8(shellBody)) },
    });
    const manifestHash = await sha256Hex(utf8(manifestText));
    const { self, caches } = withGlobals({
      registration: { active: {}, waiting: null, installing: {}, addEventListener() {} },
      fetchImpl: async (input) => {
        const path = new URL(typeof input === "string" ? input : input.url).pathname;
        if (path === "/worker_bg.wasm") return new Response(wasm, { status: 200 });
        if (path === "/asset-manifest.json") return new Response(manifestText, { status: 200 });
        if (path === "/") return new Response(shellBody, { status: 200 });
        return new Response("", { status: 404 });
      },
    });
    await caches.open(`TONK_RUNTIME_${priorBuild}`);
    const priorDownloads = await caches.open(`TONK_DOWNLOAD_${priorBuild}_${"a".repeat(64)}`);
    await priorDownloads.put("/", new Response("incumbent shell", { status: 200 }));
    const mod = await loadWith({
      buildId,
      wasmHash,
      assetManifestHash: manifestHash,
      assetPaths: ["/"],
      exports: ["SHELL_CACHE", "GENERATION_CACHE"],
    });

    let install;
    self.oninstall({ waitUntil: (promise) => { install = promise; } });
    await install;

    assert.equal(await (await caches.match("/", { cacheName: mod.SHELL_CACHE })).text(), shellBody);
    assert.ok((await caches.keys()).includes(mod.GENERATION_CACHE));
  });

  test("a first install refuses an incompatible worker runtime", async () => {
    const { self, caches } = withGlobals({
      registration: { active: null, waiting: null, installing: {}, addEventListener() {} },
      fetchImpl: async () => new Response(new Uint8Array([1, 2, 3]), { status: 200 }),
    });
    let activationRequests = 0;
    self.skipWaiting = async () => {
      activationRequests += 1;
    };
    const mod = await loadWith({
      buildId: "incompatible-runtime",
      wasmHash: "0000000000000000",
      exports: ["RUNTIME_CACHE"],
    });

    let install;
    self.oninstall({ waitUntil: (promise) => { install = promise; } });

    await assert.rejects(install, /worker wasm hash mismatch/);
    assert.equal(activationRequests, 0);
    assert.equal((await caches.keys()).includes(mod.RUNTIME_CACHE), false);
  });

  test("a claimed first page stays ready while its offline generation fills", async () => {
    const buildId = "background-fill-build";
    const wasm = new Uint8Array([4, 3, 2, 1]);
    const wasmHash = (await sha256Hex(wasm)).slice(0, 16);
    const shellBody = "background shell";
    const manifestText = JSON.stringify({
      version: 1,
      build: buildId,
      assets: { "/": await sha256Hex(utf8(shellBody)) },
    });
    const manifestHash = await sha256Hex(utf8(manifestText));
    let releaseShell;
    let announceShellRequest;
    const shellReady = new Promise((resolve) => { releaseShell = resolve; });
    // Settles the moment the fill asks for the shell, so the assertion below
    // waits on that event instead of a fixed number of event-loop turns. The
    // fill reaches this request only after reading the generation marker and
    // digesting the manifest; on a loaded runner a turn budget drains while
    // that work is still outstanding, which failed the test for timing rather
    // than for behaviour.
    const shellRequested = new Promise((resolve) => { announceShellRequest = resolve; });
    const { self, caches } = withGlobals({
      registration: { active: null, waiting: null, installing: {}, addEventListener() {} },
      fetchImpl: async (input) => {
        const path = new URL(typeof input === "string" ? input : input.url).pathname;
        if (path === "/worker_bg.wasm") return new Response(wasm, { status: 200 });
        if (path === "/asset-manifest.json") return new Response(manifestText, { status: 200 });
        if (path === "/") {
          announceShellRequest();
          await shellReady;
          return new Response(shellBody, { status: 200 });
        }
        return new Response("missing", { status: 404 });
      },
    });
    let claimed = false;
    self.clients.claim = async () => { claimed = true; };
    const mod = await loadWith({
      buildId,
      wasmHash,
      assetManifestHash: manifestHash,
      assetPaths: ["/"],
      exports: ["SHELL_CACHE", "GENERATION_CACHE"],
    });

    let install;
    self.oninstall({ waitUntil: (promise) => { install = promise; } });
    await install;
    // Activation moves this worker out of the installing slot; only then can a
    // page ask it to claim.
    self.registration.active = self.registration.installing;
    self.registration.installing = null;

    const pending = [];
    self.onmessage({
      data: { type: "claim" },
      waitUntil: (promise) => pending.push(promise),
    });
    assert.equal(await caches.match("/", { cacheName: mod.SHELL_CACHE }), undefined);
    self.onmessage({ data: { type: "content-ready" }, waitUntil: promise => pending.push(promise) });
    const fillStarted = await Promise.race([
      shellRequested.then(() => true),
      new Promise((resolve) => {
        setTimeout(() => resolve(false), FILL_START_TIMEOUT_MS).unref?.();
      }),
    ]);

    // Both hold while the shell response is still withheld: control landed
    // without waiting for the offline copy, and the fill is already fetching.
    assert.equal(claimed, true, "control must not wait for the offline shell");
    assert.equal(fillStarted, true, "claim starts the background fill");
    assert.equal(
      await caches.match("/", { cacheName: mod.SHELL_CACHE }),
      undefined,
      "a partial background fill must remain unpublished",
    );

    releaseShell();
    await Promise.all(pending);
    assert.equal(
      await (await caches.match("/", { cacheName: mod.SHELL_CACHE })).text(),
      shellBody,
    );
    assert.ok((await caches.keys()).includes(mod.GENERATION_CACHE));
  });

  test("client discovery cannot stall verified install progress", async () => {
    const { self } = withGlobals();
    self.clients.matchAll = () => new Promise(() => {});
    const mod = await loadWith({ exports: ["reportInstallProgress"] });

    await Promise.race([
      mod.reportInstallProgress("verify", 1, 2, true),
      new Promise((_, reject) =>
        setTimeout(() => reject(new Error("install progress stalled on client discovery")), 100),
      ),
    ]);
  });

  test("reports progress during one slow verified body", async () => {
    const chunks = [
      new Uint8Array([1, 2]),
      new Uint8Array([3]),
      new Uint8Array([4, 5, 6]),
    ];
    const expected = new Uint8Array(chunks.flatMap((chunk) => [...chunk]));
    const expectedHash = await sha256Hex(expected);
    const progress = [];
    let streamController;
    const stream = new ReadableStream({
      start(controller) { streamController = controller; },
    });
    withGlobals({
      fetchImpl: async () => new Response(stream, { status: 200 }),
      BroadcastChannelImpl: class {
        postMessage(message) { progress.push(message); }
        close() {}
      },
    });
    const mod = await loadWith({ exports: ["fetchVerifiedAssets"] });
    const realNow = Date.now;
    let now = 1_000;
    Date.now = () => now;
    try {
      const verified = mod.fetchVerifiedAssets([["/slow.bin", expectedHash]]);
      for (let index = 0; index < chunks.length; index += 1) {
        streamController.enqueue(chunks[index]);
        now += 25_000;
        await new Promise(setImmediate);
        assert.ok(
          progress.filter((message) =>
            message.type === "tonk-install-progress" &&
            message.phase === "verify" &&
            message.completed === 0 &&
            message.total === 1
          ).length >= index + 1,
          `chunk ${index + 1} must publish byte-backed install liveness`,
        );
      }
      streamController.close();
      const [{ response }] = await verified;
      assert.deepEqual(new Uint8Array(await response.arrayBuffer()), expected);
      assert.ok(now - 1_000 > 60_000, "the simulated transfer spans two watchdog windows");
    } finally {
      Date.now = realNow;
    }
  });

  test("does not report liveness for a frozen body", async () => {
    const progress = [];
    let streamController;
    const stream = new ReadableStream({
      start(controller) { streamController = controller; },
    });
    withGlobals({
      fetchImpl: async () => new Response(stream, { status: 200 }),
      BroadcastChannelImpl: class {
        postMessage(message) { progress.push(message); }
        close() {}
      },
    });
    const mod = await loadWith({ exports: ["fetchVerifiedAssets"] });
    const realNow = Date.now;
    let now = 2_000;
    Date.now = () => now;
    try {
      const verified = mod.fetchVerifiedAssets([["/frozen.bin", "dev"]]);
      streamController.enqueue(new Uint8Array([1]));
      await new Promise(setImmediate);
      const reported = progress.length;
      assert.ok(reported > 0, "the received byte must be observable");

      now += 60_001;
      await new Promise(setImmediate);
      assert.equal(
        progress.length,
        reported,
        "elapsed time without bytes must not create timer-only liveness",
      );

      streamController.error(new Error("test teardown cancels frozen body"));
      await assert.rejects(verified, /test teardown cancels frozen body/);
    } finally {
      Date.now = realNow;
    }
  });

  test("installs the complete verified UI and guest graph before going offline", async () => {
    const buildId = "complete-build";
    const wasm = new Uint8Array([9, 8, 7, 6]);
    const wasmHash = (await sha256Hex(wasm)).slice(0, 16);
    const resources = new Map([
      ["/", "<html>complete shell</html>"],
      ["/ui-a1b2c3.js", "complete ui"],
      ["/guest/manifest.json", '{"js":"guest-a1b2c3.js"}'],
      ["/guest/guest-a1b2c3.js", "complete guest glue"],
      ["/guest/guest_bg-a1b2c3.wasm", "complete guest wasm"],
      ["/tonk-prose/tonk-prose-editor.js", "complete lazy editor"],
    ]);
    const assets = Object.fromEntries(
      await Promise.all(
        [...resources].map(async ([path, body]) => [path, await sha256Hex(utf8(body))]),
      ),
    );
    const manifestText = JSON.stringify({ version: 1, build: buildId, assets });
    const manifestHash = await sha256Hex(utf8(manifestText));
    const fetches = [];
    const registration = { active: {}, waiting: null, installing: null, addEventListener() {} };
    const { self, caches } = withGlobals({
      registration,
      fetchImpl: async (input, init) => {
        const raw = typeof input === "string" ? input : input.url;
        const url = new URL(raw, "https://tonk.test");
        fetches.push({ path: url.pathname, cache: init?.cache });
        if (url.pathname === "/asset-manifest.json") {
          return new Response(manifestText, {
            status: 200,
            headers: { "content-type": "application/json" },
          });
        }
        if (url.pathname === "/worker_bg.wasm") {
          return new Response(wasm, {
            status: 200,
            headers: { "content-type": "application/wasm" },
          });
        }
        const body = resources.get(url.pathname);
        return body === undefined
          ? new Response("missing", { status: 404 })
          : new Response(body, { status: 200 });
      },
    });
    const glue = wasmGlue(wasm);
    let activationRequests = 0;
    self.skipWaiting = async () => {
      activationRequests += 1;
    };
    const progress = [];
    self.clients.matchAll = async (options) => {
      assert.deepEqual(options, { type: "window", includeUncontrolled: true });
      return [{ postMessage: (message) => progress.push(message) }];
    };
    const mod = await loadWith({
      buildId,
      wasmHash,
      assetManifestHash: manifestHash,
      exports: [
        "SHELL_CACHE",
        "WORKER_CACHE",
        "WORKER_WASM_URL",
        "serveAsset",
        "activateWorker",
      ],
      initSource: glue.initSource,
    });

    let install;
    self.oninstall({ waitUntil: (promise) => { install = promise; } });
    await install;
    assert.equal(
      activationRequests,
      1,
      "a verified successor must bridge deployed pages that cannot request activation",
    );

    assert.ok(
      progress.some(({ type, build, phase }) =>
        type === "tonk-install-progress" &&
        build === buildId &&
        phase === "adopted"
      ),
      "a long verified install must keep the uncontrolled boot watchdog alive",
    );

    const shell = await caches.open(mod.SHELL_CACHE);
    for (const [path, body] of resources) {
      const key = path === "/" ? path : `https://tonk.test${path}`;
      const cached = await shell.match(key);
      assert.ok(cached, `${path} must be part of the installed generation`);
      assert.equal(await cached.text(), body);
    }
    const worker = await caches.open(mod.WORKER_CACHE);
    assert.deepEqual(
      new Uint8Array(await (await worker.match(mod.WORKER_WASM_URL)).arrayBuffer()),
      wasm,
    );
    assert.ok(fetches.length >= resources.size + 2);
    assert.ok(
      fetches.every(({ cache }) => cache === "no-store"),
      "installation must ask the network past every HTTP cache",
    );

    globalThis.fetch = async () => { throw new TypeError("offline"); };
    await mod.activateWorker();
    assert.deepEqual(glue.given, [{ response: true, bytes: wasm }]);
    const guest = await mod.serveAsset({
      request: { url: "https://tonk.test/guest/guest-a1b2c3.js" },
    });
    assert.equal(await guest.text(), "complete guest glue");
  });

  test("reuses unchanged members without network fetches", async () => {
    const build = "bbbbbbbbbbbbbbbb";
    const old = "aaaaaaaaaaaaaaaa";
    const stable = new Map([
      ["/", "stable shell"],
      ["/font.woff2", "stable font"],
      ["/library/core.clj", "stable library"],
    ]);
    const changedPath = "/ui-new.js";
    const changedBody = "new ui";
    const assets = Object.fromEntries(await Promise.all([
      ...[...stable].map(async ([path, body]) => [path, await sha256Hex(utf8(body))]),
      Promise.resolve([changedPath, await sha256Hex(utf8(changedBody))]),
    ]));
    const manifest = JSON.stringify({ version: 1, build, assets });
    const wasm = utf8("new worker wasm");
    const fetches = [];
    const { self, caches } = withGlobals({
      fetchImpl: async (input, init) => {
        const path = new URL(typeof input === "string" ? input : input.url).pathname;
        fetches.push({ path, cache: init?.cache });
        if (path === "/asset-manifest.json") return new Response(manifest, { status: 200 });
        if (path === changedPath) return new Response(changedBody, { status: 200 });
        if (path === "/worker_bg.wasm") return new Response(wasm, { status: 200 });
        throw new Error(`unexpected network fetch: ${path}`);
      },
    });
    const oldShell = await caches.open(`TONK_SHELL_${old}`);
    for (const [path, body] of stable) {
      await oldShell.put(path === "/" ? path : `https://tonk.test${path}`, new Response(body));
    }
    await oldShell.put(`https://tonk.test${changedPath}`, new Response("old ui"));
    await (await caches.open(`TONK_WORKER_${old}`)).put(
      "https://tonk.test/worker_bg.wasm",
      new Response("old worker wasm"),
    );
    oldShell.resetMutations();
    (await caches.open(`TONK_WORKER_${old}`)).resetMutations();
    await loadWith({
      buildId: build,
      wasmHash: (await sha256Hex(wasm)).slice(0, 16),
      assetManifestHash: await sha256Hex(utf8(manifest)),
    });

    let install;
    self.oninstall({ waitUntil: (promise) => { install = promise; } });
    await install;

    assert.deepEqual(fetches.map(({ path }) => path).sort(), [
      "/asset-manifest.json",
      "/ui-new.js",
      "/worker_bg.wasm",
    ]);
    assert.ok(fetches.every(({ cache }) => cache === "no-store"));
    assert.deepEqual(oldShell.mutations, []);
    assert.deepEqual((await caches.open(`TONK_WORKER_${old}`)).mutations, []);
  });

  test("installs completely offline from digest-verified prior responses after manifest discovery", async () => {
    const build = "bbbbbbbbbbbbbbbb";
    const old = "aaaaaaaaaaaaaaaa";
    const resources = new Map([
      ["/", "offline shell"],
      ["/ui.js", "offline ui"],
    ]);
    const assets = Object.fromEntries(await Promise.all(
      [...resources].map(async ([path, body]) => [path, await sha256Hex(utf8(body))]),
    ));
    const manifest = JSON.stringify({ version: 1, build, assets });
    const wasm = utf8("offline worker wasm");
    const fetched = [];
    const { self, caches } = withGlobals({
      fetchImpl: async (input) => {
        const path = new URL(typeof input === "string" ? input : input.url).pathname;
        fetched.push(path);
        if (path === "/asset-manifest.json") return new Response(manifest, { status: 200 });
        throw new TypeError("offline after manifest discovery");
      },
    });
    const oldShell = await caches.open(`TONK_SHELL_${old}`);
    for (const [path, body] of resources) {
      await oldShell.put(path === "/" ? path : `https://tonk.test${path}`, new Response(body));
    }
    await (await caches.open(`TONK_WORKER_${old}`)).put(
      "https://tonk.test/worker_bg.wasm",
      new Response(wasm),
    );
    await loadWith({
      buildId: build,
      wasmHash: (await sha256Hex(wasm)).slice(0, 16),
      assetManifestHash: await sha256Hex(utf8(manifest)),
    });

    let install;
    self.oninstall({ waitUntil: (promise) => { install = promise; } });
    await install;

    assert.deepEqual(fetched, ["/asset-manifest.json"]);
  });

  test("rejects bad reuse candidates and leaves them untouched", async () => {
    const good = "matching response";
    const hash = await sha256Hex(utf8(good));
    for (const scenario of ["digest mismatch", "missing", "unreadable", "lookup failure"]) {
      const cacheName = "TONK_SHELL_aaaaaaaaaaaaaaaa";
      const { caches } = withGlobals();
      const candidate = await caches.open(cacheName);
      if (scenario === "digest mismatch") {
        await candidate.put("/asset", new Response("wrong response"));
      } else if (scenario === "unreadable") {
        candidate.match = async () => ({
          clone: () => ({ arrayBuffer: async () => { throw new Error("unreadable body"); } }),
        });
      } else if (scenario === "lookup failure") {
        caches.match = async () => { throw new Error("lookup failed"); };
      }
      candidate.resetMutations();
      const mod = await loadWith({ exports: ["verifiedGenerationResponse"] });
      assert.equal(
        await mod.verifiedGenerationResponse([cacheName], "/asset", hash),
        null,
        scenario,
      );
      assert.deepEqual(candidate.mutations, [], scenario);
    }

    const { caches } = withGlobals();
    const malformed = await caches.open("TONK_SHELL_aaaaaaaaaaaaaaaa_extra");
    await malformed.put("/asset", new Response(good));
    const mod = await loadWith({ exports: ["parseFinalShellGeneration"] });
    assert.equal(mod.parseFinalShellGeneration("TONK_SHELL_aaaaaaaaaaaaaaaa_extra"), null);
  });

  test("selects the first digest-matching collision without mutating candidates", async () => {
    const hash = await sha256Hex(utf8("matching"));
    const names = ["TONK_SHELL_aaaaaaaaaaaaaaaa", "TONK_SHELL_cccccccccccccccc"];
    const { caches } = withGlobals();
    await (await caches.open(names[0])).put("/asset", new Response("wrong"));
    await (await caches.open(names[1])).put("/asset", new Response("matching"));
    for (const name of names) (await caches.open(name)).resetMutations();
    const mod = await loadWith({ exports: ["verifiedGenerationResponse"] });

    for (const order of [names, [...names].reverse()]) {
      const response = await mod.verifiedGenerationResponse(order, "/asset", hash);
      assert.equal(await response.text(), "matching");
    }
    for (const name of names) assert.deepEqual((await caches.open(name)).mutations, []);
  });

  test("rejects a mismatched asset before opening any generation cache", async () => {
    const buildId = "rejected-build";
    const expectedShell = "expected shell";
    const manifestText = JSON.stringify({
      version: 1,
      build: buildId,
      assets: { "/": await sha256Hex(utf8(expectedShell)) },
    });
    const wasm = new Uint8Array([4, 3, 2, 1]);
    const { self, caches } = withGlobals({
      fetchImpl: async (input) => {
        const raw = typeof input === "string" ? input : input.url;
        switch (new URL(raw, "https://tonk.test").pathname) {
          case "/asset-manifest.json":
            return new Response(manifestText, { status: 200 });
          case "/worker_bg.wasm":
            return new Response(wasm, { status: 200 });
          case "/":
            return new Response("different live shell", { status: 200 });
          default:
            return new Response("missing", { status: 404 });
        }
      },
    });
    await loadWith({
      buildId,
      wasmHash: (await sha256Hex(wasm)).slice(0, 16),
      assetManifestHash: await sha256Hex(utf8(manifestText)),
    });

    let install;
    self.oninstall({ waitUntil: (promise) => { install = promise; } });

    await assert.rejects(install, /asset \/ hash mismatch/);
    assert.equal(
      caches.caches.size,
      0,
      "verification must finish before the incoming build mutates CacheStorage",
    );
  });

  test("a failed incoming install leaves every incumbent lifecycle cache intact", async () => {
    const build = "bbbbbbbbbbbbbbbb";
    const old = "aaaaaaaaaaaaaaaa";
    const manifest = JSON.stringify({
      version: 1,
      build,
      assets: { "/": await sha256Hex(utf8("expected shell")) },
    });
    const wasm = utf8("incoming wasm");
    const { self, caches } = withGlobals({
      fetchImpl: async (input) => {
        const path = new URL(typeof input === "string" ? input : input.url).pathname;
        if (path === "/asset-manifest.json") return new Response(manifest, { status: 200 });
        if (path === "/worker_bg.wasm") return new Response(wasm, { status: 200 });
        if (path === "/") return new Response("corrupt incoming shell", { status: 200 });
        return new Response("missing", { status: 404 });
      },
    });
    const incumbentNames = [
      `TONK_SHELL_${old}`,
      `TONK_WORKER_${old}`,
      `TONK_GENERATION_${old}`,
    ];
    for (const name of incumbentNames) await caches.open(name);
    await loadWith({
      buildId: build,
      wasmHash: (await sha256Hex(wasm)).slice(0, 16),
      assetManifestHash: await sha256Hex(utf8(manifest)),
    });

    let install;
    self.oninstall({ waitUntil: (promise) => { install = promise; } });
    await assert.rejects(install, /asset \/ hash mismatch/);
    assert.deepEqual(new Set(await caches.keys()), new Set(incumbentNames));
  });

  test("refuses an incomplete retained generation without repairing or deleting it", async () => {
    const buildId = "retained-build";
    const manifestText = JSON.stringify({
      version: 1,
      build: buildId,
      assets: { "/": "0".repeat(64) },
    });
    const { self, caches } = withGlobals({
      fetchImpl: async (input) => {
        const raw = typeof input === "string" ? input : input.url;
        if (new URL(raw, "https://tonk.test").pathname === "/asset-manifest.json") {
          return new Response(manifestText, { status: 200 });
        }
        throw new Error("a retained generation must not fetch replacement assets");
      },
    });
    const manifestHash = await sha256Hex(utf8(manifestText));
    const mod = await loadWith({
      buildId,
      assetManifestHash: manifestHash,
      exports: ["SHELL_CACHE", "WORKER_CACHE"],
    });
    const shell = await caches.open(mod.SHELL_CACHE);
    const worker = await caches.open(mod.WORKER_CACHE);
    await shell.put("/sentinel", new Response("retained"));
    const metadata = await markGenerationAdopted(caches, {
      buildId,
      manifest: manifestHash,
    });
    shell.resetMutations();
    worker.resetMutations();

    let install;
    self.oninstall({ waitUntil: (promise) => { install = promise; } });

    await assert.rejects(install, /retained generation cache is incomplete/);
    assert.equal(await (await shell.match("/sentinel")).text(), "retained");
    assert.deepEqual(shell.mutations, []);
    assert.deepEqual(worker.mutations, []);
    assert.deepEqual(new Set(await caches.keys()), new Set([
      mod.SHELL_CACHE,
      mod.WORKER_CACHE,
      metadata,
    ]));
  });

  test("never treats stable cache names without adoption provenance as incoming", async () => {
    const buildId = "unknown-provenance-build";
    const manifestText = JSON.stringify({
      version: 1,
      build: buildId,
      assets: { "/": "0".repeat(64) },
    });
    const { self, caches } = withGlobals({
      fetchImpl: async (input) => {
        const raw = typeof input === "string" ? input : input.url;
        if (new URL(raw, "https://tonk.test").pathname === "/asset-manifest.json") {
          return new Response(manifestText, { status: 200 });
        }
        throw new Error("unknown retained state must not be repaired from live bytes");
      },
    });
    const mod = await loadWith({
      buildId,
      assetManifestHash: await sha256Hex(utf8(manifestText)),
      exports: ["SHELL_CACHE", "WORKER_CACHE"],
    });
    const shell = await caches.open(mod.SHELL_CACHE);
    const worker = await caches.open(mod.WORKER_CACHE);
    await shell.put("/sentinel", new Response("possibly retained"));
    shell.resetMutations();
    worker.resetMutations();

    let install;
    self.oninstall({ waitUntil: (promise) => { install = promise; } });
    await assert.rejects(install, /has no adoption provenance/);

    assert.equal(await (await shell.match("/sentinel")).text(), "possibly retained");
    assert.deepEqual(shell.mutations, []);
    assert.deepEqual(worker.mutations, []);
    assert.deepEqual(
      new Set(await caches.keys()),
      new Set([mod.SHELL_CACHE, mod.WORKER_CACHE]),
    );
  });

  test("does not recreate retained cache names evicted during completeness verification", async () => {
    const buildId = "evicted-retained-build";
    const manifestText = JSON.stringify({
      version: 1,
      build: buildId,
      assets: { "/": "0".repeat(64) },
    });
    const { self, caches } = withGlobals({
      fetchImpl: async (input) => {
        const raw = typeof input === "string" ? input : input.url;
        if (new URL(raw, "https://tonk.test").pathname === "/asset-manifest.json") {
          return new Response(manifestText, { status: 200 });
        }
        throw new Error("a retained generation must not fetch replacement assets");
      },
    });
    const manifestHash = await sha256Hex(utf8(manifestText));
    const mod = await loadWith({
      buildId,
      assetManifestHash: manifestHash,
      exports: ["SHELL_CACHE", "WORKER_CACHE"],
    });
    await caches.open(mod.SHELL_CACHE);
    await caches.open(mod.WORKER_CACHE);
    await markGenerationAdopted(caches, { buildId, manifest: manifestHash });

    // Model storage pressure between the inventory and the first cache read.
    // Verification must observe the miss without reopening either old name.
    const listKeys = caches.keys.bind(caches);
    let evictAfterInventory = true;
    caches.keys = async () => {
      const names = await listKeys();
      if (evictAfterInventory) {
        evictAfterInventory = false;
        caches.caches.clear();
      }
      return names;
    };

    let install;
    self.oninstall({ waitUntil: (promise) => { install = promise; } });

    await assert.rejects(install, /retained generation cache is incomplete/);
    assert.deepEqual(
      await caches.keys(),
      [],
      "a read-only retained-generation check must not recreate an evicted cache name",
    );
  });

  test("removes only a newly-created generation when publication cannot complete", async () => {
    const buildId = "failed-incoming-build";
    const shellBody = "complete before storage failure";
    const wasm = new Uint8Array([1, 4, 1, 4]);
    const manifestText = JSON.stringify({
      version: 1,
      build: buildId,
      assets: { "/": await sha256Hex(utf8(shellBody)) },
    });
    const { self, caches } = withGlobals({
      fetchImpl: async (input) => {
        const raw = typeof input === "string" ? input : input.url;
        switch (new URL(raw, "https://tonk.test").pathname) {
          case "/asset-manifest.json":
            return new Response(manifestText, { status: 200 });
          case "/worker_bg.wasm":
            return new Response(wasm, { status: 200 });
          case "/":
            return new Response(shellBody, { status: 200 });
          default:
            return new Response("missing", { status: 404 });
        }
      },
    });
    const mod = await loadWith({
      buildId,
      wasmHash: (await sha256Hex(wasm)).slice(0, 16),
      assetManifestHash: await sha256Hex(utf8(manifestText)),
      exports: ["WORKER_CACHE"],
    });
    const open = caches.open.bind(caches);
    caches.open = async (name) => {
      const cache = await open(name);
      if (name === mod.WORKER_CACHE) {
        cache.put = async () => { throw new Error("storage full"); };
      }
      return cache;
    };

    let install;
    self.oninstall({ waitUntil: (promise) => { install = promise; } });

    await assert.rejects(install, /storage full/);
    assert.deepEqual(
      await caches.keys(),
      [`TONK_DOWNLOAD_${buildId}_${await sha256Hex(utf8(manifestText))}`],
      "a failed incoming install retains only verified download inputs",
    );
  });

  test("recovers an interrupted unadopted publication of the same build", async () => {
    const buildId = "interrupted-build";
    const nonce = "0123456789abcdef0123456789abcdef";
    const shellBody = "complete shell after retry";
    const wasm = new Uint8Array([8, 6, 7, 5, 3, 0, 9]);
    const manifestText = JSON.stringify({
      version: 1,
      build: buildId,
      assets: { "/": await sha256Hex(utf8(shellBody)) },
    });
    const { self, caches } = withGlobals({
      fetchImpl: async (input) => {
        const raw = typeof input === "string" ? input : input.url;
        switch (new URL(raw, "https://tonk.test").pathname) {
          case "/asset-manifest.json":
            return new Response(manifestText, { status: 200 });
          case "/worker_bg.wasm":
            return new Response(wasm, { status: 200 });
          case "/":
            return new Response(shellBody, { status: 200 });
          default:
            return new Response("missing", { status: 404 });
        }
      },
    });
    const mod = await loadWith({
      buildId,
      wasmHash: (await sha256Hex(wasm)).slice(0, 16),
      assetManifestHash: await sha256Hex(utf8(manifestText)),
      exports: ["SHELL_CACHE", "WORKER_CACHE"],
    });
    const { metadata, markerUrl, shellStage, workerStage } =
      await putGenerationMarker(caches, {
        buildId,
        manifest: await sha256Hex(utf8(manifestText)),
        state: "publishing",
        nonce,
      });
    await (await caches.open(shellStage)).put("/interrupted", new Response("partial stage"));
    await (await caches.open(workerStage)).put("/interrupted", new Response("partial stage"));
    await (await caches.open(mod.SHELL_CACHE)).put("/interrupted", new Response("partial final"));
    await caches.open(mod.WORKER_CACHE);

    let install;
    self.oninstall({ waitUntil: (promise) => { install = promise; } });
    await install;

    assert.equal(await (await caches.match("/", { cacheName: mod.SHELL_CACHE })).text(), shellBody);
    assert.deepEqual(
      new Set(await caches.keys()),
      new Set([metadata, mod.SHELL_CACHE, mod.WORKER_CACHE]),
      "retry keeps only the adopted finals and durable generation metadata",
    );
    const marker = JSON.parse(
      await (await caches.match(markerUrl, { cacheName: metadata })).text(),
    );
    assert.equal(marker.state, "adopted");
  });

  test("recovers an interrupted uniquely-staged build before publication", async () => {
    const buildId = "interrupted-staging-build";
    const nonce = "fedcba9876543210fedcba9876543210";
    const shellBody = "complete shell after staging retry";
    const wasm = new Uint8Array([2, 7, 1, 8, 2, 8]);
    const manifestText = JSON.stringify({
      version: 1,
      build: buildId,
      assets: { "/": await sha256Hex(utf8(shellBody)) },
    });
    const manifestHash = await sha256Hex(utf8(manifestText));
    const { self, caches } = withGlobals({
      fetchImpl: async (input) => {
        const raw = typeof input === "string" ? input : input.url;
        switch (new URL(raw, "https://tonk.test").pathname) {
          case "/asset-manifest.json":
            return new Response(manifestText, { status: 200 });
          case "/worker_bg.wasm":
            return new Response(wasm, { status: 200 });
          case "/":
            return new Response(shellBody, { status: 200 });
          default:
            return new Response("missing", { status: 404 });
        }
      },
    });
    const mod = await loadWith({
      buildId,
      wasmHash: (await sha256Hex(wasm)).slice(0, 16),
      assetManifestHash: manifestHash,
      exports: ["SHELL_CACHE", "WORKER_CACHE"],
    });
    const { metadata, markerUrl, shellStage, workerStage } =
      await putGenerationMarker(caches, {
        buildId,
        manifest: manifestHash,
        state: "building",
        nonce,
      });
    await (await caches.open(shellStage)).put("/interrupted", new Response("partial stage"));
    await (await caches.open(workerStage)).put("/interrupted", new Response("partial stage"));

    let install;
    self.oninstall({ waitUntil: (promise) => { install = promise; } });
    await install;

    assert.equal(await (await caches.match("/", { cacheName: mod.SHELL_CACHE })).text(), shellBody);
    assert.deepEqual(
      new Set(await caches.keys()),
      new Set([metadata, mod.SHELL_CACHE, mod.WORKER_CACHE]),
      "retry removes only the marker-owned stage names before adopting fresh finals",
    );
    const marker = JSON.parse(
      await (await caches.match(markerUrl, { cacheName: metadata })).text(),
    );
    assert.equal(marker.state, "adopted");
    assert.notEqual(marker.nonce, nonce, "the retry publishes through a fresh unique stage");
  });
});

describe("worker wasm verification", () => {
  test("reports byte-backed progress while worker wasm is arriving", async () => {
    const chunks = [new Uint8Array([1, 2]), new Uint8Array([3, 4])];
    const expected = new Uint8Array([1, 2, 3, 4]);
    const wasmHash = (await sha256Hex(expected)).slice(0, 16);
    const progress = [];
    let streamController;
    const stream = new ReadableStream({
      start(controller) { streamController = controller; },
    });
    withGlobals({
      fetchImpl: async () => new Response(stream, { status: 200 }),
      BroadcastChannelImpl: class {
        postMessage(message) { progress.push(message); }
        close() {}
      },
    });
    const module = await loadWith({
      wasmHash,
      exports: ["fetchVerifiedWorkerWasm"],
    });
    const realNow = Date.now;
    let now = 3_000;
    Date.now = () => now;
    try {
      const verified = module.fetchVerifiedWorkerWasm();
      for (let index = 0; index < chunks.length; index += 1) {
        streamController.enqueue(chunks[index]);
        now += 6_000;
        await new Promise(setImmediate);
        assert.ok(
          progress.filter((message) => message.phase === "verify-worker").length >= index + 1,
          `worker Wasm chunk ${index + 1} must publish install liveness`,
        );
      }
      streamController.close();
      assert.deepEqual(new Uint8Array(await verified), expected);
    } finally {
      Date.now = realNow;
    }
  });

  test("progress transport failures cannot change verified worker wasm", async (t) => {
    const bytes = new Uint8Array([8, 6, 7, 5, 3, 0, 9]);
    const wasmHash = (await sha256Hex(bytes)).slice(0, 16);
    const cases = [
      {
        name: "BroadcastChannel",
        configure(self) {
          globalThis.BroadcastChannel = class {
            constructor() { throw new Error("channel unavailable"); }
          };
          self.clients.matchAll = async () => [];
        },
      },
      {
        name: "client discovery",
        configure(self) {
          self.clients.matchAll = async () => { throw new Error("discovery failed"); };
        },
      },
      {
        name: "client postMessage",
        configure(self) {
          self.clients.matchAll = async () => [{
            postMessage() { throw new Error("postMessage failed"); },
          }];
        },
      },
    ];

    for (const scenario of cases) {
      await t.test(scenario.name, async () => {
        const { self } = withGlobals({
          fetchImpl: async () => new Response(bytes, { status: 200 }),
        });
        scenario.configure(self);
        const module = await loadWith({
          wasmHash,
          exports: ["fetchVerifiedWorkerWasm"],
        });
        assert.deepEqual(new Uint8Array(await module.fetchVerifiedWorkerWasm()), bytes);
        await new Promise(setImmediate);
      });
    }
  });

  test("rejects wasm whose hash does not match the stamp", async () => {
    // The heart of the audit's finding 1. Glue and wasm are tightly
    // coupled, so installing a worker whose wasm is not the one built
    // alongside it is an init failure at best and silent miswiring at
    // worst. The install MUST fail so the old, internally consistent
    // worker keeps running.
    const { caches } = withGlobals({
      fetchImpl: async () => new Response(new Uint8Array([1, 2, 3]), { status: 200 }),
    });
    const module = await loadWith({ exports: ["fetchVerifiedWorkerWasm"] });

    await assert.rejects(
      () => module.fetchVerifiedWorkerWasm(),
      /hash mismatch/,
      "a mismatched pair must fail the install, not install anyway",
    );
    assert.equal(caches.caches.size, 0);
  });

  test("returns matching bytes without opening a cache", async () => {
    const bytes = new Uint8Array([1, 2, 3, 4]);
    const digest = await crypto.subtle.digest("SHA-256", bytes);
    const hex = Array.from(new Uint8Array(digest))
      .map((b) => b.toString(16).padStart(2, "0"))
      .join("")
      .slice(0, 16);

    const { caches } = withGlobals({
      fetchImpl: async () => new Response(bytes, { status: 200 }),
    });
    const module = await loadWith({
      wasmHash: hex,
      exports: ["fetchVerifiedWorkerWasm"],
    });

    assert.deepEqual(new Uint8Array(await module.fetchVerifiedWorkerWasm()), bytes);
    assert.equal(caches.caches.size, 0, "verification itself is a read-only operation");
  });

  test("fails the install when the wasm cannot be fetched", async () => {
    withGlobals({ fetchImpl: async () => new Response("", { status: 503 }) });
    const module = await loadWith({ exports: ["fetchVerifiedWorkerWasm"] });

    await assert.rejects(() => module.fetchVerifiedWorkerWasm(), /fetch failed/);
  });
});

describe("booting from the precached wasm", () => {
  const sound = new Uint8Array([6, 5, 4, 3]);
  const short = sound.slice(0, 2);

  /** A worker whose glue starts from `sound` alone, and what its storage holds. */
  async function worker({ stored = {}, download = sound, glue = wasmGlue(sound) } = {}) {
    const fetches = [];
    const { caches, logs } = withGlobals({
      fetchImpl: async (input, init) => {
        fetches.push({ url: String(input), cache: init?.cache });
        return download instanceof Uint8Array
          ? new Response(download, { status: 200 })
          : new Response("", { status: 503 });
      },
    });
    const mod = await loadWith({
      wasmHash: (await sha256Hex(sound)).slice(0, 16),
      initSource: glue.initSource,
      exports: [
        "activateWorker",
        "workerHealth",
        "WORKER_CACHE",
        "RUNTIME_CACHE",
        "WORKER_WASM_URL",
        "WORKER_WASM_HASH",
      ],
    });
    for (const [name, bytes] of Object.entries(stored)) {
      const cache = await caches.open(mod[name]);
      await cache.put(mod.WORKER_WASM_URL, new Response(bytes, {
        headers: { "content-type": "application/wasm" },
      }));
      cache.resetMutations();
    }
    const held = async (name) => {
      const response = await caches.match(mod.WORKER_WASM_URL, { cacheName: mod[name] });
      return response ? new Uint8Array(await response.arrayBuffer()) : null;
    };
    return { mod, caches, logs, fetches, glue, held };
  }

  test("starts from either stored copy as it is, without a fetch or a hash", async () => {
    for (const name of ["RUNTIME_CACHE", "WORKER_CACHE"]) {
      const { mod, fetches, glue } = await worker({ stored: { [name]: sound } });
      const digest = mock.method(crypto.subtle, "digest");
      try {
        await mod.activateWorker();
        assert.equal(digest.mock.callCount(), 0, name);
      } finally {
        digest.mock.restore();
      }
      assert.deepEqual(glue.given, [{ response: true, bytes: sound }], name);
      assert.deepEqual(fetches, [], name);
      assert.equal(mod.workerHealth.state, "ok");
      assert.equal(mod.workerHealth.workerWasm, mod.WORKER_WASM_HASH);
    }
  });

  test("throws a damaged copy away, downloads it once more and starts", async () => {
    const wrong = new Uint8Array([1, 1, 1, 1]);
    for (const name of ["WORKER_CACHE", "RUNTIME_CACHE"]) {
      for (const bytes of [short, wrong, new Uint8Array()]) {
        const { mod, caches, fetches, glue, held } = await worker({ stored: { [name]: bytes } });
        await mod.activateWorker();
        assert.equal(mod.workerHealth.state, "ok");
        assert.equal(mod.workerHealth.attempts, 1, "within the same start");
        assert.deepEqual(fetches, [{ url: mod.WORKER_WASM_URL, cache: "no-store" }]);
        assert.deepEqual(glue.given.at(-1).bytes, sound);

        assert.deepEqual(await held("RUNTIME_CACHE"), sound, "the next start has a copy");
        if (name === "WORKER_CACHE") {
          assert.equal(await held(name), null);
          assert.deepEqual(
            (await caches.open(mod.WORKER_CACHE)).mutations.map(({ type }) => type),
            ["delete"],
            "a retained generation is never written to",
          );
        }
      }
    }
  });

  test("starts from the other copy where one is damaged, without a fetch", async () => {
    const { mod, fetches, glue } = await worker({
      stored: { WORKER_CACHE: short, RUNTIME_CACHE: sound },
    });
    await mod.activateWorker();
    assert.deepEqual(fetches, []);
    assert.deepEqual(glue.given.map(({ bytes }) => bytes), [short, sound]);
    assert.equal(mod.workerHealth.state, "ok");
  });

  test("keeps a sound copy that failed to start for another reason", async () => {
    const glue = wasmGlue(sound);
    globalThis.__initWasm = async () => { throw new RangeError("out of memory"); };
    const { mod, caches, fetches, held } = await worker({ stored: { WORKER_CACHE: sound }, glue });
    await assert.rejects(() => mod.activateWorker(), /out of memory/);
    assert.equal(mod.workerHealth.state, "failed");
    assert.equal(mod.workerHealth.workerWasm, null);
    assert.deepEqual(fetches, []);
    assert.deepEqual(await held("WORKER_CACHE"), sound);
    assert.deepEqual((await caches.open(mod.WORKER_CACHE)).mutations, []);
  });

  test("changes nothing where a damaged copy cannot be downloaded again", async () => {
    for (const download of [null, new Uint8Array([9, 9])]) {
      const { mod, caches, held } = await worker({ stored: { WORKER_CACHE: short }, download });
      await assert.rejects(() => mod.activateWorker(), /fetch failed|hash mismatch/);
      assert.equal(mod.workerHealth.state, "failed");
      assert.deepEqual(await held("WORKER_CACHE"), short);
      assert.equal(caches.caches.has(mod.RUNTIME_CACHE), false);
    }
  });

  test("starts from the download where storage refuses to keep it", async () => {
    const { mod, caches, logs } = await worker({ stored: { WORKER_CACHE: short } });
    const open = caches.open.bind(caches);
    caches.open = async (name) => {
      if (name === mod.RUNTIME_CACHE) throw new Error("quota exceeded");
      return open(name);
    };
    await mod.activateWorker();
    assert.equal(mod.workerHealth.state, "ok");
    assert.ok(logs.some((line) => line.includes("quota exceeded")));
  });

  test("verifies an eviction recovery fetch without backfilling the retained cache", async () => {
    // Storage pressure can evict the entry. The old worker may use live bytes
    // only after proving they still match its stamped glue; it must not mutate
    // a retained generation while doing so.
    const { mod, caches, fetches, glue } = await worker();
    await mod.activateWorker();
    assert.deepEqual(glue.given, [{ response: false, bytes: sound }]);
    assert.equal(fetches.length, 1, "an evicted entry is refetched exactly once");
    assert.equal(
      caches.caches.size,
      0,
      "runtime recovery must not recreate or backfill a retained TONK_WORKER cache",
    );
  });

  test("fails loudly when the wasm cannot be recovered", async () => {
    // Better a visible failure with non-destructive retry/update guidance
    // than a worker that half-boots.
    const { mod } = await worker({ download: null });
    await assert.rejects(() => mod.activateWorker(), /fetch failed/);
  });
});

describe("navigation while an update is waiting", () => {
  const navEvent = () => ({
    url: "https://tonk.test/",
    waitUntil: (p) => { void p?.catch?.(() => {}); },
  });

  test("keeps serving the outgoing shell until the controller-replacement handoff", async () => {
    let fetches = 0;
    const { caches } = withGlobals({
      registration: { waiting: {}, installing: null, addEventListener() {} },
      fetchImpl: async (input) => {
        if (input === "/") fetches += 1;
        return new Response("FRESH SHELL", { status: 200 });
      },
    });
    const mod = await loadWith({ exports: ["serveNavigation", "SHELL_CACHE"] });
    const cache = await caches.open(mod.SHELL_CACHE);
    await cache.put("/", new Response("STALE SHELL"));

    const response = await mod.serveNavigation(navEvent());
    assert.equal(await response.text(), "STALE SHELL");
    assert.equal(
      fetches,
      0,
      "an outgoing controller must not accept the next deployment's stable-name shell",
    );
  });

  test("keeps the cached outgoing shell available while offline", async () => {
    // A navigation must never hard-fail on a shell we already hold.
    const { caches } = withGlobals({
      registration: { waiting: {}, installing: null, addEventListener() {} },
      fetchImpl: async () => {
        throw new TypeError("offline");
      },
    });
    const mod = await loadWith({ exports: ["serveNavigation", "SHELL_CACHE"] });
    const cache = await caches.open(mod.SHELL_CACHE);
    await cache.put("/", new Response("STALE SHELL"));

    const response = await mod.serveNavigation(navEvent());
    assert.equal(
      await response.text(),
      "STALE SHELL",
      "offline during an update still gets the app, not an error",
    );
  });

  test("serves the cached shell immediately when no update is waiting", async () => {
    // The steady state must stay instant: no network in the critical path.
    let fetches = 0;
    const { caches } = withGlobals({
      registration: { waiting: null, installing: null, addEventListener() {} },
      fetchImpl: async () => {
        fetches += 1;
        return new Response("FRESH SHELL", { status: 200 });
      },
    });
    const mod = await loadWith({ exports: ["serveNavigation", "SHELL_CACHE"] });
    const cache = await caches.open(mod.SHELL_CACHE);
    await cache.put("/", new Response("STALE SHELL"));

    const response = await mod.serveNavigation(navEvent());
    assert.equal(
      await response.text(),
      "STALE SHELL",
      "the normal path serves its sealed generation",
    );
  });
});

describe("immutable generation caches", () => {
  const navEvent = (pending) => ({
    url: "https://tonk.test/",
    waitUntil: (promise) => pending.push(Promise.resolve(promise)),
  });

  test("a waiting successor never reads or rewrites the outgoing generation shell from the network", async () => {
    const pending = [];
    let fetches = 0;
    const { caches } = withGlobals({
      registration: { waiting: {}, installing: null, addEventListener() {} },
      fetchImpl: async (input) => {
        if (input === "/") fetches += 1;
        return new Response("NEW GENERATION", { status: 200 });
      },
    });
    const mod = await loadWith({ exports: ["serveNavigation", "SHELL_CACHE"] });
    const cache = await caches.open(mod.SHELL_CACHE);
    await cache.put("/", new Response("OLD GENERATION"));
    cache.resetMutations();

    const response = await mod.serveNavigation(navEvent(pending));
    await Promise.all(pending);

    assert.equal(await response.text(), "OLD GENERATION");
    assert.equal(fetches, 0);
    assert.deepEqual(
      cache.mutations,
      [],
      "the outgoing worker must leave its sealed cache byte-for-byte unchanged",
    );
    assert.equal(await (await cache.match("/")).text(), "OLD GENERATION");
  });

  test("ordinary navigation never revalidates or prunes a retained generation", async () => {
    const pending = [];
    let fetches = 0;
    const { caches } = withGlobals({
      registration: { waiting: null, installing: null, addEventListener() {} },
      fetchImpl: async () => {
        fetches += 1;
        return new Response("NEW GENERATION", { status: 200 });
      },
    });
    const mod = await loadWith({ exports: ["serveNavigation", "SHELL_CACHE"] });
    const cache = await caches.open(mod.SHELL_CACHE);
    await cache.put("/", new Response("OLD GENERATION"));
    await cache.put("https://tonk.test/old-hash.js", new Response("old asset"));
    cache.resetMutations();

    const response = await mod.serveNavigation(navEvent(pending));
    await Promise.all(pending);

    assert.equal(await response.text(), "OLD GENERATION");
    assert.equal(fetches, 0, "a sealed generation has nothing to revalidate");
    assert.deepEqual(cache.mutations, [], "no old entry may be overwritten or deleted");
  });

  test("Rust bundled assets read their sealed library generation offline", async () => {
    let fetches = 0;
    const { caches } = withGlobals({ fetchImpl: async () => {
      fetches++;
      throw new TypeError("offline");
    }});
    const mod = await loadWith({ exports: ["SHELL_CACHE"] });
    const cache = await caches.open(mod.SHELL_CACHE);
    for (const path of ["/library/core.clj", "/library/welcome-image.webp"]) {
      await cache.put("https://tonk.test" + path, new Response("retained bytes"));
      assert.equal(await (await self.tonkBundledAsset(path)).text(), "retained bytes");
    }
    assert.equal(fetches, 0);
    const absent = await self.tonkBundledAsset("/library/missing.clj");
    assert.equal(absent.status, 503);
    for (const path of ["/api/profile", "/library/../api/profile", "//evil.test/file", "/library/seed?other"]) {
      await assert.rejects(self.tonkBundledAsset(path), /invalid bundled library path/);
    }
  });

  test("cached static assets stay byte-for-byte immutable online and offline", async () => {
    for (const online of [true, false]) {
      const pending = [];
      let fetches = 0;
      const { caches } = withGlobals({
        fetchImpl: async () => {
          fetches += 1;
          if (!online) throw new TypeError("offline");
          return new Response("new asset", { status: 200 });
        },
      });
      const mod = await loadWith({ exports: ["serveAsset", "SHELL_CACHE"] });
      const cache = await caches.open(mod.SHELL_CACHE);
      const request = { url: "https://tonk.test/app-old.js" };
      await cache.put(request, new Response("old asset"));
      cache.resetMutations();

      const response = await mod.serveAsset({
        request,
        waitUntil: (promise) => pending.push(Promise.resolve(promise)),
      });
      await Promise.all(pending);

      assert.equal(await response.text(), "old asset");
      assert.equal(fetches, 0, "a retained asset is never refreshed from the live deployment");
      assert.deepEqual(cache.mutations, []);
    }
  });

  test("production cache-bypass flags cannot escape the sealed generation", async () => {
    const request = {
      method: "GET",
      mode: "cors",
      cache: "no-store",
      url: "https://tonk.test/tonk-prose/tonk-prose-editor.js",
    };
    withGlobals();
    const retained = await loadWith({
      buildId: "retained-production-build",
      assetPaths: ["/", "/tonk-prose/tonk-prose-editor.js"],
      exports: ["isShellCacheable"],
    });
    assert.equal(
      retained.isShellCacheable(request, "/tonk-prose/tonk-prose-editor.js"),
      true,
      "a caller cannot force an old production controller to accept live stable-name bytes",
    );

    withGlobals();
    const development = await loadWith({
      buildId: "dev",
      exports: ["isShellCacheable"],
    });
    assert.equal(
      development.isShellCacheable(request, "/tonk-prose/tonk-prose-editor.js"),
      false,
      "the unstamped Trunk hot-reload client still needs explicit live reads",
    );
  });

  test("a missing retained asset accepts only verified same-generation bytes", async () => {
    const buildId = "retained-build";
    const path = "/missing-old.js";
    const bytes = utf8("retained asset");
    const hash = await sha256Hex(bytes);
    const manifest = JSON.stringify({
      version: 1,
      build: buildId,
      assets: { "/": "0".repeat(64), [path]: hash },
    });
    const fetches = [];
    const { caches } = withGlobals({
      fetchImpl: async (input) => {
        const url = new URL(typeof input === "string" ? input : input.url);
        fetches.push(url.pathname);
        if (url.pathname === "/asset-manifest.json") {
          return new Response(manifest, { status: 200 });
        }
        if (url.pathname === path) return new Response(bytes, { status: 200 });
        return new Response("", { status: 404 });
      },
    });
    const mod = await loadWith({
      buildId,
      assetPaths: ["/", path],
      exports: ["serveAsset", "SHELL_CACHE", "WORKER_CACHE"],
    });

    const response = await mod.serveAsset({
      request: { url: `https://tonk.test${path}?v=2` },
    });
    assert.equal(await response.text(), "retained asset");
    assert.deepEqual(fetches, ["/asset-manifest.json", path]);
    assert.equal(caches.caches.has(mod.SHELL_CACHE), false);
    assert.equal(caches.caches.has(mod.WORKER_CACHE), false);
  });

  test("a missing retained asset fails closed offline or on a hash mismatch", async () => {
    for (const failure of ["offline", "mismatch"]) {
      const buildId = `retained-${failure}`;
      const path = "/missing-old.js";
      const manifest = JSON.stringify({
        version: 1,
        build: buildId,
        assets: { "/": "0".repeat(64), [path]: "1".repeat(64) },
      });
      const { caches } = withGlobals({
        fetchImpl: async (input) => {
          if (failure === "offline") throw new TypeError("offline");
          const url = new URL(typeof input === "string" ? input : input.url);
          return url.pathname === "/asset-manifest.json"
            ? new Response(manifest, { status: 200 })
            : new Response("wrong bytes", { status: 200 });
        },
      });
      const mod = await loadWith({
        buildId,
        assetPaths: ["/", path],
        exports: ["serveAsset", "SHELL_CACHE", "WORKER_CACHE"],
      });

      const response = await mod.serveAsset({
        request: { url: `https://tonk.test${path}` },
      });
      assert.equal(response.status, 503);
      assert.match(await response.text(), /retained Tonk version.*reload/i);
      assert.equal(caches.caches.has(mod.SHELL_CACHE), false);
      assert.equal(caches.caches.has(mod.WORKER_CACHE), false);
    }
  });

  test("an evicted shell fails closed instead of loading a new generation under the old controller", async () => {
    for (const waiting of [null, {}]) {
      const fetches = [];
      withGlobals({
        registration: { waiting, installing: null, addEventListener() {} },
        fetchImpl: async (input) => {
          fetches.push(new URL(typeof input === "string" ? input : input.url).pathname);
          return new Response("LIVE SHELL", { status: 200 });
        },
      });
      const { caches } = globalThis;
      const mod = await loadWith({ exports: ["serveNavigation", "SHELL_CACHE"] });

      const response = await mod.serveNavigation({
        url: "https://tonk.test/",
        waitUntil() {},
      });

      assert.equal(response.status, 503);
      const html = await response.text();
      assert.match(html, /checking for a recoverable Tonk version/i);
      assert.match(html, /registration\.update\(\)/);
      assert.match(html, /controllerchange/);
      assert.doesNotMatch(html, /LIVE SHELL|<script[^>]+src=|worker\.js|tonk-ui/);
      assert.equal(response.headers.get("content-type"), "text/html; charset=utf-8");
      assert.equal(response.headers.get("cache-control"), "no-store");
      assert.match(response.headers.get("content-security-policy"), /default-src 'none'/);
      assert.equal(
        fetches.filter((path) => path === "/").length,
        0,
        "the navigation must not accept the live stable-name shell",
      );
      assert.equal(
        caches.caches.has(mod.SHELL_CACHE),
        false,
        "an eviction miss must not recreate an empty retained shell cache",
      );
    }
  });

  test("the Rust miss path cannot populate or revalidate a generation cache", () => {
    const cache = readFileSync(CACHE_RS_PATH, "utf8");
    assert.doesNotMatch(
      cache,
      /open_cache|\.open\(/,
      "a runtime read must not recreate an evicted TONK_SHELL cache",
    );
    assert.doesNotMatch(
      cache,
      /put_with_request|async fn revalidate|spawn_local/,
      "old workers must never write current deployment bytes into their generation",
    );
    assert.doesNotMatch(
      cache,
      /sw_fetch|network request on a miss|may work online/,
      "a complete retained generation must not accept live stable-name bytes on an eviction miss",
    );
    assert.match(
      cache,
      /set_status\(503\)/,
      "the Rust-side miss must return the same coherent retained-generation failure",
    );
  });
});

describe("session overlay handoff", () => {
  const CACHE = "TONK_OVERLAY_HANDOFF";
  const SNAPSHOT = "/__tonk/overlay-handoff";
  const PENDING = "/__tonk/overlay-handoff-pending";
  const settled = (promises) => {
    let done = false;
    Promise.all(promises).then(() => { done = true; });
    return () => done;
  };
  const turns = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

  test("activation holds for an announced predecessor snapshot", async () => {
    const { self, caches } = withGlobals();
    await loadWith({});
    const handoff = await caches.open(CACHE);
    await handoff.put(PENDING, new Response("announced"));

    const pending = [];
    self.onactivate({ waitUntil: (promise) => pending.push(promise) });
    const done = settled(pending);
    await turns(150);
    assert.equal(done(), false, "activation must wait for the snapshot");

    await handoff.put(SNAPSHOT, new Response(new Uint8Array([1])));
    await Promise.all(pending);
    assert.equal(await handoff.match(PENDING), undefined, "the announcement is consumed");
    assert.ok(await handoff.match(SNAPSHOT), "the snapshot is left for the Rust worker to take");
  });

  test("activation without an announcement does not wait", async () => {
    const { self } = withGlobals();
    await loadWith({});
    const pending = [];
    self.onactivate({ waitUntil: (promise) => pending.push(promise) });
    const done = settled(pending);
    await turns(50);
    assert.equal(done(), true);
  });

  test("a predecessor that never writes its snapshot stalls activation only briefly", async () => {
    const { self, caches } = withGlobals();
    await loadWith({});
    await (await caches.open(CACHE)).put(PENDING, new Response("announced"));
    const started = Date.now();
    const pending = [];
    self.onactivate({ waitUntil: (promise) => pending.push(promise) });
    await Promise.all(pending);
    const waited = Date.now() - started;
    assert.ok(waited >= 900 && waited < 3_000, `waited ${waited}ms`);
    assert.equal(await (await caches.open(CACHE)).match(PENDING), undefined);
  });

  test("the incumbent announces while a successor installs and withdraws if it fails", async () => {
    const listeners = new Map();
    const candidateListeners = new Map();
    const candidate = {
      state: "installing",
      addEventListener: (type, fn) => candidateListeners.set(type, fn),
      removeEventListener: () => {},
    };
    const registration = {
      active: null,
      waiting: null,
      installing: null,
      addEventListener: (type, fn) => listeners.set(type, fn),
    };
    const { self, caches } = withGlobals({ registration });
    registration.active = self.serviceWorker;
    await loadWith({});
    await (await caches.open(CACHE)).put(SNAPSHOT, new Response("left over"));

    registration.installing = candidate;
    listeners.get("updatefound")();
    await turns(20);
    const handoff = await caches.open(CACHE);
    assert.ok(await handoff.match(PENDING), "the incumbent announces the handoff");
    assert.equal(await handoff.match(SNAPSHOT), undefined, "a leftover snapshot is dropped");

    candidate.state = "redundant";
    candidateListeners.get("statechange")();
    await turns(20);
    assert.equal(await handoff.match(PENDING), undefined, "a failed successor withdraws it");
  });

  /** An exclusive Web Lock manager, shared by every worker of an origin. */
  function fakeLocks() {
    const held = new Map();
    return {
      async request(name, callback) {
        while (held.has(name)) await held.get(name);
        let free;
        held.set(name, new Promise((resolve) => { free = resolve; }));
        try {
          return await callback();
        } finally {
          held.delete(name);
          free();
        }
      },
    };
  }

  test("with Web Locks, activation waits for the predecessor however long it takes", async () => {
    const { self, caches } = withGlobals();
    const locks = fakeLocks();
    self.navigator = { locks };
    await loadWith({});
    // The predecessor holds the lock across a retirement slower than the
    // polling fallback's bound, as one queued behind a state writer is.
    let release;
    const holding = new Promise((resolve) => {
      locks.request("tonk-overlay-handoff", () => {
        resolve();
        return new Promise((done) => { release = done; });
      });
    });
    await holding;
    const handoff = await caches.open(CACHE);
    await handoff.put(PENDING, new Response("announced"));

    const pending = [];
    self.onactivate({ waitUntil: (promise) => pending.push(promise) });
    const done = settled(pending);
    await turns(1_500);
    assert.equal(done(), false, "activation must wait for the predecessor's lock, not a clock");

    await handoff.put(SNAPSHOT, new Response(new Uint8Array([1])));
    release();
    await Promise.all(pending);
    assert.equal(await handoff.match(PENDING), undefined, "the announcement is consumed");
    assert.ok(await handoff.match(SNAPSHOT), "the snapshot is left for the Rust worker to take");
  });

  test("with Web Locks, an announcement no live predecessor holds does not wait", async () => {
    const { self, caches } = withGlobals();
    self.navigator = { locks: fakeLocks() };
    await loadWith({});
    await (await caches.open(CACHE)).put(PENDING, new Response("announced"));
    const pending = [];
    self.onactivate({ waitUntil: (promise) => pending.push(promise) });
    const done = settled(pending);
    await turns(50);
    assert.equal(done(), true, "a predecessor that died released its lock");
  });

  test("the incumbent holds the lock from its announcement until its snapshot is written", async () => {
    const listeners = new Map();
    const candidateListeners = new Map();
    const candidate = {
      state: "installing",
      addEventListener: (type, fn) => candidateListeners.set(type, fn),
      removeEventListener: () => {},
    };
    const registration = {
      active: null,
      waiting: null,
      installing: null,
      addEventListener: (type, fn) => listeners.set(type, fn),
    };
    const { self, caches } = withGlobals({
      registration,
      fetchImpl: async () => new Response(new Uint8Array([0])),
    });
    const locks = fakeLocks();
    self.navigator = { locks };
    registration.active = self.serviceWorker;
    // Retirement writes the snapshot well after the old polling bound.
    await loadWith({
      wasmHash: "dev",
      activateSource: `async () => ({
        onupdatefound: async () => {
          await new Promise(resolve => setTimeout(resolve, 1_200));
          await (await caches.open("${CACHE}")).put("${SNAPSHOT}", new Response("snapshot"));
        },
      })`,
    });

    registration.installing = candidate;
    listeners.get("updatefound")();
    await turns(20);
    const handoff = await caches.open(CACHE);
    assert.ok(await handoff.match(PENDING), "the incumbent announces the handoff");

    candidate.state = "installed";
    candidateListeners.get("statechange")();
    let snapshotWhenGranted = "not granted";
    await locks.request("tonk-overlay-handoff", async () => {
      snapshotWhenGranted = await (await handoff.match(SNAPSHOT))?.text();
    });
    assert.equal(snapshotWhenGranted, "snapshot", "the lock frees only once the snapshot is written");
  });
});

describe("the failure page", () => {
  test("offers only a retry on the first failures", async () => {
    // A transient failure (storage settling, a boot race) should not
    // push the user at a destructive reset.
    withGlobals();
    const mod = await loadWith({ exports: ["failurePage", "workerHealth"] });
    mod.workerHealth.state = "failed";
    mod.workerHealth.error = "boom";
    mod.workerHealth.attempts = 1;

    const html = await mod.failurePage().text();
    assert.match(html, /Try again/);
    assert.ok(!/Reset and reload/.test(html), "no reset ladder yet");
  });

  test("keeps repeated-failure recovery non-destructive", async () => {
    withGlobals();
    const mod = await loadWith({ exports: ["failurePage", "workerHealth"] });
    mod.workerHealth.state = "failed";
    mod.workerHealth.error = "boom";
    mod.workerHealth.attempts = 5;

    const html = await mod.failurePage().text();
    assert.match(html, /Try again/);
    assert.match(html, /check for update|reload/i);
    assert.doesNotMatch(html, /Reset and reload|unregister|caches\.delete|getRegistrations/);
  });

  test("asks for an update when a newer version moved this browser's data", async () => {
    withGlobals();
    const mod = await loadWith({ exports: ["failurePage", "workerHealth"] });
    mod.workerHealth.state = "failed";
    mod.workerHealth.error = "failed to open profile 'default': State error: This head needs " +
      "format level 1, and this release reads up to level 0; upgrade dialog to read it";
    mod.workerHealth.attempts = 1;

    const html = await mod.failurePage().text();
    assert.match(html, /This app needs an update/);
    assert.match(html, /id="update"/);
    assert.doesNotMatch(html, /upgrade dialog|failed to start|Try again<\/button>/);

    // An ordinary failure must not send anyone to an update.
    mod.workerHealth.error = "failed to open profile 'default': storage unavailable";
    assert.doesNotMatch(await mod.failurePage().text(), /needs an update/);
  });

  test("escapes the error text", async () => {
    withGlobals();
    const mod = await loadWith({ exports: ["failurePage", "workerHealth"] });
    mod.workerHealth.state = "failed";
    mod.workerHealth.error = "<img src=x onerror=alert(1)>";
    mod.workerHealth.attempts = 1;

    const html = await mod.failurePage().text();
    assert.ok(
      !html.includes("<img src=x"),
      "an error string must not become markup on the failure page",
    );
    assert.match(html, /&lt;img/);
  });

});

describe("retiring on a waiting successor", () => {
  // Finding 2 again, from the angle the first fix missed. `updatefound`
  // is an EVENT, and a service worker is killed and restarted
  // constantly — so the event fires into a dead worker whenever the
  // successor installs while this one is asleep. Worse, a worker
  // holding an open SSE stream is never killed (the stream keeps it
  // alive), so it also never restarts to notice. Both gaps leave the
  // successor stuck in `waiting` with reloads landing on the old active
  // worker: the "waiting to activate" state that never clears.

  test("checks the registration at startup, not just on the event", () => {
    // The registration is durable where the event is not.
    const swSource = readFileSync(SW_PATH, "utf8");
    const beforeListener = swSource.slice(
      0,
      swSource.indexOf('addEventListener?.("updatefound"'),
    );
    assert.match(
      beforeListener,
      /if \(self\.registration\.waiting\)/,
      "a worker that slept through updatefound must still notice at startup",
    );
  });

  test("also checks on the fetch path", () => {
    // A worker pinned by its own streams never restarts, so startup
    // alone is not enough; fetches are its only remaining contact.
    const swSource = readFileSync(SW_PATH, "utf8");
    const onfetch = swSource.slice(swSource.indexOf("self.onfetch = event =>"));
    assert.match(
      onfetch,
      /retireIfSuperseded\(event\)/,
      "the fetch path must check too — a stream-pinned worker never restarts",
    );
  });

  test("declares its state before every use", () => {
    // A `let` read before its declaration is a runtime TDZ error, not a
    // hoist — and `node --check` does not catch it, exactly like the
    // cross-module `isRevoked` bug.
    const swSource = readFileSync(SW_PATH, "utf8");
    const decl = swSource.indexOf("let retired = false;");
    assert.ok(decl > 0, "expected a `retired` declaration");
    const firstUse = swSource.search(/\bretired\s*=\s*true|\bif \(retired\b/);
    assert.ok(
      firstUse > decl,
      "`retired` is used before it is declared — a TDZ error at runtime",
    );
  });
});

test("foreground guests and offline fill share downloads and resume verified partials after restart", async () => {
  const buildId = "shared-downloads";
  const bodies = { "/": "root", "/guest.wasm": "guest bytes", "/late.js": "late" };
  const assets = Object.fromEntries(await Promise.all(Object.entries(bodies).map(async ([p, b]) => [p, await sha256Hex(utf8(b))])));
  const manifestText = JSON.stringify({ version: 1, build: buildId, assets });
  const counts = new Map();
  let failLate = true;
  const { caches } = withGlobals({ fetchImpl: async input => {
    const path = new URL(input).pathname;
    counts.set(path, (counts.get(path) ?? 0) + 1);
    if (path === "/asset-manifest.json") return new Response(manifestText);
    if (path === "/late.js" && failLate) throw new Error("interrupted download");
    return new Response(bodies[path]);
  } });
  const options = { buildId, assetManifestHash: await sha256Hex(utf8(manifestText)), exports: ["fetchVerifiedRetainedAsset", "fetchVerifiedAssets", "fetchVerifiedAssetManifest", "DOWNLOAD_CACHE", "SHELL_CACHE"] };
  let mod = await loadWith(options);
  const [a, b, entries] = await Promise.all([
    mod.fetchVerifiedRetainedAsset("/guest.wasm"),
    mod.fetchVerifiedRetainedAsset("/guest.wasm"),
    mod.fetchVerifiedAssetManifest(),
    mod.fetchVerifiedAssets([["/guest.wasm", assets["/guest.wasm"]]]),
  ]);
  assert.equal(await a.text(), bodies["/guest.wasm"]);
  assert.equal(await b.text(), bodies["/guest.wasm"]);
  assert.equal(counts.get("/asset-manifest.json"), 1);
  assert.equal(counts.get("/guest.wasm"), 1);
  await assert.rejects(mod.fetchVerifiedAssets(entries), /interrupted download/);
  // Successful loops may finish after another loop rejects.
  await mod.fetchVerifiedRetainedAsset("/");
  assert.equal(await caches.match("/", { cacheName: mod.SHELL_CACHE }), undefined);
  failLate = false;
  mod = await loadWith(options);
  await mod.fetchVerifiedAssets(await mod.fetchVerifiedAssetManifest());
  assert.equal(counts.get("/guest.wasm"), 1);
  assert.equal(counts.get("/"), 1);
  assert.equal(counts.get("/late.js"), 2);
  const partial = await caches.open(mod.DOWNLOAD_CACHE);
  await partial.put("https://tonk.test/guest.wasm", new Response("corrupt"));
  assert.equal(await (await mod.fetchVerifiedRetainedAsset("/guest.wasm")).text(), bodies["/guest.wasm"]);
  assert.equal(counts.get("/guest.wasm"), 2);
 });

test("the install takes what the page just loaded, and only the file its hash names", async () => {
  const buildId = "page-copies";
  const bodies = { "/": "root", "/look.css": "new look", "/font.woff2": "font", "/late.js": "late" };
  const assets = Object.fromEntries(await Promise.all(Object.entries(bodies).map(async ([p, b]) => [p, await sha256Hex(utf8(b))])));
  const manifestText = JSON.stringify({ version: 1, build: buildId, assets });
  const asked = [];
  withGlobals({
    httpCache: { "/font.woff2": "font", "/look.css": "the look of another build", "/asset-manifest.json": "old" },
    fetchImpl: async (input, init) => {
      const path = new URL(input).pathname;
      asked.push([path, init?.cache]);
      return new Response(path === "/asset-manifest.json" ? manifestText : bodies[path]);
    },
  });
  const mod = await loadWith({ buildId, assetManifestHash: await sha256Hex(utf8(manifestText)), exports: ["fetchVerifiedAssets", "fetchVerifiedAssetManifest"] });
  const installed = await mod.fetchVerifiedAssets(await mod.fetchVerifiedAssetManifest());
  const texts = await Promise.all(installed.map(async ({ path, response }) => [path, await response.text()]));
  assert.deepEqual(Object.fromEntries(texts), bodies);
  assert.deepEqual(asked.sort(), [
    ["/", "no-store"], ["/asset-manifest.json", "no-store"], ["/late.js", "no-store"], ["/look.css", "no-store"],
  ]);
});

test("failed manifest verification is shared and retryable", async () => {
  const buildId = "manifest-retry";
  const manifest = JSON.stringify({ version: 1, build: buildId, assets: { "/": await sha256Hex(utf8("root")) } });
  let valid = false;
  let requests = 0;
  withGlobals({ fetchImpl: async () => { requests++; return new Response(valid ? manifest : "bad"); } });
  const mod = await loadWith({ buildId, assetManifestHash: await sha256Hex(utf8(manifest)), exports: ["fetchVerifiedAssetManifest"] });
  const results = await Promise.allSettled([mod.fetchVerifiedAssetManifest(), mod.fetchVerifiedAssetManifest()]);
  assert.ok(results.every(result => result.status === "rejected"));
  assert.equal(requests, 1);
  valid = true;
  await mod.fetchVerifiedAssetManifest();
  await mod.fetchVerifiedAssetManifest();
  assert.equal(requests, 2);
 });

test("optional download retention failure does not break verified foreground loading", async () => {
  const body = "verified online bytes";
  const { caches } = withGlobals({ fetchImpl: async () => new Response(body) });
  caches.open = async () => { throw new Error("quota exceeded"); };
  const mod = await loadWith({ exports: ["sharedVerifiedAsset"] });
  assert.equal(await (await mod.sharedVerifiedAsset("/", await sha256Hex(utf8(body)))).text(), body);
});

describe("navigation before the offline copy is adopted", () => {
  async function rootFixture(buildId) {
    const root = "<!doctype html><title>root</title>";
    const manifestText = JSON.stringify({
      version: 1,
      build: buildId,
      assets: { "/": await sha256Hex(utf8(root)) },
    });
    return { root, manifestText, manifestHash: await sha256Hex(utf8(manifestText)) };
  }

  test("a restarted worker serves a page it already downloaded without the network", async () => {
    const buildId = "nav-restart";
    const { root, manifestText, manifestHash } = await rootFixture(buildId);
    let stalled = false;
    withGlobals({
      fetchImpl: async input => {
        if (stalled) return new Promise(() => {});
        const path = new URL(input).pathname;
        if (path === "/asset-manifest.json") return new Response(manifestText);
        if (path === "/") return new Response(root);
        return new Response("", { status: 404 });
      },
    });
    const options = { buildId, assetManifestHash: manifestHash, assetPaths: ["/"], exports: ["serveNavigation"] };
    let mod = await loadWith(options);
    assert.equal(await (await mod.serveNavigation()).text(), root);

    stalled = true;
    mod = await loadWith(options);
    const response = await Promise.race([
      mod.serveNavigation(),
      new Promise(resolve => setTimeout(() => resolve(null), 500)),
    ]);
    assert.ok(response, "navigation waited on a stalled network for bytes it already had");
    assert.equal(await response.text(), root);
  });

  test("a page the worker never downloaded does not wait forever on a stalled network", async () => {
    const buildId = "nav-stall";
    const { manifestHash } = await rootFixture(buildId);
    withGlobals({ fetchImpl: () => new Promise(() => {}) });
    const mod = await loadWith({
      buildId,
      assetManifestHash: manifestHash,
      assetPaths: ["/"],
      navigationNetworkMs: 50,
      exports: ["serveNavigation"],
    });
    const response = await Promise.race([
      mod.serveNavigation(),
      new Promise(resolve => setTimeout(() => resolve(null), 1_000)),
    ]);
    assert.ok(response, "navigation never answered");
    assert.match(await response.text(), /Checking for a recoverable Tonk version/);
  });

  test("a development build never answers from a retained manifest", async () => {
    let manifest = JSON.stringify({ version: 1, build: "dev-nav", assets: { "/": "0".repeat(64) } });
    let requests = 0;
    withGlobals({
      fetchImpl: async () => {
        requests++;
        return new Response(manifest);
      },
    });
    const options = { buildId: "dev-nav", exports: ["fetchVerifiedAssetManifest"] };
    await (await loadWith(options)).fetchVerifiedAssetManifest();
    manifest = JSON.stringify({ version: 1, build: "dev-nav", assets: { "/": "0".repeat(64), "/new.js": "1".repeat(64) } });
    const entries = await (await loadWith(options)).fetchVerifiedAssetManifest();
    assert.equal(requests, 2);
    assert.equal(entries.length, 2);
  });
});

describe("a worker in two files", () => {
  const MAIN = utf8("the code of a first page");
  const REST = utf8("the rest of the code");
  const FRONT = { url: "https://tonk.test/", frameType: "top-level" };

  /** A browser's first visit to `url`; `databases` is what it held before. */
  async function visit({ url = FRONT.url, databases = [], rest = () => new Response(REST) } = {}) {
    const asked = [];
    const moved = [];
    const served = [];
    const glue = wasmGlue(MAIN);
    let complete = false;
    const env = withGlobals({
      registration: {
        active: null, waiting: null, installing: null, addEventListener() {},
        unregister: async () => { moved.push("unregistered"); },
        update: async () => { moved.push("updated"); },
      },
      fetchImpl: async (input, init) => {
        // As a browser does, refuse options that are of no use to a fetch.
        const { pathname } = new URL(new Request(input, init).url);
        asked.push(pathname);
        if (pathname === "/worker_bg.wasm") return new Response(MAIN);
        if (pathname === "/worker_rest.wasm") return rest(init?.signal);
        return new Response("", { status: 404 });
      },
    });
    const page = { ...FRONT, url, navigate: async (to) => { moved.push(to); } };
    env.self.clients.matchAll = async () => [page];
    globalThis.indexedDB = { databases: async () => databases };
    globalThis.__restGlue = {
      onMissingCode: (report) => { globalThis.__missing = report; },
      completeWith: async (source) => {
        const bytes = source instanceof Response ? await source.arrayBuffer() : source;
        assert.deepEqual(Buffer.from(bytes), Buffer.from(REST));
        complete = true;
      },
    };
    globalThis.__served = (request) => {
      served.push([new URL(request.url).pathname, complete]);
      return new Response("served");
    };
    const mod = await loadWith({
      buildId: "two",
      wasmHash: (await sha256Hex(MAIN)).slice(0, 16),
      restHash: (await sha256Hex(REST)).slice(0, 16),
      initSource: glue.initSource,
      activateSource: "async () => ({ onfetch: async event => globalThis.__served(event.request) })",
      exports: ["rustFetch", "installWorkerRuntime", "healthResponse", "startWorker", "RUNTIME_CACHE", "retireActiveIncumbent"],
    });
    const send = (path, body) => mod.rustFetch({
      request: new Request(new URL(path, "https://tonk.test"),
        body === undefined ? {} : { method: "POST", body: JSON.stringify(body) }),
    });
    const loaded = () => send("/api/repository/profile:tonk/branch/main/query", {});
    const health = async () => (await mod.healthResponse().json()).rest;
    return { mod, env, asked, moved, served, send, loaded, health };
  }
  const EDIT = "/api/repository/profile:tonk/branch/main/transact";
  const PRESS = { invoke: { command: ":tonk/create-space", record: { name: "First" } } };
  const LOAD = { invoke: { command: ":tonk/load", record: { path: "/" }, this: "site:1" } };

  test("a first visit to the front page starts on the first file", async () => {
    const { mod, asked, served, send, loaded, health } = await visit();
    await mod.installWorkerRuntime();
    await loaded();
    await send(EDIT, LOAD);
    assert.deepEqual(asked, ["/worker_bg.wasm"]);
    assert.deepEqual(served.map(([, complete]) => complete), [false, false]);
    assert.equal(await health(), "waiting");
  });

  test("an edit waits for the second file and then runs", async () => {
    let arrive;
    const late = new Promise((resolve) => { arrive = resolve; });
    const { mod, served, send, loaded, health } = await visit({ rest: () => late });
    await mod.installWorkerRuntime();
    await loaded();
    const pressed = send(EDIT, PRESS);
    await new Promise((resolve) => setTimeout(resolve, 20));
    assert.equal(served.length, 1, "the edit reached a worker without all of its code");
    arrive(new Response(REST));
    assert.equal((await pressed).status, 200);
    assert.deepEqual(served.at(-1), [EDIT, true]);
    assert.equal(await health(), "here");
  });

  test("an edit says that nothing was changed when the second file fails, and runs when asked again", async () => {
    let down = true;
    const { mod, env, served, send, loaded } = await visit({
      rest: () => down ? new Response("", { status: 503 }) : new Response(REST),
    });
    await mod.installWorkerRuntime();
    await loaded();
    const refused = await send(EDIT, PRESS);
    assert.equal(refused.status, 503);
    assert.equal((await refused.json()).error.kind, "worker-incomplete");
    assert.equal(served.length, 1);
    down = false;
    assert.equal((await send(EDIT, PRESS)).status, 200);
    const pinned = await env.caches.match(
      "https://tonk.test/worker_rest.wasm", { cacheName: mod.RUNTIME_CACHE });
    assert.ok(pinned, "the next start would download it again");
  });

  test("a second file of another build is refused, and that build asked for", async () => {
    const { mod, moved, served, send, loaded } = await visit({ rest: () => new Response("another build") });
    await mod.installWorkerRuntime();
    await loaded();
    assert.equal((await send(EDIT, PRESS)).status, 503);
    assert.equal(served.length, 1);
    assert.deepEqual(moved, ["updated"]);
  });

  for (const [name, options] of [
    ["a browser that holds something", { databases: [{ name: "tonk" }] }],
    ["a page other than the front page", { url: "https://tonk.test/join#secret" }],
  ]) {
    test(`${name} gets both files before anything is answered`, async () => {
      const { mod, asked, served, loaded, health } = await visit(options);
      await mod.installWorkerRuntime();
      assert.deepEqual(asked.sort(), ["/worker_bg.wasm", "/worker_rest.wasm"]);
      await loaded();
      assert.deepEqual(served.map(([, complete]) => complete), [true]);
      assert.equal(await health(), "here");
    });
  }

  test("a deploy during the first visit installs without waiting for the second file", async () => {
    let arrive;
    const late = new Promise((resolve) => { arrive = resolve; });
    const { mod, env, asked, served, loaded } = await visit({
      databases: [{ name: "tonk" }], rest: () => late,
    });
    env.self.registration.active = {};
    await mod.installWorkerRuntime();
    assert.deepEqual(asked, ["/worker_bg.wasm"]);
    const reading = loaded();
    await new Promise((resolve) => setTimeout(resolve, 20));
    assert.equal(served.length, 0, "a page with data was read by a worker without all of its code");
    arrive(new Response(REST));
    assert.equal((await reading).status, 200);
    assert.deepEqual(served.map(([, complete]) => complete), [true]);
  });

  test("an installed successor ends the wait for the second file, and the edit is refused", async () => {
    let download;
    const { mod, env, served, send, loaded } = await visit({
      rest: (signal) => { download = signal; return new Promise(() => {}); },
    });
    await mod.installWorkerRuntime();
    await loaded();
    const pressed = send(EDIT, PRESS);
    env.self.registration.active = env.self.serviceWorker = {};
    void mod.retireActiveIncumbent("a newer worker installed successfully").catch(() => {});
    const refused = await pressed;
    assert.ok(download.aborted, "the download still takes its share of the line");
    assert.equal((await refused.json()).error.kind, "worker-incomplete");
    assert.equal(served.length, 1);
  });

  test("a worker that lacks code makes way for an installed successor without the second file", async () => {
    const { mod, env, moved, loaded } = await visit({ rest: () => new Promise(() => {}) });
    await mod.installWorkerRuntime();
    await loaded();
    globalThis.__missing(7);
    const { registration } = env.self;
    registration.active = env.self.serviceWorker = {};
    registration.waiting = {};
    await mod.retireActiveIncumbent("a newer worker installed successfully").catch(() => {});
    await new Promise((resolve) => setTimeout(resolve, 20));
    assert.deepEqual(moved.filter((to) => to !== "updated"), [FRONT.url]);
  });

  test("work that stops for missing code does not hold its event", async () => {
    const { mod } = await visit();
    await mod.installWorkerRuntime();
    globalThis.__served = () => new Response("served");
    const held = [];
    const event = {
      request: new Request("https://tonk.test/api/identify"),
      waitUntil: (work) => held.push(work),
    };
    await mod.rustFetch(event);
    event.waitUntil(new Promise(() => {}));
    globalThis.__missing(7);
    await held[0];
    await new Promise((resolve) => setTimeout(resolve, 20));
  });

  test("a successor whose second file is gone asks for the build that came", async () => {
    const { mod, env, moved, served, loaded } = await visit({
      databases: [{ name: "tonk" }], rest: () => new Response("", { status: 404 }),
    });
    env.self.registration.active = {};
    await mod.installWorkerRuntime();
    await assert.rejects(loaded());
    assert.equal(served.length, 0);
    assert.deepEqual(moved, ["updated"]);
  });

  test("code missing from the first file opens the page again with both, and answers no edit", async () => {
    const { mod, env, moved, served, send, loaded } = await visit();
    await mod.installWorkerRuntime();
    await loaded();
    globalThis.__missing(7);
    assert.equal((await send(EDIT, PRESS)).status, 503);
    assert.equal(served.length, 1, "an edit reached a worker that is given up");
    assert.deepEqual(moved.slice(0, 2), ["unregistered", FRONT.url]);
    assert.ok(await env.caches.match(
      "https://tonk.test/worker_rest.wasm", { cacheName: mod.RUNTIME_CACHE }));
  });
});

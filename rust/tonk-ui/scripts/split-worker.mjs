#!/usr/bin/env node
// Take the service worker's wasm apart: `worker_bg.wasm` keeps the code that
// draws a browser's first page, `worker_rest.wasm` gets the rest. Both share
// one memory and one function table, and `service_worker.js` brings the second
// file before anything else runs.
//
//   split-worker.mjs DIST
//
// Run it on a built site, before `stamp-service-worker.sh`. It opens the site a
// few times in a browser, each time a new one, on a copy whose worker notes
// which of its functions ran. That has to be done for each build: a list of
// names kept from an earlier one misses functions, as the compiler decides
// anew which of them stand on their own.
//
// Starts differ a little in what they run, so the small functions that recorded
// code calls stay in the first file too. Code that is missing from it all the
// same costs the visitor one reload, never an edit.
//
// CHROME, WASM_OPT_BIN and WASM_SPLIT_BIN name the programs it uses.
import { execFileSync, spawn } from "node:child_process";
import {
    copyFileSync, cpSync, existsSync, mkdtempSync, readFileSync, rmSync,
    statSync, writeFileSync,
} from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { dirname, extname, join, normalize } from "node:path";
import { fileURLToPath } from "node:url";

const wasmSplit = process.env.WASM_SPLIT_BIN ?? "wasm-split";
const wasmOpt = process.env.WASM_OPT_BIN ?? "wasm-opt";
const chrome = process.env.CHROME ?? "chromium";
const stamp = join(dirname(fileURLToPath(import.meta.url)), "stamp-service-worker.sh");

// The bytes up to which a function counts as small.
const SMALL = 1000;
// Browsers that open the site. Side by side they slow each other down, which
// changes the order things happen in, as a slower machine does.
const VISITS = 4;
// More of them, whose page is left this long after it began to load its views,
// and opened again. What a page leaves half done runs code of its own. They are
// told apart by the height of their window.
const HASTY_VISITS = [0, 300];
const HASTY_HEIGHT = 1000;
const VISIT_TIMEOUT_MS = 60_000;
// How long a page that is drawn is recorded for. What it still does by itself
// must not find its code missing either.
const QUIET_MS = 5_000;

// How long the worker then takes itself to be offline. Long enough for it to
// look whether there is something to sync, which it does once requests stop.
const OFFLINE_MS = 2_000;

const TYPES = {
    ".css": "text/css",
    ".html": "text/html",
    ".js": "text/javascript",
    ".json": "application/json",
    ".mjs": "text/javascript",
    ".svg": "image/svg+xml",
    ".wasm": "application/wasm",
};

/// Change one place in a file, which has to have it exactly once.
function replaceOnce(path, changes) {
    let text = readFileSync(path, "utf8");
    for (const [from, to] of changes) {
        if (text.split(from).length !== 2) {
            throw new Error(`split-worker: ${path} does not have one \`${from}\``);
        }
        text = text.replace(from, () => to);
    }
    writeFileSync(path, text);
}

/// The sizes of the functions a module defines.
function functionSizes(module) {
    let at = 8;
    const number = () => {
        let value = 0, shift = 0, byte;
        do {
            byte = module[at++];
            value += (byte & 127) * 2 ** shift;
            shift += 7;
        } while (byte & 128);
        return value;
    };
    const sizes = [];
    while (at < module.length) {
        const section = module[at++];
        const end = number() + at;
        if (section === 10) {
            for (let left = number(); left > 0; left--) {
                sizes.push(number());
                at += sizes.at(-1);
            }
        }
        at = end;
    }
    return sizes;
}

/// Which functions each function calls, by their place in the code section.
function callGraph(path) {
    const calls = new Map();
    const graph = execFileSync(wasmOpt, [path, "--print-call-graph", "-o", "/dev/null"], {
        encoding: "utf8", maxBuffer: 2 ** 30, stdio: ["ignore", "pipe", "inherit"],
    });
    for (const [, from, to] of graph.matchAll(/^\s*"(\d+)" -> "(\d+)"/gm)) {
        if (!calls.has(+from)) calls.set(+from, []);
        calls.get(+from).push(+to);
    }
    return calls;
}

/// A copy of the site whose worker notes what ran. The page is opened, left
/// still for a while and loaded again, as what a closed page leaves behind runs
/// code too. Then the worker is told that the network went, and that a successor
/// came, as a deploy does, and sends its notes.
///
/// Whether there is a network is told, not asked: a closed build environment has
/// none, and a worker that believes it is offline never syncs.
function instrumentedSite(dist, site) {
    cpSync(dist, site, { recursive: true });
    execFileSync("chmod", ["-R", "u+w", site]);
    execFileSync(wasmSplit, [
        "--instrument", join(dist, "worker_bg.wasm"), "-o", join(site, "worker_bg.wasm"),
    ], { stdio: "inherit" });
    replaceOnce(join(site, "worker.js"), [["export { initSync, __wbg_init as default };", `
const sendNotes = async () => {
    const room = 16;
    const at = wasm.memory.grow(room) * 65536;
    const length = wasm.__write_profile(at, room * 65536);
    await fetch("/__recorded", {
        method: "POST", body: new Uint8Array(wasm.memory.buffer, at, length).slice(),
    });
};
let recorded;
const { onfetch } = TonkServiceWorker.prototype;
TonkServiceWorker.prototype.onfetch = function (event) {
    recorded = this;
    return onfetch.call(this, event);
};
const wait = (time) => new Promise((resolve) => setTimeout(resolve, time));
let onLine = true;
Object.defineProperty(WorkerNavigator.prototype, "onLine", { get: () => onLine });
let pages = 0;
self.addEventListener("message", (event) => {
    if (event.data?.type !== "content-ready") return;
    pages += 1;
    event.source.postMessage({ type: "save-again" });
    event.waitUntil(wait(${QUIET_MS}).then(async () => {
        if (pages === 1) return event.source.postMessage({ type: "reload" });
        onLine = false;
        event.source.postMessage({ type: "save-again" });
        await wait(${OFFLINE_MS});
        void recorded.onupdatefound();
        await wait(500);
        await sendNotes();
    }));
});

export { initSync, __wbg_init as default };`]]);
    // A start saves the page that is open, and runs other code for it when a
    // view asked for that page before. Which comes first is chance, so it is
    // saved once more when every view is there.
    replaceOnce(join(site, "index.html"), [["</head>", `<script>
const { fetch: send } = window;
let load;
const haste = ${JSON.stringify(HASTY_VISITS)}[outerHeight - ${HASTY_HEIGHT}];
window.fetch = (...request) => {
    const asked = new Request(...request);
    if (asked.url.endsWith("/branch/main/transact")) load = asked.clone();
    if (load && haste !== undefined && !sessionStorage.hasty) {
        sessionStorage.hasty = "left";
        setTimeout(() => location.reload(), haste);
    }
    return send(asked);
};
navigator.serviceWorker.addEventListener("message", ({ data }) => {
    if (data?.type === "save-again") void send(load);
    if (data?.type === "reload") location.reload();
});
</script></head>`]]);
    execFileSync("sh", [stamp, site], { stdio: "ignore" });
}

/// Open the site in new browsers and return what their workers noted.
async function record(site, scratch) {
    const visit = async (number) => {
        const height = number < VISITS ? 800 : HASTY_HEIGHT + number - VISITS;
        let finish;
        const notes = new Promise((resolve) => { finish = resolve; });
        const server = createServer((request, response) => {
            const url = new URL(request.url, "http://localhost");
            if (url.pathname === "/__recorded") {
                const chunks = [];
                request.on("data", (chunk) => chunks.push(chunk));
                request.on("end", () => {
                    response.end();
                    finish(Buffer.concat(chunks));
                });
                return;
            }
            // What a deployment's own worker answers for a site nobody signed
            // in to, or what a browser does with its silence.
            if (/^\/(ucan|@|customer|api|\.well-known)(\/|$)/.test(url.pathname)) {
                response.writeHead(404).end();
                return;
            }
            let path = join(site, normalize(url.pathname));
            if (!existsSync(path) || statSync(path).isDirectory()) path = join(site, "index.html");
            response.writeHead(200, {
                "content-type": TYPES[extname(path)] ?? "application/octet-stream",
                "cache-control": "no-store",
            }).end(readFileSync(path));
        });
        await new Promise((resolve) => server.listen(0, "127.0.0.1", resolve));
        const browser = spawn(chrome, [
            "--headless=new", "--no-sandbox", "--no-first-run", "--disable-gpu",
            "--disable-dev-shm-usage", `--window-size=1200,${height}`, `--user-data-dir=${join(scratch, `browser-${number}`)}`,
            `http://localhost:${server.address().port}/`,
        ], { stdio: "ignore", detached: true, env: { ...process.env, HOME: scratch } });
        const gone = new Promise((resolve) => browser.on("close", resolve));
        let late;
        const failed = new Promise((_, reject) => {
            late = setTimeout(() => reject(new Error(`visit ${number} drew no page`)), VISIT_TIMEOUT_MS);
            browser.on("error", reject);
            browser.on("exit", (code) => reject(new Error(`the browser left with ${code}`)));
        });
        try {
            return await Promise.race([notes, failed]);
        } finally {
            clearTimeout(late);
            failed.catch(() => {});
            // Chrome is a group of processes, and all of them write.
            if (browser.pid) {
                try {
                    process.kill(-browser.pid, "SIGKILL");
                } catch {
                    // It left by itself.
                }
                await gone;
            }
            server.closeAllConnections();
            server.close();
        }
    };
    return Promise.all(Array.from({ length: VISITS + HASTY_VISITS.length }, (_, number) => visit(number)));
}

/// Let wasm-bindgen's glue load the module in two steps.
function patchGlue(path, table) {
    replaceOnce(path, [
        ['"./worker_bg.js": import0,', `"./worker_bg.js": import0,
        "placeholder.deferred": __deferred,`],
        ["export { initSync, __wbg_init as default };", `
// Calls of code that is in worker_rest.wasm, by its place in the shared table.
let __rest = false;
let __missing = () => {};
const __deferred = new Proxy({}, {
    get: (_, place) => (...args) => {
        if (__rest) return wasm.${table}.get(Number(place))(...args);
        __missing(Number(place));
        throw new Error(\`function \${String(place)} is not here yet\`);
    },
});
function onMissingCode(report) { __missing = report; }
async function completeWith(source) {
    const imports = { primary: wasm };
    if (source instanceof Response) await WebAssembly.instantiateStreaming(source, imports);
    else await WebAssembly.instantiate(source, imports);
    __rest = true;
}

export { initSync, __wbg_init as default, completeWith, onMissingCode };`],
    ]);
}

async function splitWorker(dist, scratch) {
    const whole = join(dist, "worker_bg.wasm");
    if (existsSync(join(dist, "worker_rest.wasm"))) {
        throw new Error(`split-worker: ${dist} is split already`);
    }
    const site = join(scratch, "site");
    instrumentedSite(dist, site);
    const visits = await record(site, scratch);

    const sizes = functionSizes(readFileSync(whole));
    const kept = new Set();
    const alone = [];
    for (const notes of visits) {
        const before = kept.size;
        // The notes are the module's hash, then for each function it defines
        // the time it first ran, or zero.
        for (let index = 0; index < sizes.length; index++) {
            if (notes.readUInt32LE(8 + 4 * index) !== 0) kept.add(index);
        }
        alone.push(kept.size - before);
    }
    const calls = callGraph(whole);
    // A set goes on to what is added while it is walked.
    for (const index of kept) {
        for (const callee of calls.get(index) ?? []) {
            if (sizes[callee] < SMALL) kept.add(callee);
        }
    }

    const later = join(scratch, "later");
    writeFileSync(later, sizes.map((_, index) => index).filter((index) => !kept.has(index)).join("\n"));
    const [first, rest] = [join(scratch, "first.wasm"), join(scratch, "rest.wasm")];
    execFileSync(wasmSplit, [
        "--split", whole, `--split-funcs=@${later}`, "-o1", first, "-o2", rest,
    ], { stdio: "inherit" });
    const exported = WebAssembly.Module.exports(new WebAssembly.Module(readFileSync(first)));
    const needed = WebAssembly.Module.imports(new WebAssembly.Module(readFileSync(rest)));
    const table = needed.find(({ module, kind }) => module === "primary" && kind === "table")?.name;
    if (!exported.some(({ name }) => name === table)) {
        throw new Error("split-worker: the two files share no function table");
    }
    patchGlue(join(dist, "worker.js"), table);
    copyFileSync(first, whole);
    copyFileSync(rest, join(dist, "worker_rest.wasm"));
    console.log(`split-worker: ${kept.size} of ${sizes.length} functions in ${statSync(first).size} bytes, ` +
        `the rest in ${statSync(rest).size}; each recording added ${alone.join(", ")}`);
}

const [dist, ...extra] = process.argv.slice(2);
if (!dist || extra.length > 0) {
    console.error("usage: split-worker.mjs DIST");
    process.exit(2);
}
const scratch = mkdtempSync(join(tmpdir(), "split-worker-"));
try {
    await splitWorker(dist, scratch);
} finally {
    rmSync(scratch, { recursive: true, force: true, maxRetries: 5 });
}

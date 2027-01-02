#!/usr/bin/env node
// Take the service worker's wasm apart: `worker_bg.wasm` keeps the code that
// draws a browser's first page, `worker_rest.wasm` gets the rest. Both share
// one memory and one function table, and `service_worker.js` brings the second
// file before anything else runs.
//
//   split-worker.mjs DIST NAMED LIST   split DIST/worker_bg.wasm
//   split-worker.mjs --names PROFILE NAMED LIST   write LIST from a recording
//
// NAMED is the same wasm with its `name` section. LIST is the committed list of
// the functions a recorded first page ran, by name without compiler hashes, so
// it goes on naming them as the code around them changes. A function the list
// lacks costs the visitor one reload, never an edit.
import { execFileSync } from "node:child_process";
import { copyFileSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

const wasmSplit = process.env.WASM_SPLIT_BIN ?? "wasm-split";

/// The names of a module's functions, by index, and how many it defines.
function functions(bytes) {
    const view = new Uint8Array(bytes);
    let at = 8;
    const number = () => {
        let value = 0, shift = 0, byte;
        do {
            byte = view[at++];
            value += (byte & 127) * 2 ** shift;
            shift += 7;
        } while (byte & 128);
        return value;
    };
    const text = () => {
        const length = number();
        at += length;
        return new TextDecoder().decode(view.subarray(at - length, at));
    };
    const names = new Map();
    let defined = 0;
    while (at < view.length) {
        const id = view[at++];
        const end = number() + at;
        if (id === 3) defined = number();
        if (id === 0 && text() === "name") {
            while (at < end) {
                const kind = view[at++];
                const stop = number() + at;
                if (kind === 1) {
                    for (let left = number(); left > 0; left--) {
                        const index = number();
                        names.set(index, text());
                    }
                }
                at = stop;
            }
        }
        at = end;
    }
    return { names, defined };
}

/// How many functions a module imports. They come first in its numbering, and
/// wasm-split counts only the ones after them.
const importedFunctions = module => WebAssembly.Module.imports(new WebAssembly.Module(module))
    .filter(({ kind }) => kind === "function").length;

/// A name without what the compiler makes up anew for each build: the crates'
/// disambiguators, legacy symbol hashes, and the numbers LLVM appends.
const stable = name => name
    .replace(/\[[0-9a-f]{6,16}\]/g, "")
    .replace(/::h[0-9a-f]{16}\b/g, "")
    .replace(/\.llvm\.\d+/g, "");

function writeList(profile, named, list) {
    const bytes = readFileSync(profile);
    const module = readFileSync(named);
    const { names } = functions(module);
    const imported = importedFunctions(module);
    // A profile is the module's hash, then for each function it defines the
    // time it first ran, or zero.
    const ran = new Set();
    for (let at = 8; at < bytes.length; at += 4) {
        if (bytes.readUInt32LE(at) === 0) continue;
        const name = names.get(imported + (at - 8) / 4);
        if (name) ran.add(stable(name));
    }
    writeFileSync(list, [...ran].sort().join("\n") + "\n");
    console.log(`split-worker: ${ran.size} functions in ${list}`);
}

/// Let wasm-bindgen's glue load the module in two steps.
function patchGlue(path, table) {
    let glue = readFileSync(path, "utf8");
    const replace = (from, to) => {
        if (glue.split(from).length !== 2) {
            throw new Error(`split-worker: ${path} does not have one \`${from}\``);
        }
        glue = glue.replace(from, () => to);
    };
    replace('"./worker_bg.js": import0,', '"./worker_bg.js": import0,\n        "placeholder.deferred": __deferred,');
    replace("export { initSync, __wbg_init as default };", `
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

export { initSync, __wbg_init as default, completeWith, onMissingCode };`);
    writeFileSync(path, glue);
}

function split(dist, named, list) {
    const keep = new Set(readFileSync(list, "utf8").split("\n").filter(Boolean));
    const module = readFileSync(named);
    const { names, defined } = functions(module);
    const imported = importedFunctions(module);
    const scratch = mkdtempSync(join(tmpdir(), "split-worker-"));
    try {
        const kept = [];
        const found = new Set();
        for (let index = 0; index < defined; index++) {
            const name = names.get(imported + index);
            // What the optimizer makes has no name to list it by, and is small.
            if (name !== undefined && !keep.has(stable(name))) continue;
            if (name !== undefined) found.add(stable(name));
            kept.push(index);
        }
        const file = join(scratch, "keep");
        writeFileSync(file, kept.join("\n"));
        const [first, rest] = [join(scratch, "first.wasm"), join(scratch, "rest.wasm")];
        execFileSync(wasmSplit, [
            "--split", join(dist, "worker_bg.wasm"),
            `--keep-funcs=@${file}`, "-o1", first, "-o2", rest,
        ], { stdio: "inherit" });
        const exports = WebAssembly.Module.exports(new WebAssembly.Module(readFileSync(first)));
        const needed = WebAssembly.Module.imports(new WebAssembly.Module(readFileSync(rest)));
        const table = needed.find(({ kind }) => kind === "table")?.name;
        if (!table || !exports.some(({ name }) => name === table)) {
            throw new Error("split-worker: the two files share no function table");
        }
        patchGlue(join(dist, "worker.js"), table);
        copyFileSync(first, join(dist, "worker_bg.wasm"));
        copyFileSync(rest, join(dist, "worker_rest.wasm"));
        console.log(`split-worker: ${kept.length} of ${defined} functions stay, ` +
            `${keep.size - found.size} of the ${keep.size} listed are not in this build`);
    } finally {
        rmSync(scratch, { recursive: true, force: true });
    }
}

const [first, ...others] = process.argv.slice(2);
if (first === "--names" && others.length === 3) writeList(...others);
else if (first && others.length === 2) split(first, ...others);
else {
    console.error("usage: split-worker.mjs DIST NAMED LIST | --names PROFILE NAMED LIST");
    process.exit(2);
}

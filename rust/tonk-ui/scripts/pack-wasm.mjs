// Replace a deployment's large wasm by compressed copies of it.
//
// Cloudflare takes no asset over 25 MiB, counted before any compression, and
// compresses what it does take at a level quick enough for each request. This
// compresses once, at the strongest level: `<file>.br` for every browser that
// takes brotli, and `<file>.gz` for the rest. The access service sends them
// under the file's own name (`handlers/packed_wasm.rs`), so the file itself
// is removed.
//
// Run it on the copy that is deployed, after stamp-service-worker.sh: the
// service worker checks the hash of the decompressed bytes. `trunk serve` and
// the test server have no such limit and keep the file.
import { readFileSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { brotliCompressSync, constants, gzipSync } from "node:zlib";

const paths = process.argv.slice(2);
if (paths.length === 0) {
    console.error("usage: pack-wasm.mjs <file>...");
    process.exit(2);
}

for (const path of paths) {
    const wasm = readFileSync(path);
    const copies = {
        br: brotliCompressSync(wasm, {
            params: {
                [constants.BROTLI_PARAM_QUALITY]: constants.BROTLI_MAX_QUALITY,
                // The widest window a browser accepts.
                [constants.BROTLI_PARAM_LGWIN]: constants.BROTLI_MAX_WINDOW_BITS,
                [constants.BROTLI_PARAM_SIZE_HINT]: wasm.length,
            },
        }),
        gz: gzipSync(wasm, { level: constants.Z_BEST_COMPRESSION }),
    };
    for (const [suffix, bytes] of Object.entries(copies)) {
        writeFileSync(`${path}.tmp`, bytes);
        renameSync(`${path}.tmp`, `${path}.${suffix}`);
    }
    rmSync(path);
    console.log(
        `pack-wasm: ${path}: ${wasm.length} bytes to ${copies.br.length} (br), ${copies.gz.length} (gz)`,
    );
}

// Builds a `*.grammar` import to its Lezer parser, and `*.grammar.terms`
// to the ids of its terms, so that no generated parser is checked in.

import { readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { buildParserFile } from "@lezer/generator";

const generate = (path) =>
  buildParserFile(readFileSync(path, "utf8"), {
    fileName: path,
    warn: (message) => {
      throw new Error(message);
    },
  });

/** @type {import('esbuild').Plugin} */
export const grammarPlugin = {
  name: "lezer-grammar",
  setup(build) {
    for (const [filter, namespace, part] of [
      [/\.grammar$/, "grammar", "parser"],
      [/\.grammar\.terms$/, "grammar-terms", "terms"],
    ]) {
      build.onResolve({ filter }, ({ path, resolveDir }) => ({
        path: resolve(resolveDir, path.replace(/\.terms$/, "")),
        namespace,
      }));
      build.onLoad({ filter: /.*/, namespace }, ({ path }) => ({
        contents: generate(path)[part],
        resolveDir: dirname(path),
        loader: "js",
        watchFiles: [path],
      }));
    }
  },
};

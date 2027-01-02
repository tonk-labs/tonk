import { test } from "node:test";
import assert from "node:assert/strict";
import { parseMarkdown, serializeMarkdown } from "./markdown";

test("a fenced block keeps its language and content", () => {
  const src = "```dialog\n(query (deduce (my:row :my/row* [?x ?y]))\n  (?x :a/b ?y)\n  (?y :a/c 1))\n```";
  const doc = parseMarkdown(src);
  let found: {lang: unknown, text: string} | null = null;
  doc.descendants((node) => {
    if (node.type.name === "code_block") {
      found = { lang: node.attrs.params ?? node.attrs.language, text: node.textContent };
    }
    return true;
  });
  assert.ok(found, "the fence parses to a code_block node");
  assert.equal(found!.text, "(query (deduce (my:row :my/row* [?x ?y]))\n  (?x :a/b ?y)\n  (?y :a/c 1))");
  assert.equal(found!.lang, "dialog", "language survives, which is what highlighting keys on");
  assert.equal(serializeMarkdown(doc), src);
});

test("a fence containing blank lines is one block", () => {
  const src = "```dialog\n(a)\n\n(b)\n```";
  assert.equal(serializeMarkdown(parseMarkdown(src)), src);
});

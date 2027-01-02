import test from "node:test";
import assert from "node:assert/strict";

import { EditorState, type TransactionSpec } from "@codemirror/state";
import { getIndentation, matchBrackets, syntaxTree } from "@codemirror/language";
import { insertNewlineAndIndent, toggleComment } from "@codemirror/commands";
import dialog, { dialogLanguage } from "./dialog";

/** The words of `text` and what each is, brackets and bodies left out. */
function words(text: string): string[] {
  const said: string[] = [];
  dialogLanguage.parser.parse(text).iterate({
    enter: ({ type, from, to, node }) => {
      if (type.isError) said.push(`⚠ ${from}`);
      else if (!node.firstChild && /\w/.test(type.name)) {
        said.push(`${type.name} ${text.slice(from, to)}`);
      }
    },
  });
  return said;
}

const stateOf = (doc: string, at = doc.length) =>
  EditorState.create({ doc, selection: { anchor: at }, extensions: [dialog] });

/** `text`, its `|` the caret, after `command`. */
function after(
  command: (target: { state: EditorState; dispatch: (tr: any) => void }) => boolean,
  text: string,
): string {
  const at = text.indexOf("|");
  let state = stateOf(text.replace("|", ""), at);
  command({ state, dispatch: (tr: TransactionSpec & { state: EditorState }) => { state = tr.state; } });
  const { head } = state.selection.main;
  const doc = state.doc.toString();
  return `${doc.slice(0, head)}|${doc.slice(head)}`;
}
const enter = (text: string) => after(insertNewlineAndIndent, text);

test("each word is what its spelling says", () => {
  assert.deepEqual(
    words(`; A title.
(concept :todo/title :the xyz.todo/title :as text) @x
(assert (todo:1 :todo/title "Buy \\"milk\\"" :todo/done false :todo/n -1.5e3))
(rule (_ :todo/toggle! {:item ?i}) @name :demo/flip (?d boolean-not ?f) (?a <= ?b))
[:ul ... (distinct ?row)] #{:a} '(select x) #[:open]`),
    [
      "Comment ; A title.",
      "Definition concept", "Relation :todo/title", "Key :the", "Attribute xyz.todo/title",
      "Key :as", "Type text", "Said @x",
      "Write assert", "Entity todo:1", "Relation :todo/title", `Text "Buy \\"milk\\""`,
      "Relation :todo/done", "Boolean false", "Relation :todo/n", "Number -1.5e3",
      "Definition rule", "Variable _", "Command :todo/toggle!", "Key :item", "Variable ?i",
      "Said @name", "Relation :demo/flip", "Variable ?d", "Formula boolean-not", "Variable ?f",
      "Variable ?a", "Formula <=", "Variable ?b",
      "Key :ul", "Rest ...", "Operator distinct", "Variable ?row", "Key :a",
      "Definition select", "Symbol x", "Key :open",
    ],
  );
});

test("a word of the notation is one only where it opens a form", () => {
  assert.deepEqual(words("(?x :a/b select)"), [
    "Variable ?x", "Relation :a/b", "Symbol select",
  ]);
  assert.deepEqual(words("(app/do app/do)"), ["Formula app/do", "Attribute app/do"]);
});

test("a form left open does not spoil the one after it", () => {
  const said = words(`(select (?t :todo/title ?x\n(assert (todo:1 :todo/title "x"))`);
  assert.ok(said.includes("Write assert"));
  assert.ok(said.includes(`Text "x"`));
});

test("a text may span lines, and one that never ends takes the rest", () => {
  assert.deepEqual(words(`"one\n; two" ?x`), [`Text "one\n; two"`, "Variable ?x"]);
  assert.deepEqual(words(`?x "one\n(select`), ["Variable ?x", `Text "one\n(select`]);
});

test("brackets match, a set's and one in a text does not count", () => {
  const doc = `(assert (t:1 :a/b #{"(" ?x}))`;
  const state = stateOf(doc);
  assert.equal(matchBrackets(state, 0, 1)?.end?.from, doc.length - 1);
  assert.equal(matchBrackets(state, doc.length, -1)?.end?.from, 0);
  const set = matchBrackets(state, doc.indexOf("}") + 1, -1);
  assert.equal(set?.matched, true);
  assert.equal(set?.end?.from, doc.indexOf("#{"));
});

test("a choice's brackets match", () => {
  const doc = "(concept :t/s :the a.t/s :as #[:open :done])";
  const state = stateOf(doc);
  const choice = matchBrackets(state, doc.indexOf("]") + 1, -1);
  assert.equal(choice?.matched, true);
  assert.equal(choice?.end?.from, doc.indexOf("#["));
});

test("Enter indents a body two, and lines up the parts of anything else", () => {
  assert.equal(enter("(rule (deduce (?i :a/b true))|)"), "(rule (deduce (?i :a/b true))\n  |)");
  assert.equal(enter("(select|"), "(select\n  |");
  assert.equal(enter("(assert (t:1 :a/b 1|))"), "(assert (t:1 :a/b 1\n             |))");
  assert.equal(enter("(x [:li|])"), "(x [:li\n    |])");
  assert.equal(enter("{:a 1|}"), "{:a 1\n |}");
  assert.equal(enter("(assert (t:1 :a/b 1))|"), "(assert (t:1 :a/b 1))\n|");
});

test("a line inside a text is left as it is", () => {
  const doc = `(assert (t:1 :a/b "one\ntwo"))`;
  assert.equal(getIndentation(stateOf(doc), doc.indexOf("two")), null);
});

test("a comment is a line's, with `;`", () => {
  assert.match(after(toggleComment as never, "(select x)|"), /^; \(select x\)/);
});

test("the caret's form is a node the tree gives", () => {
  const doc = "(select (?t :todo/title ?x))";
  const node = syntaxTree(stateOf(doc)).resolveInner(doc.indexOf(":todo") + 2, 0);
  assert.equal(node.name, "Relation");
});

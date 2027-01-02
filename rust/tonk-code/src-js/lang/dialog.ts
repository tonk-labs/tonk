// `dialog` language pack: Dialog notation.
//
// The grammar (`dialog.grammar`) gives a tree, so colours, matching
// brackets, folding and indent all read the same thing. What a token is
// coloured as:
//
// - a head that defines or asks, `concept`, `rule`, `select`: keyword;
// - a head that writes, `assert`, `retract`, and a command,
//   `:todo/add!`: effect, what changes the branch;
// - a relation, `:todo/title`: name; a member's key, `:title`: key;
// - a variable, `?x`, `_`: variable;
// - an entity, `todo:1`, `did:key:z…`, or an attribute in full,
//   `xyz.todo/title`: entity, underlined.
//
// The classes are those the results are drawn with (styles.css), so a row
// reads as the document that asked for it.

import {
  HighlightStyle,
  LanguageSupport,
  LRLanguage,
  type TreeIndentContext,
  foldInside,
  foldNodeProp,
  indentNodeProp,
  syntaxHighlighting,
} from "@codemirror/language";
import { styleTags, tags as t } from "@lezer/highlight";
import type { SyntaxNode } from "@lezer/common";
import { closeBrackets, closeBracketsKeymap } from "@codemirror/autocomplete";
import { Prec } from "@codemirror/state";
import { EditorView, keymap } from "@codemirror/view";
import { parser } from "./dialog.grammar";

/** The column the parts of `node`, a bracketed form, stand at.
 *
 *  A form that opens with a word of the notation has a body, two in from
 *  its bracket. Any other lines its parts up: a fact's under its
 *  relation, a vector's or a record's under its first part. */
function partColumn(cx: TreeIndentContext, node: SyntaxNode): number {
  const open = node.firstChild!;
  const first = open.nextSibling;
  const before = (part: SyntaxNode | null): part is SyntaxNode =>
    part !== null && !part.type.isError && part.name !== "Comment" &&
    !")]}".includes(part.name) && part.from < cx.pos;
  if (node.name === "List") {
    if (first?.name === "Definition") return cx.column(open.from) + 2;
    const second = first?.nextSibling ?? null;
    const line = cx.state.doc.lineAt(open.from);
    if (before(second) && second.from <= line.to) return cx.column(second.from);
    return cx.column(open.from) + (before(first) ? 2 : 1);
  }
  return before(first) ? cx.column(first.from) : cx.column(open.to);
}

const bracketed = (cx: TreeIndentContext) => partColumn(cx, cx.node);

export const dialogLanguage = LRLanguage.define({
  name: "dialog",
  parser: parser.configure({
    props: [
      styleTags({
        Definition: t.definitionKeyword,
        Operator: t.operatorKeyword,
        Write: t.modifier,
        Command: t.macroName,
        Relation: t.name,
        Key: t.propertyName,
        Said: t.annotation,
        Variable: t.variableName,
        Entity: t.link,
        Attribute: t.link,
        Type: t.typeName,
        Formula: t.function(t.name),
        Rest: t.operator,
        Number: t.number,
        Boolean: t.bool,
        Text: t.string,
        Comment: t.lineComment,
        "( )": t.paren,
        "[ ] #[": t.squareBracket,
        "{ } #{": t.brace,
        "' `": t.punctuation,
      }),
      indentNodeProp.add({
        Document: () => 0,
        "List Vector Choice Record Set": bracketed,
        // A line inside a text is the text's: it gets no indent.
        Text: () => null,
      }),
      foldNodeProp.add({ "List Vector Choice Record Set": foldInside }),
    ],
  }),
  languageData: {
    commentTokens: { line: ";" },
    closeBrackets: { brackets: ["(", "[", "{", '"'] },
    // What a double click selects and a completion replaces: a word of
    // the notation whole, `:todo/title`, `?who`.
    wordChars: ":/-._?!*@<>=+",
  },
});

const dialogHighlight = HighlightStyle.define([
  { tag: [t.definitionKeyword, t.operatorKeyword, t.annotation], class: "tonk-cm-keyword" },
  { tag: [t.modifier, t.macroName], class: "tonk-cm-effect" },
  { tag: [t.name, t.function(t.name)], class: "tonk-cm-name" },
  { tag: t.propertyName, class: "tonk-cm-key" },
  { tag: t.variableName, class: "tonk-cm-variable" },
  { tag: t.link, class: "tonk-cm-entity" },
  { tag: t.typeName, class: "tonk-cm-type" },
  { tag: t.string, class: "tonk-cm-string" },
  { tag: [t.number, t.bool], class: "tonk-cm-number" },
  { tag: t.lineComment, class: "tonk-cm-comment" },
  { tag: [t.paren, t.squareBracket, t.brace, t.punctuation, t.operator], class: "tonk-cm-punctuation" },
]);

/** How each class looks, by the element's `--tonk-code-*` variables. */
const dialogTheme = EditorView.theme({
  ".tonk-cm-keyword": { color: "var(--tonk-code-keyword)", fontWeight: "600" },
  ".tonk-cm-effect": { color: "var(--tonk-code-effect)", fontWeight: "bold" },
  ".tonk-cm-name": { color: "var(--tonk-code-name)" },
  ".tonk-cm-key": { color: "var(--tonk-code-key)" },
  ".tonk-cm-variable": { color: "var(--tonk-code-variable)", fontStyle: "italic" },
  ".tonk-cm-entity": {
    color: "var(--tonk-code-entity)",
    textDecoration: "underline",
    textDecorationColor: "var(--tonk-code-entity)",
    textDecorationThickness: "1px",
    textUnderlineOffset: "2px",
  },
  ".tonk-cm-type, .tonk-cm-number": { color: "var(--tonk-code-number)" },
  ".tonk-cm-string": { color: "var(--tonk-code-string)" },
  ".tonk-cm-comment": { color: "var(--tonk-code-comment)", fontStyle: "italic" },
  ".tonk-cm-punctuation": { color: "var(--tonk-code-punctuation)" },
});

export default new LanguageSupport(dialogLanguage, [
  syntaxHighlighting(dialogHighlight),
  dialogTheme,
  closeBrackets(),
  // Before the editor's own keys, whose Backspace takes one bracket.
  Prec.high(keymap.of(closeBracketsKeymap)),
]);

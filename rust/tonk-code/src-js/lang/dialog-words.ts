// The words of Dialog notation, told apart by spelling alone, as the
// reader (`atom` in dialog-notation's src/form.rs) does it.

import { ExternalTokenizer } from "@lezer/lr";
import {
  Attribute, Boolean as BooleanTerm, Command, Definition, Entity, Formula, Key,
  Number as NumberTerm, Operator, Relation, Rest, Said, Symbol as SymbolTerm,
  Type, Variable, Write,
} from "./dialog.grammar.terms";

/** The heads that define something or ask: a form that opens with one
 *  has a body, indented under it. */
const DEFINITIONS = new Set([
  "concept", "command", "rule", "deduce", "deduce*", "induce", "select",
  "syntax", "view/html", "expand", "refusal", "quote", "quasiquote",
]);

/** The heads that change the branch. */
const WRITES = new Set(["assert", "assert*", "retract", "retract*", "uninstall"]);

/** The heads that say how a premise or a value is read. */
const OPERATORS = new Set([
  "unless", "option", "distinct", "count", "count-distinct", "sum", "min",
  "max", "avg", "list", "last", "all",
]);

/** The words a claim types a value by: `is_type_word`. */
const TYPE =
  /^(?:text|(?:natural|integer)(?:8|16|32|64|128)?|float|boolean|entity|bytes|symbol|keyword|any|position)$/;

/** Formulas, constraints and resolvers, short or in full, `dialog/math-sum`. */
const FORMULA =
  /^(?:(?:dialog\/)?(?:boolean|claim|collection|entity|float|key|layer|math|separator|syntax|text|tree)-[a-z-]+|starts-with|coalesce|=|<=?|>=?)$/;

/** `is_number`: digits, a fraction, an exponent. */
const NUMBER = /^-?\d+(?:\.\d+)?(?:[eE][+-]?\d+)?$/;

/** What `word` is, by its spelling. `head` says it opens a list. */
export function classify(word: string, head: boolean): number {
  if (head) {
    if (WRITES.has(word)) return Write;
    if (DEFINITIONS.has(word)) return Definition;
    if (OPERATORS.has(word)) return Operator;
  }
  if (word[0] === "?" || word === "_") return Variable;
  if (word === "...") return Rest;
  if (word === "true" || word === "false") return BooleanTerm;
  if (NUMBER.test(word)) return NumberTerm;
  if (word[0] === "@") return Said;
  if (word[0] === ":") {
    if (word.endsWith("!")) return Command;
    return word.includes("/") ? Relation : Key;
  }
  if (TYPE.test(word)) return Type;
  if (FORMULA.test(word)) return Formula;
  if (word.includes(":")) return Entity;
  // A form with any other name is a macro's: `(app/do …)`.
  if (head && /^[a-z][^.]*$/i.test(word)) return Formula;
  return /[./]/.test(word) && !word.startsWith(".") ? Attribute : SymbolTerm;
}

/** Whether `code` ends a word. */
function ends(code: number): boolean {
  if (code < 0) return true;
  // ( ) [ ] { } ; , "
  if ([40, 41, 91, 93, 123, 125, 59, 44, 34].includes(code)) return true;
  return /\s/.test(String.fromCharCode(code));
}

export const words = new ExternalTokenizer((input, stack) => {
  // A quote opens a form `#{` a set and `#[` a choice: none starts a word.
  if (input.next === 39 || input.next === 96) return;
  if (input.next === 35 && (input.peek(1) === 123 || input.peek(1) === 91)) return;
  let word = "";
  while (!ends(input.next)) {
    word += String.fromCharCode(input.next);
    input.advance();
  }
  if (word) input.acceptToken(classify(word, stack.canShift(Definition)));
});

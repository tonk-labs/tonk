// `*.grammar` is built to its parser, and `*.grammar.terms` to its term
// ids, by the grammar plugin of `scripts/build.mjs`.
declare module "*.grammar" {
  import type { LRParser } from "@lezer/lr";
  export const parser: LRParser;
}
declare module "*.grammar.terms" {
  export const Attribute: number, Boolean: number, Command: number,
    Definition: number, Entity: number, Formula: number, Key: number,
    Number: number, Operator: number, Relation: number, Rest: number,
    Said: number, Symbol: number, Type: number, Variable: number,
    Write: number;
}

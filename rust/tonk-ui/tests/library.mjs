// What these tests read of the standard library: its documents, and the
// script of an element's method, by the include that names its file.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

const LIBRARY = new URL('../../tonk-core/assets/library/', import.meta.url);

/** One of the library's files, by its path in the library's directory. */
export const read = (path) => readFileSync(new URL(path, LIBRARY), 'utf8');

/** The views of the profile's pages. */
export const views = read('profile-views.clj');

const elements = read('profile-elements.clj');
const METHOD = /^\(assert \(tonk:element\/([a-z-]+) :element\/method \{"([a-z0-9-]+)" "@include \.\/([^"]+)"\}\)\)$/gm;

/** Each method an element of the profile's library has: its element, name and script. */
export const methods = [...elements.matchAll(METHOD)].map(
  ([, element, name, path]) => ({ element, name, source: read(path) }),
);

/** The script of `element`'s method `name`, as the guest compiles it. */
export function methodSource(element, name) {
  const found = methods.filter((method) => method.element === element && method.name === name);
  assert.equal(found.length, 1, `${element} has one ${name} method`);
  return found[0].source;
}

/** `element`'s method `name`, compiled. */
export const method = (element, name) => Function(`return (${methodSource(element, name)})`)();

/**
 * The first form of the views that starts with `opening`, to the bracket
 * that closes it.
 */
export function form(opening) {
  const start = views.indexOf(opening);
  assert.ok(start >= 0, `the views have ${opening}`);
  let depth = 0;
  for (let at = start; at < views.length; at++) {
    const character = views[at];
    if (character === '"') {
      while (views[++at] !== '"') if (views[at] === '\\') at++;
    } else if (character === ';') {
      at = views.indexOf('\n', at);
    } else if ('([{'.includes(character)) depth++;
    else if (')]}'.includes(character) && --depth === 0) return views.slice(start, at + 1);
  }
  throw new Error(`${opening} is not closed`);
}

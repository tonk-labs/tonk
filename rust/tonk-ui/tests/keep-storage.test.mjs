// The page asks Chromium to keep its storage, and nobody else.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import vm from "node:vm";

const INDEX = readFileSync(new URL("../index.html", import.meta.url), "utf8");
const SCRIPT = INDEX.match(/<script data-keep-storage>([\s\S]*?)<\/script>/)[1];

/** Run the page's script in a browser that answers `answers` one after another. */
function page({ brands = ["Chromium"], persisted = false, answers = [] } = {}) {
  const listeners = {};
  const listen = (type, listener) => (listeners[type] = listener);
  const asked = [];
  vm.runInNewContext(SCRIPT, {
    addEventListener: listen,
    document: { addEventListener: listen },
    navigator: {
      userAgentData: brands && { brands: brands.map((brand) => ({ brand })) },
      storage: {
        persisted: async () => persisted,
        persist: async () => {
          const answer = answers.shift();
          asked.push(answer);
          if (answer instanceof Error) throw answer;
          return answer;
        },
      },
    },
  });
  return { asked, listeners };
}

test("asks again after a no or a failure, and never after a yes", async () => {
  const { asked, listeners } = page({ answers: [false, new Error("gone"), true, true] });
  await listeners.load();
  for (let i = 0; i < 4; i += 1) await listeners.visibilitychange();
  assert.deepEqual(asked.map(String), ["false", "Error: gone", "true"]);
});

test("does not ask where the storage is kept already", async () => {
  const { asked, listeners } = page({ persisted: true });
  await listeners.load();
  assert.deepEqual(asked, []);
});

test("does not ask a browser that would put the question to the person", () => {
  for (const brands of [null, ["Somebody Else"]]) {
    assert.deepEqual(Object.keys(page({ brands }).listeners), []);
  }
});

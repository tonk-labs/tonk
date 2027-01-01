import { test } from "node:test";
import assert from "node:assert/strict";
import { parseHTML } from "linkedom";
import { createEditor } from "./index";

const NAMES = ["document", "window", "ShadowRoot", "customElements", "navigator"] as const;

/** An editor over `doc`, and everything it told its host. */
function editor(doc: string) {
  const dom = parseHTML("<!doctype html><html><body><div></div></body></html>");
  const page = dom.window as unknown as Record<string, unknown>;
  const saved = NAMES.map((n) => [n, Object.getOwnPropertyDescriptor(globalThis, n)] as const);
  for (const n of NAMES) {
    const value = n === "document" ? dom.document : n === "window" ? page : page[n];
    Object.defineProperty(globalThis, n, { value, configurable: true });
  }
  const told: string[] = [];
  const it = createEditor(dom.document.querySelector("div") as unknown as HTMLElement, {
    doc,
    readOnly: false,
    placeholder: "",
    onChange: (value: string) => told.push(value),
  });
  const restore = () => {
    it.destroy();
    for (const [n, d] of saved) {
      if (d) Object.defineProperty(globalThis, n, d);
      else delete (globalThis as Record<string, unknown>)[n];
    }
  };
  return { it, told, restore };
}

// B-12
test("a text the host wrote is not told back to it as an edit", () => {
  const { it, told, restore } = editor("Sow the beans.");
  try {
    it.setMarkdown("Sow the beans. And peas.");
    assert.equal(it.getMarkdown(), "Sow the beans. And peas.");
    assert.deepEqual(told, []);
  } finally {
    restore();
  }
});

test("typing after a write from outside is told, and so is taking it back", () => {
  const { it, told, restore } = editor("Sow the beans.");
  try {
    it.setMarkdown("Sow the peas.");
    const { view } = it;
    view.dispatch(view.state.tr.insertText("!", view.state.doc.content.size - 1));
    view.dispatch(view.state.tr.delete(view.state.doc.content.size - 2, view.state.doc.content.size - 1));
    assert.deepEqual(told, ["Sow the peas.!", "Sow the peas."]);
  } finally {
    restore();
  }
});

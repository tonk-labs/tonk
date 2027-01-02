(self, draw, within = self) => {
  // A browser makes a click only when the button that was pressed is still
  // there at the release. So a redraw of `within` waits while something in it
  // is pressed, and is made up for once the press has made its click. Only the
  // newest waiting redraw of a place runs.
  const press = window.__tonkPress ??= (() => {
    const press = { on: null, byKey: false, waiting: new Map() };
    let timer;
    const over = (delay) => {
      clearTimeout(timer);
      timer = setTimeout(() => {
        press.on = null;
        const draws = [...press.waiting.values()];
        press.waiting.clear();
        draws.forEach(queueMicrotask);
      }, delay);
    };
    const begin = (event, byKey) => { clearTimeout(timer); press.on = event.target; press.byKey = byKey; };
    const on = (type, handler) => window.addEventListener(type, (event) => {
      if (event.isTrusted) handler(event);
    }, { capture: true, passive: true });
    on('pointerdown', (event) => { if (event.button === 0) begin(event, false); });
    on('keydown', (event) => { if (event.key === ' ' && !event.repeat) begin(event, true); });
    // What the click itself changes is drawn at once; what waited comes after
    // it, and after the form it sends.
    on('click', () => { press.on = null; over(0); });
    // A touch's click comes in a task of its own. A release elsewhere has none.
    on('pointerup', () => { if (press.on) over(300); });
    on('keyup', (event) => { if (press.on && event.key === ' ') over(300); });
    // An open list of choices can take the release for itself.
    on('change', (event) => { if (event.target === press.on) { press.on = null; over(0); } });
    on('pointermove', (event) => { if (press.on && !press.byKey && !event.buttons) over(0); });
    for (const type of ['pointercancel', 'contextmenu']) on(type, () => { if (press.on) over(0); });
    on('blur', (event) => { if (press.on && event.target === window) over(0); });
    return press;
  })();
  if (press.on && within.contains(press.on)) { press.waiting.set(within, draw); return; }
  press.waiting.delete(within);
  draw();
}

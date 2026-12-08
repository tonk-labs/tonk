// Copy only public appearance tokens into the sandbox. Their light-dark()
// values resolve against the frame's current color-scheme.
const tokens = [
  'font', 'font-display', 'mono', 'bg', 'bg-sidebar', 'bg-elevated', 'bg-grouped',
  'text', 'text-strong', 'text-2', 'text-3', 'border', 'border-strong', 'hover',
  'active', 'accent', 'accent-ring', 'accent-soft', 'danger', 'input-bg',
  'tag-default', 'tag-text', 'c-gray', 'c-yellow', 'c-green', 'c-red', 'c-orange',
  'shadow-card', 'r-xs', 'r-sm', 'r-md', 'r-pill',
];

export function canvasTheme() {
  const root = getComputedStyle(document.documentElement);
  return Object.fromEntries([
    ['color-scheme', root.colorScheme],
    ...tokens.map(name => ['--' + name, root.getPropertyValue('--' + name)]),
  ]);
}

// Low specificity lets an author customize individual components.
export const canvasKit = `
:where(.nd-canvas) { margin:0; background:var(--bg); color:var(--text); font:14px/1.5 var(--font); }
:where(.nd-canvas, .nd-canvas *) { box-sizing:border-box; }
:where(.nd-canvas) :where(h1,h2,h3) { font-family:var(--font-display); color:var(--text-strong); }
:where(.nd-canvas) :where(button,input,textarea,select) { font:inherit; color:inherit; }
:where(.nd-canvas) :where(button,input,textarea,select,.nd-card) { border:1px solid var(--border-strong); border-radius:var(--r-sm); }
:where(.nd-canvas) :where(button,input,textarea,select) { padding:5px 9px; }
:where(.nd-canvas) :where(input,textarea,select) { background:var(--input-bg); }
:where(.nd-canvas) :where(button) { background:var(--bg-elevated); cursor:pointer; }
:where(.nd-canvas) :where(button:enabled:hover) { background:var(--hover); }
:where(.nd-canvas) :where(.nd-primary,.nd-primary:enabled:hover) { background:var(--accent); color:white; border-color:transparent; font-weight:600; }
:where(.nd-canvas) :where(:focus-visible) { outline:2px solid var(--accent); outline-offset:2px; }
:where(.nd-canvas) :where(:disabled) { opacity:.55; cursor:default; }
:where(.nd-canvas) :where(.nd-toolbar) { display:flex; align-items:center; flex-wrap:wrap; gap:8px; }
:where(.nd-canvas) :where(.nd-card) { background:var(--bg-elevated); box-shadow:var(--shadow-card); padding:12px; }
:where(.nd-canvas) :where(.nd-badge) { display:inline-flex; align-items:center; border-radius:var(--r-pill); padding:1px 7px; font-size:12px; color:var(--tag-text); background:var(--tag-default); }
:where(.nd-canvas) :where(dialog) { color:var(--text); background:var(--bg-elevated); border:1px solid var(--border-strong); border-radius:var(--r-md); box-shadow:var(--shadow-card); max-width:calc(100% - 24px); max-height:94vh; overflow:auto; }
:where(.nd-canvas) :where(dialog)::backdrop { background:rgb(0 0 0 / 35%); }
:where(.nd-canvas) :where(.nd-muted) { color:var(--text-2); }
`;

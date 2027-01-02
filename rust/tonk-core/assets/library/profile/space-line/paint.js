(self) => {
  const bar = self._bar;
  if (!bar || !self._pages) return;
  self._page = self.here();
  self.afterPress(() => {
    if (self._bar !== bar) return;
    const active = document.activeElement, key = active && bar.contains(active) ? active.dataset.k : null;
    bar.innerHTML = self.line();
    if (key) bar.querySelector(`[data-k="${CSS.escape(key)}"]`)?.focus({ preventScroll: true });
    self.place();
  }, bar);
}

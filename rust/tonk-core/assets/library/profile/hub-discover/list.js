(self) => {
  const sheet = self.querySelector('[data-spaces-sheet]');
  if (!sheet || sheet.dataset.list === 'ready') return;
  sheet.dataset.list = 'ready';
  sheet.removeAttribute('aria-busy');
  for (const button of sheet.querySelectorAll('.hub-line [data-new-space]')) button.disabled = false;
  sheet.querySelector('hub-collection')?.count?.();
}

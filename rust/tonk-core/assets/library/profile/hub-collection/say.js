(self, row, open) => {
  const toggle = row.querySelector('.hub-toggle');
  const label = open ? 'Collapse' : 'Manage';
  const says = {
    'aria-expanded': String(open),
    'aria-label': label + ' ' + row.querySelector('.hub-name').textContent,
  };
  for (const [name, value] of Object.entries(says)) {
    if (toggle.getAttribute(name) !== value) toggle.setAttribute(name, value);
  }
  const word = toggle.querySelector('[data-manage-label]');
  if (word.textContent !== label) word.textContent = label;
}

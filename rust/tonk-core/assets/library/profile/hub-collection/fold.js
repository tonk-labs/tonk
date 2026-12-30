(self, row, open) => {
  const body = row.querySelector('.hub-body');
  if (open) row.setAttribute('data-open', ''); else row.removeAttribute('data-open');
  if (body) body.inert = !open;
  self.say(row, open);
  if (open) {
    const target = row.querySelector('space-access')._requested;
    self.section(row, target && target !== 'people' ? 'sharing' : 'members');
  }
  row.querySelector('space-access')?.expandRow?.(open);
  if (!open) row.querySelector('personal-link')?.refreshLink?.();
}

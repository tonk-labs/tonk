(self) => {
  if (self._local) return 'local only';
  const status = self.getAttribute('data-sync-status') ?? '';
  const words = { 'sync:idle': 'synced', 'sync:pending': 'synced', 'sync:paused': 'paused', 'sync:paused-late': 'paused: data from 0.5 shows once sync is on', 'sync:local': 'local only', 'sync:outdated': 'needs an app update' };
  return words[status] ?? (status ? status.replace(/^sync:/, '') : 'local only');
}

(self, routes, rules) => {
  const paths = new Map([['/', 'Home']]);
  const add = (path, label) => {
    if (!path.startsWith('/') || /[{}?#%\\\x00-\x1f]/.test(path)) return;
    const parts = path.slice(1).split('/');
    if (parts.some(part => !part || part === '.' || part === '..')) return;
    paths.set('/' + parts.map(encodeURIComponent).join('/'), label);
  };
  for (const { fields } of routes) {
    const path = self.addressOf(fields.path);
    if (path) add(path, path.slice(1));
  }
  // A concept has a page when a rule derives its view `directory`:
  // `on:xyz.tonk.table.view/directory` is that of `xyz.tonk/table`. One that a
  // route shows under the same name is listed once, and what the move from 0.5
  // reports about a space is no page of its owner's.
  if (routes.some(row => row.this === 'directory/route:')) {
    for (const row of rules) {
      const [, domain, name] = /^on:(.+)\.([^.\/]+)\.view\/directory$/.exec(row.fields.derives) ?? [];
      if (!name || domain === 'xyz.tonk.migration') continue;
      const label = (domain + '/' + name).replace(/^xyz\.tonk[.\/]/, '');
      if (![...paths.values()].includes(label)) add('/' + domain + '/' + name, label);
    }
  }
  return [...paths].map(([path, name]) => ({ path, name }));
}

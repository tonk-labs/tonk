(self, path) => {
  // The one address a path leads to with nothing given, or null where it needs
  // a variable. The worker writes a path as a list: a keyword with its colon, a
  // text as it is, and `(entity ?note)` or `(option ?note)` as a list,
  // the word first. What is optional may be left out.
  if (!Array.isArray(path)) return null;
  let address = '/', parted = true;
  for (const item of path) {
    if (Array.isArray(item) && item[0] === '/option') continue;
    if (typeof item !== 'string') return null;
    const keyword = item.endsWith(':');
    if (keyword && !parted) address += '/';
    address += keyword ? item.slice(0, -1) : item;
    parted = !keyword;
  }
  return address;
}

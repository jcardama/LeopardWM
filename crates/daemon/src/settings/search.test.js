const assert = require('node:assert/strict');
const vm = require('node:vm');
const {page} = JSON.parse(require('node:fs').readFileSync(0, 'utf8'));
const start = page.indexOf('/* Search matching */');
const end = page.indexOf('/* End search matching */', start);
assert(start >= 0 && end > start);
const context = vm.createContext({});
vm.runInContext(page.slice(start, end), context);

const entry = (name, desc, ...combos) => ({name, desc, combos});
const entries = [
  entry('Keep awake', 'Leaves no gap in wakefulness'),
  entry('Snap to agape', ''),
  entry('Row gap', 'Space between rows'),
  entry('Gap', 'Space between columns'),
  entry('Focus left', '', 'Ctrl+Alt+Shift+H'),
  entry('Move left', '', 'Ctrl+Alt+H'),
  entry('Help', 'Opens with Ctrl+Alt+H'),
  entry('Scroll left', '', 'Ctrl+Alt+Home'),
  entry('Ctrl + Alt + Scroll up', ''),
  entry('外侧左间距', '左侧边缘的间距（像素）'),
  entry('间距', '列之间的间距（像素）'),
  {...entry('Gaps', 'Row gap'), isPage: true},
];
const find = query => Array.from(context.searchEntries(entries, query), hit => hit.name);

// A page comes first for the start of its name, ahead of an earlier setting that starts the same.
assert.deepEqual(find('GAP'), ['Gaps', 'Gap', 'Row gap', 'Snap to agape', 'Keep awake']);
// So does the page whose whole heading is the query.
assert.deepEqual(find('row gap'), ['Gaps', 'Row gap']);
assert.deepEqual(find('space columns'), ['Gap']);

// The exact binding first, then longer ones, then text that only mentions it.
for (const query of ['ctrl+alt+h', 'Ctrl + Alt + H']) {
  assert.deepEqual(find(query), ['Move left', 'Focus left', 'Scroll left', 'Help'], query);
}
for (const query of ['ctrl alt h', 'h alt ctrl']) {
  assert.deepEqual(find(query).slice(0, 1), ['Move left'], query);
}
assert.deepEqual(find('ctrl+alt+ho'), ['Scroll left']);
// With a plus, keys come before a name that starts with the query.
assert.deepEqual(find('ctrl + alt'), ['Focus left', 'Move left', 'Scroll left', 'Ctrl + Alt + Scroll up', 'Help']);
// One key cannot answer two tokens.
assert.deepEqual(find('ctrl c').filter(name => name.endsWith(' left')), []);

assert.deepEqual(find('间距'), ['间距', '外侧左间距']);
assert.deepEqual(find('左 像素'), ['外侧左间距']);

assert.deepEqual(find('zebra'), []);
assert.deepEqual(find('   '), []);

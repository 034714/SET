const test = require('node:test');
const assert = require('node:assert/strict');
const LiveSourcesUI = require('../static/live_sources_ui.js');

test('buildOptions maps valid sources and skips invalid entries', () => {
  const opts = LiveSourcesUI.buildOptions([
    { id: 'binance', label: 'Binance 永续公共行情', kind: 'futures_public', requires_key: false },
    { id: 'gate', label: 'Gate 永续公共行情', kind: 'futures_public', requires_key: false },
    { label: '没有 id 应跳过' },
    { id: '', label: '空 id 应跳过' },
    null,
  ]);
  assert.deepEqual(
    opts.map((o) => o.value),
    ['local', 'binance', 'gate'],
  );
  assert.equal(opts[1].label, 'Binance 永续公共行情');
  assert.equal(opts[1].kind, 'futures_public');
  assert.equal(opts[1].requiresKey, false);
});

test('buildOptions always prepends local even when backend omits it', () => {
  const opts = LiveSourcesUI.buildOptions([
    { id: 'okx', label: 'OKX 永续', kind: 'futures_public', requires_key: false },
  ]);
  assert.equal(opts[0].value, 'local');
  assert.equal(opts[0].kind, 'sim');
  assert.equal(opts[0].requiresKey, false);
  assert.equal(opts[1].value, 'okx');
});

test('buildOptions tolerates non-array input and missing label', () => {
  const opts = LiveSourcesUI.buildOptions(null);
  assert.deepEqual(opts.map((o) => o.value), ['local']);
  const fallback = LiveSourcesUI.buildOptions([{ id: 'binance', kind: 'futures_public' }]);
  assert.equal(fallback[1].label, 'binance');
});

test('sourceHint gives remote and sim guidance, empty for unknown', () => {
  assert.match(LiveSourcesUI.sourceHint('futures_public'), /无需 Key/);
  assert.match(LiveSourcesUI.sourceHint('sim'), /离线/);
  assert.equal(LiveSourcesUI.sourceHint('unknown'), '');
  assert.equal(LiveSourcesUI.sourceHint(undefined), '');
});

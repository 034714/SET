const test = require('node:test');
const assert = require('node:assert/strict');
const LiveGapUI = require('../static/live_gap_ui.js');

test('gapNotice 计数增加时返回提示', () => {
  const prev = { running: true, gap_count: 0 };
  const next = {
    running: true,
    gap_count: 3,
    last_gap: '跳过 3 根缺失 K 线（约 45 分钟），指标按现有 K 线继续，不补造',
  };
  const n = LiveGapUI.gapNotice(prev, next);
  assert.ok(n);
  assert.equal(n.title, '行情出现 K 线缺口');
  assert.match(n.body, /3 根/);
});

test('gapNotice 未增加或未运行返回 null', () => {
  assert.equal(
    LiveGapUI.gapNotice({ running: true, gap_count: 2 }, { running: true, gap_count: 2 }),
    null
  );
  assert.equal(LiveGapUI.gapNotice({}, { running: false, gap_count: 5 }), null);
  assert.equal(LiveGapUI.gapNotice(null, null), null);
});

test('gapNotice 缺 last_gap 时用兜底文案', () => {
  const n = LiveGapUI.gapNotice({ running: true, gap_count: 0 }, { running: true, gap_count: 1 });
  assert.ok(n);
  assert.match(n.body, /1 根/);
});

test('gapBanner 无缺口为空，有缺口返回文案', () => {
  assert.equal(LiveGapUI.gapBanner({ gap_count: 0 }), '');
  assert.equal(LiveGapUI.gapBanner(null), '');
  const b = LiveGapUI.gapBanner({ gap_count: 2, last_gap: '跳过 2 根缺失 K 线' });
  assert.equal(b, '跳过 2 根缺失 K 线');
});

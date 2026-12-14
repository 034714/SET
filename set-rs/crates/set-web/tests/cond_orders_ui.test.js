/*
 * 条件单列表 UI 纯映射断言（node:test，无第三方依赖）。
 * 运行：cd set-rs && node --test crates/set-web/tests/
 */
const test = require('node:test');
const assert = require('node:assert/strict');

const UI = require('../static/cond_orders_ui.js');

test('成交进度：部分成交 50%，全部成交 100%，数量非正为 0', () => {
  assert.equal(UI.fillProgress(2, 1), 0.5);
  assert.equal(UI.fillPercent(2, 1), 50);
  assert.equal(UI.fillProgress(2, 2), 1);
  assert.equal(UI.fillPercent(2, 2), 100);
  assert.equal(UI.fillProgress(0, 1), 0);
  assert.equal(UI.fillPercent(0, 1), 0);
});

test('成交进度：超出数量截断为 1，负数截断为 0', () => {
  assert.equal(UI.fillProgress(2, 3), 1);
  assert.equal(UI.fillPercent(2, 3), 100);
  assert.equal(UI.fillProgress(2, -1), 0);
});

test('Unknown 文案明确人工核对且不自动推进；拒绝/撤单失败标签正确', () => {
  const unknown = UI.statusMeta('unknown');
  assert.equal(unknown.label, '状态未知');
  assert.match(unknown.hint, /人工/);
  assert.match(unknown.hint, /不自动推进/);
  assert.equal(UI.statusMeta('rejected').label, '已拒绝');
  assert.equal(UI.statusMeta('cancel_failed').label, '撤单失败');
});

test('未知状态字符串回退为 unknown 元数据', () => {
  const meta = UI.statusMeta('some_future_status');
  assert.equal(meta.label, '状态未知');
});

test('撤单状态门控：待触发/已触发/部分成交可撤；其余禁用', () => {
  for (const s of ['pending', 'triggered', 'partially_filled']) {
    assert.equal(UI.cancellable(s), true, s);
  }
  for (const s of [
    'filled',
    'cancel_pending',
    'canceled',
    'cancel_failed',
    'rejected',
    'unknown',
  ]) {
    assert.equal(UI.cancellable(s), false, s);
  }
});

test('改单恒为禁用（后端未开放），title 说明撤旧下新', () => {
  assert.equal(UI.amendable(), false);
  assert.match(UI.amendTitle(), /撤旧单后重新提交/);
});

test('撤单 title 优先级：状态不可撤 > 无单号 > 只读 > 可撤', () => {
  assert.match(UI.cancelTitle('filled', true, true), /当前状态不可撤单/);
  assert.match(UI.cancelTitle('pending', false, true), /回执单号/);
  assert.match(UI.cancelTitle('pending', true, false), /只读/);
  assert.match(UI.cancelTitle('pending', true, true), /撤销该条件单/);
});

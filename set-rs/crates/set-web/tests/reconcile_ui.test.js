/*
 * 对账报告汇总、筛选与自动 / 人工分类断言（node:test，无第三方依赖）。
 * 运行：cd set-rs && node --test crates/set-web/tests/*.test.js
 */
const test = require('node:test');
const assert = require('node:assert/strict');

const UI = require('../static/reconcile_ui.js');

function entry(overrides) {
  return Object.assign(
    {
      kind: 'order',
      bucket: 'pending',
      client_order_id: 'cid-1',
      exchange_order_id: 'ex-1',
      symbol: 'BTCUSDT',
      local_status: 'in_flight',
      exchange_status: 'NEW',
      local_qty: 1,
      exchange_qty: 1,
      local_price: 30000,
      exchange_price: 30000,
      reason: '保持挂单',
      action: 'keep_pending',
      auto_applicable: false,
      requires_manual: false,
      severity: 'info'
    },
    overrides || {}
  );
}

test('summarize 统计一致 / 差异 / 待确认 / 错误四类计数', () => {
  const entries = [
    entry({ bucket: 'consistent' }),
    entry({ bucket: 'diff' }),
    entry({ bucket: 'diff' }),
    entry({ bucket: 'pending' }),
    entry({ bucket: 'error', severity: 'error', action: 'pull_error' })
  ];
  const summary = UI.summarize(entries);
  assert.deepEqual(summary, { consistent: 1, diff: 2, pending: 1, error: 1 });
});

test('filterEntries 按桶筛选；all 返回全部；非法桶归入 pending', () => {
  const entries = [
    entry({ bucket: 'consistent' }),
    entry({ bucket: 'diff' }),
    entry({ bucket: 'pending' }),
    entry({ bucket: 'error' })
  ];
  assert.equal(UI.filterEntries(entries, 'all').length, 4);
  assert.equal(UI.filterEntries(entries, 'diff').length, 1);
  assert.equal(UI.filterEntries(entries, 'pending').length, 1);
  assert.equal(UI.filterEntries(entries, 'error').length, 1);
  assert.equal(UI.bucketOf({ bucket: 'unknown' }), 'pending');
});

test('classify 区分可自动修正与需人工确认', () => {
  const auto = entry({ bucket: 'diff', auto_applicable: true, requires_manual: false });
  const manual = entry({ bucket: 'diff', auto_applicable: false, requires_manual: true });
  const pending = entry({ bucket: 'pending', auto_applicable: false, requires_manual: false });

  assert.deepEqual(UI.classify(auto), { bucket: 'diff', autoApplicable: true, requiresManual: false });
  assert.deepEqual(UI.classify(manual), { bucket: 'diff', autoApplicable: false, requiresManual: true });
  assert.deepEqual(UI.classify(pending), { bucket: 'pending', autoApplicable: false, requiresManual: false });
});

test('errorEntries 仅隔离错误明细；errorMessage 仅对错误态返回文案', () => {
  const ok = entry({ bucket: 'pending', severity: 'info' });
  const err = entry({ bucket: 'error', severity: 'error', reason: 'network timeout' });
  const errors = UI.errorEntries([ok, err]);
  assert.equal(errors.length, 1);
  assert.equal(errors[0].client_order_id, 'cid-1');
  assert.equal(UI.errorMessage(ok), '');
  assert.equal(UI.errorMessage(err), 'network timeout');
});

test('动作标签与处理建议文案覆盖自动 / 人工 / 等待分支', () => {
  assert.equal(UI.actionLabel('mark_filled'), '已确认成交');
  assert.equal(UI.actionLabel('query_again'), '待再次查询确认');
  assert.equal(UI.actionLabel('custom_action'), 'custom_action');
  assert.equal(UI.severityLabel('warn'), '提醒');

  const auto = entry({ auto_applicable: true, requires_manual: false });
  const manual = entry({ requires_manual: true });
  const waiting = entry({});
  assert.match(UI.handlingHint(auto), /本地状态/);
  assert.match(UI.handlingHint(manual), /人工确认/);
  assert.match(UI.handlingHint(waiting), /等待/);
});

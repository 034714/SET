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

test('disposition 区分自动修正 / 人工确认 / 等待；manualTarget 路由到对应面板', () => {
  const auto = entry({ auto_applicable: true, requires_manual: false });
  const manualOrder = entry({ requires_manual: true, kind: 'order' });
  const manualTrigger = entry({ requires_manual: true, kind: 'conditional' });
  const manualPos = entry({ requires_manual: true, kind: 'position' });
  const waiting = entry({});

  assert.equal(UI.disposition(auto), 'auto');
  assert.equal(UI.disposition(manualOrder), 'manual');
  assert.equal(UI.disposition(waiting), 'wait');

  assert.equal(UI.manualTarget(manualOrder), 'orders');
  assert.equal(UI.manualTarget(manualTrigger), 'triggers');
  assert.equal(UI.manualTarget(manualPos), 'positions');
  assert.equal(UI.manualTarget({ kind: 'unknown' }), 'none');
});

test('自动修正确认文案明确不向交易所发写请求；单号可选携带', () => {
  const text = UI.applyConfirmText(entry({ client_order_id: 'cid-9' }));
  assert.match(text, /本地幂等记录/);
  assert.match(text, /不会向交易所下单、撤单或改单/);
  assert.match(text, /cid-9/);
  assert.doesNotMatch(UI.applyConfirmText(entry({ client_order_id: null })), /单号/);
});

test('间隔开关与描述、状态标签覆盖关闭 / 开启 / 成功 / 失败分支', () => {
  assert.equal(UI.intervalEnabled(0), false);
  assert.equal(UI.intervalEnabled(300), true);
  assert.equal(UI.describeInterval(0), '关闭');
  assert.equal(UI.describeInterval(120), '每 2 分钟');
  assert.equal(UI.describeInterval(3600), '每 1 小时');

  assert.match(UI.statusText('ok'), /成功/);
  assert.match(UI.statusText('error'), /失败/);
  assert.match(UI.statusText('disabled'), /关闭/);
});

test('本地修正模式解析：none / local / auto 别名，缺省跟随开关', () => {
  assert.equal(UI.resolveApplyMode('none', true), 'none');
  assert.equal(UI.resolveApplyMode('local', false), 'local');
  assert.equal(UI.resolveApplyMode('auto', false), 'local');
  assert.equal(UI.resolveApplyMode(null, true), 'local');
  assert.equal(UI.resolveApplyMode(null, false), 'none');
  assert.equal(UI.resolveApplyMode('bogus', true), 'local');
  assert.equal(UI.resolveApplyMode('bogus', false), 'none');
});

test('审计来源标签与变更摘要（before → after，附单号）', () => {
  assert.equal(UI.sourceLabel('on_demand'), '按需触发');
  assert.equal(UI.sourceLabel('scheduled'), '后台定时');
  assert.equal(UI.sourceLabel('manual'), '人工确认');
  assert.equal(UI.sourceLabel('other'), 'other');

  const text = UI.auditText({
    symbol: 'BTCUSDT',
    field: 'status',
    before: 'in_flight',
    after: 'success',
    client_order_id: 'cid-7'
  });
  assert.match(text, /in_flight → success/);
  assert.match(text, /cid-7/);
  assert.equal(UI.auditText(null), '');
});

test('summaryTotal 汇总四类计数；空对象或非法输入返回 0', () => {
  assert.equal(UI.summaryTotal({ consistent: 2, diff: 1, pending: 3, error: 1 }), 7);
  assert.equal(UI.summaryTotal({}), 0);
  assert.equal(UI.summaryTotal(null), 0);
  assert.equal(UI.summaryTotal({ consistent: 'x' }), 0);
});

test('hasReconcileIssue：仅一致 / 待确认无问题；存在 diff 或 error 判定为需关注', () => {
  assert.equal(UI.hasReconcileIssue({ consistent: 2, pending: 1 }), false);
  assert.equal(UI.hasReconcileIssue({ diff: 1, pending: 1 }), true);
  assert.equal(UI.hasReconcileIssue({ error: 1 }), true);
  assert.equal(UI.hasReconcileIssue(null), false);
});

test('严重级别、错误兜底文案与状态标签覆盖默认分支', () => {
  assert.equal(UI.severityLabel('info'), '信息');
  assert.equal(UI.severityLabel('error'), '错误');
  assert.equal(UI.severityLabel('unknown'), '信息');

  const fallback = UI.errorMessage(entry({ bucket: 'error', severity: 'error', reason: null }));
  assert.match(fallback, /网络或凭据/);
  assert.equal(UI.statusText('idle'), '等待下次对账');
  assert.equal(UI.statusText('unknown'), '尚未对账');
});

test('人工面板路由覆盖成交 / 幂等记录与未知类型', () => {
  assert.equal(UI.manualTarget({ kind: 'fill' }), 'orders');
  assert.equal(UI.manualTarget({ kind: 'idempotent' }), 'orders');
  assert.equal(UI.manualTarget(null), 'none');
});

test('间隔描述覆盖分钟与小时；审计摘要补齐缺失字段默认值', () => {
  assert.equal(UI.describeInterval(90), '每 2 分钟');
  assert.equal(UI.describeInterval(7200), '每 2 小时');

  const text = UI.auditText({ client_order_id: 'cid-empty' });
  assert.match(text, /BTCUSDT|—/);
  assert.match(text, /status/);
  assert.match(text, /cid-empty/);
});

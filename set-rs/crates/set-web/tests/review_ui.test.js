/*
 * 复盘状态、订单 / 盈亏标签、交易能力保守判断与错误提示纯函数测试。
 * 运行：cd set-rs && node --test crates/set-web/tests/*.test.js
 */
const test = require('node:test');
const assert = require('node:assert/strict');

const UI = require('../static/review_ui.js');

test('复盘与订单状态标签覆盖已知枚举，未知状态保守回退', () => {
  assert.equal(UI.reviewStatusLabel('pending'), '待处理');
  assert.equal(UI.reviewStatusLabel('accepted'), '风控通过');
  assert.equal(UI.reviewStatusLabel('filled'), '已成交');
  assert.equal(UI.reviewStatusLabel('closed'), '已平仓');
  assert.equal(UI.reviewStatusLabel('rejected'), '已拒绝');
  assert.equal(UI.reviewStatusLabel('unknown'), 'unknown');

  assert.equal(UI.orderStatusLabel('pending'), '挂单等待');
  assert.equal(UI.orderStatusLabel('partially_filled'), '部分成交');
  assert.equal(UI.orderStatusLabel('filled'), '已成交');
  assert.equal(UI.orderStatusLabel('canceled'), '已撤销');
  assert.equal(UI.orderStatusLabel('rejected'), '已拒绝');
  assert.equal(UI.orderStatusLabel('bogus'), '未知状态');
});

test('净 R 盈亏分类与格式化：正盈利、负亏损、零持平、缺失未结算', () => {
  assert.deepEqual(UI.pnlState(2.5), { kind: 'win', label: '盈利', netR: 2.5 });
  assert.deepEqual(UI.pnlState(-1.25), { kind: 'loss', label: '亏损', netR: -1.25 });
  assert.deepEqual(UI.pnlState(0), { kind: 'flat', label: '持平', netR: 0 });
  assert.deepEqual(UI.pnlState(null), { kind: 'flat', label: '未结算', netR: null });

  assert.equal(UI.formatNetR(2.5), '+2.50R');
  assert.equal(UI.formatNetR(-1.25), '-1.25R');
  assert.equal(UI.formatNetR(NaN), '—');
  assert.equal(UI.formatNetR(undefined), '—');
});

test('行情模式：paper / readonly / unavailable 分别映射；未知模式不开放', () => {
  assert.equal(UI.marketModeLabel('paper'), '模拟盘');
  assert.equal(UI.marketModeLabel('readonly'), '只读查询');
  assert.equal(UI.marketModeLabel('disconnected'), '未接通');
  assert.equal(UI.marketModeLabel('mt5'), '未接通');
  assert.equal(UI.marketModeLabel(''), '未接通');
});

test('交易能力仅在行情和交易都明确为 true 时开启；缺失或 false 保持关闭', () => {
  const off = UI.tradingCapability({ market_available: true, trading_available: false });
  assert.equal(off.enabled, false);
  assert.match(off.reason, /未明确可用/);

  const missing = UI.tradingCapability({});
  assert.equal(missing.enabled, false);
  assert.equal(missing.label, '交易未接通');

  const on = UI.tradingCapability({ market_available: true, trading_available: true });
  assert.equal(on.enabled, true);
  assert.match(on.reason, /风控和二次确认/);
});

test('信号过期判断只依据有效期与当前时间；缺少有效期不判定过期', () => {
  assert.equal(UI.signalExpired({ expires_at: 1000 }, 1200), true);
  assert.equal(UI.signalExpired({ expires_at: 1000 }, 900), false);
  assert.equal(UI.signalExpired({}, 1200), false);
  assert.equal(UI.signalExpired({ expires_at: 'bad' }, 1200), false);
});

test('错误提示保留后端错误文本，并始终标记未确认成功', () => {
  const notice = UI.errorNotice({ error: '风控快照不可用' }, '默认失败');
  assert.equal(notice.level, 'err');
  assert.equal(notice.confirmed, false);
  assert.equal(notice.detail, '风控快照不可用');

  const fallback = UI.errorNotice({}, '默认失败');
  assert.equal(fallback.detail, '默认失败');
});

test('复盘行安全提取状态、标的、方向与盈亏，不补造缺失价格或数量', () => {
  const row = UI.reviewRow({
    id: 3,
    status: 'closed',
    symbol: 'BTCUSDT',
    side: 'long',
    reason: '突破上轨',
    reject_kind: null,
    net_r: 1.4,
  });
  assert.equal(row.id, 3);
  assert.equal(row.status, '已平仓');
  assert.equal(row.symbol, 'BTCUSDT');
  assert.equal(row.pnl.kind, 'win');
  assert.equal(row.netR, '+1.40R');

  const empty = UI.reviewRow(null);
  assert.equal(empty.symbol, '—');
  assert.equal(empty.netR, '—');
});

test('复盘摘要计数卡片：缺失或非法计数按 0，盈利亏损分色', () => {
  const chips = UI.reviewSummaryChips({ total: 12, closed: 5, wins: 3, losses: 2, pending: 1, rejected: 4 });
  const byLabel = Object.fromEntries(chips.map(c => [c.label, c]));
  assert.equal(byLabel['总记录'].value, 12);
  assert.equal(byLabel['盈利'].value, 3);
  assert.equal(byLabel['亏损'].value, 2);
  assert.equal(byLabel['盈利'].tone, 'win');
  assert.equal(byLabel['亏损'].tone, 'loss');

  const empty = UI.reviewSummaryChips(null);
  assert.ok(empty.every(c => c.value === 0));
  const bad = UI.reviewSummaryChips({ total: 'x', wins: -3 });
  assert.equal(bad[0].value, 0);
  assert.equal(bad.find(c => c.label === '盈利').value, 0);
});

test('恢复报告：完整时显示状态完整，缺口时保守拦截并列出缺口', () => {
  const ok = UI.recoveryView({ restored: true, fail_closed: false, missing_active_orders: 0, missing_position: false, missing_fills: 0, message: '完整' });
  assert.equal(ok.failClosed, false);
  assert.equal(ok.restored, true);
  assert.equal(ok.tone, 'ok');
  assert.equal(ok.label, '状态完整');

  const blocked = UI.recoveryView({ restored: false, fail_closed: true, missing_active_orders: 2, missing_position: true, missing_fills: 1, message: '有缺口' });
  assert.equal(blocked.failClosed, true);
  assert.equal(blocked.tone, 'err');
  assert.equal(blocked.label, '保守拦截中');
  assert.equal(blocked.missingActiveOrders, 2);
  assert.equal(blocked.missingPosition, true);
  assert.equal(blocked.missingFills, 1);

  const missing = UI.recoveryView(null);
  assert.equal(missing.failClosed, true);
  assert.equal(missing.missingActiveOrders, 0);
  assert.match(missing.message, /缺口/);
});

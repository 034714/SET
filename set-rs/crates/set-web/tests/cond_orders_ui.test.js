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

test('fillInfo：全部成交，剩余为 0，均价保留', () => {
  const info = UI.fillInfo({ qty: 2, filledQty: 2, avgPrice: 101.5, status: 'filled' });
  assert.equal(info.valid, true);
  assert.equal(info.state, 'filled');
  assert.equal(info.executed, 2);
  assert.equal(info.remaining, 0);
  assert.equal(info.avgPrice, 101.5);
  assert.equal(info.percent, 100);
  assert.equal(info.progress, 1);
  assert.match(info.reason, /全部成交/);
});

test('fillInfo：部分成交，剩余量与均价进入原因文案', () => {
  const info = UI.fillInfo({ qty: 4, filledQty: 1.5, avgPrice: 98.2, status: 'partially_filled' });
  assert.equal(info.state, 'partial');
  assert.equal(info.executed, 1.5);
  assert.equal(info.remaining, 2.5);
  assert.equal(info.avgPrice, 98.2);
  assert.equal(info.percent, 38);
  assert.match(info.reason, /部分成交，剩余 2\.5/);
  assert.match(info.reason, /均价 98\.2/);
});

test('fillInfo：尚未成交时剩余等于总量，状态文案沿用状态元数据', () => {
  const info = UI.fillInfo({ qty: 3, filledQty: 0, avgPrice: null, status: 'pending' });
  assert.equal(info.state, 'open');
  assert.equal(info.executed, 0);
  assert.equal(info.remaining, 3);
  assert.equal(info.avgPrice, null);
  assert.equal(info.percent, 0);
  assert.equal(info.text, '待触发');
  assert.match(info.reason, /尚未成交/);
});

test('fillInfo：数量为 0、缺失或非法时返回 invalid 且不抛错', () => {
  for (const bad of [0, -1, '', 'abc', null, undefined]) {
    const info = UI.fillInfo({ qty: bad, filledQty: 1, avgPrice: 100, status: 'pending' });
    assert.equal(info.valid, false, String(bad));
    assert.equal(info.state, 'invalid');
    assert.equal(info.executed, 0);
    assert.equal(info.remaining, 0);
    assert.equal(info.avgPrice, null);
    assert.equal(info.percent, 0);
    assert.match(info.reason, /数量/);
  }
});

test('fillInfo：均价缺失返回 null；负成交截断为 0；超量成交剩余截断为 0', () => {
  const noAvg = UI.fillInfo({ qty: 2, filledQty: 1, avgPrice: 0, status: 'partially_filled' });
  assert.equal(noAvg.avgPrice, null);
  assert.match(noAvg.reason, /均价缺失/);

  const negFilled = UI.fillInfo({ qty: 2, filledQty: -1, status: 'pending' });
  assert.equal(negFilled.executed, 0);
  assert.equal(negFilled.remaining, 2);
  assert.equal(negFilled.state, 'open');

  const overFilled = UI.fillInfo({ qty: 2, filledQty: 5, avgPrice: 50, status: 'filled' });
  assert.equal(overFilled.remaining, 0);
  assert.equal(overFilled.state, 'filled');
  assert.equal(overFilled.percent, 100);
});

test('filterOrders：all/open/partial/closed 分组与精确状态筛选', () => {
  const orders = [
    { status: 'pending' },
    { status: 'triggered' },
    { status: 'cancel_pending' },
    { status: 'partially_filled' },
    { status: 'filled' },
    { status: 'canceled' },
    { status: 'rejected' },
    { status: 'unknown' },
  ];
  assert.equal(UI.filterOrders(orders, 'all').length, 8);
  assert.deepEqual(
    UI.filterOrders(orders, 'open').map((o) => o.status),
    ['pending', 'triggered', 'cancel_pending']
  );
  assert.deepEqual(
    UI.filterOrders(orders, 'partial').map((o) => o.status),
    ['partially_filled']
  );
  assert.deepEqual(
    UI.filterOrders(orders, 'closed').map((o) => o.status),
    ['filled', 'canceled', 'rejected']
  );
  assert.deepEqual(
    UI.filterOrders(orders, 'pending').map((o) => o.status),
    ['pending']
  );
  assert.deepEqual(UI.filterOrders(null, 'all'), []);
});

test('交易所支持判定与降级提示：已支持返回 null，未支持返回中文提示且大小写不敏感', () => {
  const supported = ['binance', 'gate'];
  assert.equal(UI.exchangeSupported('BINANCE', supported), true);
  assert.equal(UI.exchangeSupported('okx', supported), false);
  assert.equal(UI.exchangeHint('binance', supported), null);
  assert.match(UI.exchangeHint('okx', supported), /暂未接入条件单/);
  assert.deepEqual(UI.filterOrders(undefined, 'open'), []);
});

test('formatTriggerTime：秒 / 毫秒 / ISO / Date 输出一致；非法输入返回 null', () => {
  const sec = 1734357274;
  const ms = sec * 1000;
  const iso = new Date(ms).toISOString();
  const re = /^\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}$/;
  assert.match(UI.formatTriggerTime(sec), re);
  assert.equal(UI.formatTriggerTime(sec), UI.formatTriggerTime(ms));
  assert.equal(UI.formatTriggerTime(ms), UI.formatTriggerTime(iso));
  assert.equal(UI.formatTriggerTime(ms), UI.formatTriggerTime(new Date(ms)));
  for (const bad of [null, undefined, '', 'not-a-date', NaN, Infinity, {}]) {
    assert.equal(UI.formatTriggerTime(bad), null, String(bad));
  }
});

test('failureReasonLabel：非失败状态返回 null；空原因按状态兜底；已知码翻译，未知码原样回传', () => {
  assert.equal(UI.failureReasonLabel('pending', 'x'), null);
  assert.equal(UI.failureReasonLabel('filled', 'x'), null);
  assert.match(UI.failureReasonLabel('rejected', ''), /拒绝/);
  assert.match(UI.failureReasonLabel('cancel_failed', ''), /撤单/);
  assert.match(UI.failureReasonLabel('rejected', 'insufficient_balance'), /余额/);
  assert.match(UI.failureReasonLabel('cancel_failed', 'RATE_LIMITED'), /限流/);
  assert.equal(
    UI.failureReasonLabel('rejected', '  custom_unknown_error  '),
    'custom_unknown_error'
  );
});

test('状态归一化处理空白与大小写；未知状态回退 unknown 元数据', () => {
  assert.equal(UI.normalizeStatus('  Pending '), 'pending');
  assert.equal(UI.normalizeStatus(''), 'unknown');
  assert.equal(UI.normalizeStatus(null), 'unknown');
  assert.equal(UI.statusMeta('  CANCELED ').label, '已撤单');
});

test('交易所支持集合兼容 Set；空交易所与未命中交易所不视为支持', () => {
  const supported = new Set(['Binance', 'Gate']);
  assert.equal(UI.exchangeSupported('gate', supported), true);
  assert.equal(UI.exchangeSupported('', supported), false);
  assert.equal(UI.exchangeSupported('okx', supported), false);
  assert.match(UI.exchangeHint('okx', supported), /只读/);
});

test('筛选器排除未知 / 未匹配状态；非法订单状态归一为 unknown 参与未知桶', () => {
  const orders = [{ status: 'pending' }, { status: null }, { status: 'unknown' }];
  assert.equal(UI.filterOrders(orders, 'pending').length, 1);
  assert.equal(UI.filterOrders(orders, 'unknown').length, 2);
  assert.equal(UI.filterOrders(orders, 'filled').length, 0);
});

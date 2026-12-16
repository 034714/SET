/*
 * 图表拖拽预览换算、风险 / 盈亏比、限额 / 线序校验与确认状态机断言（node:test，无第三方依赖）。
 * 运行：cd set-rs && node --test crates/set-web/tests/*.test.js
 */
const test = require('node:test');
const assert = require('node:assert/strict');

const UI = require('../static/chart_drag_ui.js');

test('像素 ↔ 价格换算互逆；数量 / 名义价值按合约面值与精度换算', () => {
  const price = UI.pixelToPrice(50, 100, 200, 100, 0);
  assert.equal(price, 150);
  const y = UI.priceToPixel(150, 100, 200, 100, 0);
  assert.equal(y, 50);

  // 名义 30000、价格 30000、合约面值 1 → 数量 1。
  assert.equal(UI.qtyFromNotional(30000, 30000, 1, 0, 3), 1);
  // 数量 tick=0.1 吸附。
  assert.equal(UI.qtyFromNotional(30005, 30000, 1, 0.1, 3), 1);
  // 合约面值 10：名义 / (价格 * 面值)。
  assert.equal(UI.qtyFromNotional(300000, 30000, 10, 0, 3), 1);

  assert.equal(UI.notionalFromQty(2, 30000, 1), 60000);
  assert.equal(UI.notionalFromQty(2, 30000, 10), 600000);

  // 非法 / 零 / 负数量与价格返回 null。
  assert.equal(UI.qtyFromNotional(-1, 30000, 1, 0, 3), null);
  assert.equal(UI.qtyFromNotional(30000, 0, 1, 0, 3), null);
  assert.equal(UI.notionalFromQty(0, 30000, 1), null);
  assert.equal(UI.notionalFromQty(1, -30000, 1), null);

  // 价格 tick 吸附；非法价格返回 null。
  assert.equal(UI.roundPrice(30001.5, 1, 0), 30002);
  assert.equal(UI.roundPrice(-1, 1, 0), null);
});

test('roundQty：tick 吸附 / 小数位取整；零、负、非法数量返回 null', () => {
  assert.ok(Math.abs(UI.roundQty(1.234, 0.1) - 1.2) < 1e-9);
  assert.equal(UI.roundQty(5.6, 1), 6);
  assert.equal(UI.roundQty(1.2346, 0, 3), 1.235);
  assert.equal(UI.roundQty(1.2, 0, 2), 1.2);
  for (const bad of [0, -1, NaN, 'abc', null]) {
    assert.equal(UI.roundQty(bad, 0.1, 3), null, String(bad));
  }
});

test('风险金额与盈亏比：多空方向对称；缺少止损时风险为空', () => {
  const long = UI.buildPreview({
    side: 'long', entry: 30000, sl: 29500, tp1: 30500,
    qty: 1, price: 30000, contractSize: 1, maxNotional: 100000
  });
  assert.equal(long.valid, true);
  assert.equal(long.riskAmount, 500);
  assert.equal(long.rewardRiskRatio, 1);

  const short = UI.buildPreview({
    side: 'short', entry: 30000, sl: 30500, tp1: 29500,
    qty: 1, price: 30000, contractSize: 1, maxNotional: 100000
  });
  assert.equal(short.riskAmount, 500);
  assert.equal(short.rewardRiskRatio, 1);

  const noSl = UI.buildPreview({
    side: 'long', entry: 30000, sl: 0, tp1: 30500,
    qty: 1, price: 30000, contractSize: 1, maxNotional: 100000
  });
  assert.equal(noSl.riskAmount, null);
  assert.equal(noSl.rewardRiskRatio, null);
});

test('超限 / 线序错误 / 精度未取整均使预览无效并给出原因', () => {
  const overLimit = UI.buildPreview({
    side: 'long', entry: 30000, sl: 29500, tp1: 30500,
    qty: 2, price: 30000, contractSize: 1, maxNotional: 50000
  });
  assert.equal(overLimit.valid, false);
  assert.equal(overLimit.withinLimits, false);
  assert.match(overLimit.reason, /限额/);

  const badOrder = UI.buildPreview({
    side: 'long', entry: 30000, sl: 30500, tp1: 30500,
    qty: 1, price: 30000, contractSize: 1, maxNotional: 100000
  });
  assert.equal(badOrder.valid, false);
  assert.equal(badOrder.lineOrder.valid, false);
  assert.match(badOrder.reason, /SL|止损/);

  const badPrecision = UI.buildPreview({
    side: 'long', entry: 30000, sl: 29500, tp1: 30500,
    qty: 1.23456, price: 30000, qtyDecimals: 2,
    contractSize: 1, maxNotional: 100000
  });
  assert.equal(badPrecision.valid, false);
  assert.equal(badPrecision.precisionOk, false);
  assert.match(badPrecision.reason, /精度/);

  // 非法数量 / 价格直接基础校验失败。
  const badBase = UI.buildPreview({ qty: 0, price: 30000 });
  assert.equal(badBase.valid, false);
  assert.equal(badBase.riskAmount, null);
});

test('状态机：draft→preview→confirmed/cancelled；失败保留单号与参数，重试回 draft', () => {
  let st = UI.createDragState('cid-1');
  assert.equal(st.state, 'draft');
  assert.equal(UI.canConfirm(st), false);

  const params = { price: 30100, qty: 1 };
  let r = UI.transitionDrag(st, 'preview', params);
  assert.equal(r.ok, true);
  assert.equal(r.state, 'preview');
  assert.deepEqual(r.params, params);
  assert.equal(UI.canConfirm(r), true);

  // draft 直接 confirm 属非法迁移，状态不变。
  const illegal = UI.transitionDrag(st, 'confirm');
  assert.equal(illegal.ok, false);
  assert.equal(illegal.state, 'draft');

  r = UI.transitionDrag(r, 'confirm');
  assert.equal(r.state, 'confirmed');
  assert.equal(UI.isTerminal(r), true);
  assert.equal(r.clientOrderId, 'cid-1');

  // 取消路径。
  let c = UI.transitionDrag(UI.createDragState('cid-2'), 'preview', params);
  c = UI.transitionDrag(c, 'cancel');
  assert.equal(c.state, 'cancelled');
  assert.equal(UI.isTerminal(c), true);

  // 失败：保留原参数与 client_order_id，不自动重试。
  let f = UI.transitionDrag(UI.createDragState('cid-3'), 'preview', params);
  f = UI.transitionDrag(f, 'fail', { error: '网络超时' });
  assert.equal(f.state, 'failed');
  assert.equal(f.clientOrderId, 'cid-3');
  assert.deepEqual(f.retained.params, params);
  assert.equal(f.retained.clientOrderId, 'cid-3');
  assert.match(f.lastError, /保留原参数与单号/);
  assert.equal(UI.canConfirm(f), false);

  // 失败态不能直接 confirm；retry 回 draft 并保留快照。
  const retryBlocked = UI.transitionDrag(f, 'confirm');
  assert.equal(retryBlocked.ok, false);
  const back = UI.transitionDrag(f, 'retry');
  assert.equal(back.state, 'draft');
  assert.equal(back.clientOrderId, 'cid-3');
  assert.deepEqual(back.params, params);
  assert.equal(back.lastError, null);
});

test('clampPrice：越界钳制到上下边界，精度取整；非法价格返回 null', () => {
  assert.equal(
    UI.clampPrice(30001.6, { minPrice: 30000, maxPrice: 30100, priceTick: 1 }),
    30002
  );
  assert.equal(UI.clampPrice(29000, { minPrice: 30000, maxPrice: 30100 }), 30000);
  assert.equal(UI.clampPrice(30200, { minPrice: 30000, maxPrice: 30100 }), 30100);
  assert.equal(UI.clampPrice(-1, { minPrice: 1 }), null);
});

test('clampQty：下限 / 上限钳制与精度取整；非法数量返回 null', () => {
  assert.equal(
    UI.clampQty(0.05, { minQty: 0.1, maxQty: 5, qtyTick: 0.1 }),
    0.1
  );
  assert.equal(UI.clampQty(10, { minQty: 0.1, maxQty: 5, qtyTick: 0.1 }), 5);
  assert.ok(Math.abs(UI.clampQty(1.234, { qtyTick: 0.1 }) - 1.2) < 1e-9);
  assert.equal(UI.clampQty(0, { minQty: 0.1 }), null);
});

test('合约面值非法时名义与数量换算返回 null', () => {
  assert.equal(UI.qtyFromNotional(30000, 30000, 0, 0, 3), null);
  assert.equal(UI.qtyFromNotional(30000, 30000, -1, 0, 3), null);
  assert.equal(UI.notionalFromQty(1, 30000, 0), null);
  assert.equal(UI.notionalFromQty(1, 30000, -1), null);
});

test('钳制在无边界时只做精度取整；边界缺失不额外限制', () => {
  assert.equal(UI.clampPrice(30001.234, { priceDecimals: 2 }), 30001.23);
  assert.ok(Math.abs(UI.clampQty(1.234, { qtyDecimals: 2 }) - 1.23) < 1e-9);
});

test('状态机容忍空状态；未知事件保持 draft；无快照失败重试不伪造参数', () => {
  const params = { price: 30100, qty: 1 };
  const empty = UI.transitionDrag(null, 'preview', params);
  assert.equal(empty.ok, true);
  assert.equal(empty.state, 'preview');

  const unknown = UI.transitionDrag(UI.createDragState(null), 'retry');
  assert.equal(unknown.ok, false);
  assert.equal(unknown.state, 'draft');

  const failed = UI.transitionDrag(UI.transitionDrag(null, 'preview'), 'fail');
  const retry = UI.transitionDrag(failed, 'retry');
  assert.equal(retry.state, 'draft');
  assert.equal(retry.params, null);
  assert.deepEqual(retry.retained, { params: null, clientOrderId: null });
});

test('缺少止盈价时仍计算止损风险金额，但盈亏比为空', () => {
  const preview = UI.buildPreview({
    side: 'long', entry: 30000, sl: 29500,
    qty: 1, price: 30000, contractSize: 1, maxNotional: 100000
  });
  assert.equal(preview.valid, true);
  assert.equal(preview.riskAmount, 500);
  assert.equal(preview.rewardRiskRatio, null);
});

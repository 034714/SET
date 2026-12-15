/*
 * 图表价格线几何、命中、tick 取整、线序校验与未变化判定断言（node:test，无第三方依赖）。
 * 运行：cd set-rs && node --test crates/set-web/tests/*.test.js
 */
const test = require('node:test');
const assert = require('node:assert/strict');

const UI = require('../static/chart_lines_ui.js');

test('价格 ↔ 像素 y 线性换算：中点 / 上下边界，且互逆', () => {
  const yMid = UI.priceToY(150, 100, 200, 100, 0);
  assert.equal(yMid, 50);
  assert.equal(UI.priceToY(100, 100, 200, 100, 0), 100);
  assert.equal(UI.priceToY(200, 100, 200, 100, 0), 0);

  assert.equal(UI.yToPrice(50, 100, 200, 100, 0), 150);
  assert.equal(UI.yToPrice(100, 100, 200, 100, 0), 100);
  assert.equal(UI.yToPrice(0, 100, 200, 100, 0), 200);

  const round = UI.yToPrice(UI.priceToY(137.5, 100, 200, 100, 0), 100, 200, 100, 0);
  assert.ok(Math.abs(round - 137.5) < 1e-9);
});

test('换算：价格越界钳制到边距内；非法输入返回 null', () => {
  const low = UI.priceToY(50, 100, 200, 100, 0);
  assert.equal(low, 100);
  const high = UI.priceToY(250, 100, 200, 100, 0);
  assert.equal(high, 0);

  const padded = UI.priceToY(150, 100, 200, 100, 10);
  assert.equal(padded, 50);
  assert.equal(UI.priceToY(100, 100, 200, 100, 10), 90);

  for (const bad of [
    [NaN, 100, 200, 100, 0],
    [150, NaN, 200, 100, 0],
    [150, 100, 100, 100, 0],
    [150, 200, 100, 100, 0],
    [150, 100, 200, -5, 0],
  ]) {
    assert.equal(UI.priceToY(...bad), null);
    assert.equal(UI.yToPrice(...bad), null);
  }
});

test('命中判定：按输入数组顺序返回首条命中；半径外 / 非法输入返回 null', () => {
  const lines = [
    { kind: 'entry', y: 100 },
    { kind: 'stop', y: 103 },
    { kind: 'tp1', y: 130 },
  ];
  assert.equal(UI.hitLine(101, lines, 4).kind, 'entry');
  assert.equal(UI.hitLine(103, lines, 2).kind, 'stop');
  assert.equal(UI.hitLine(119, lines, 4), null);
  assert.equal(UI.hitLine(100, null, 4), null);
  assert.equal(UI.hitLine(100, lines, 0), null);
  assert.equal(UI.hitLine(NaN, lines, 4), null);
});

test('tick 取整：tickSize 正数吸附到整数倍；否则按价格量级小数位', () => {
  assert.equal(UI.snapPrice(100.3, 0.5), 100.5);
  assert.equal(UI.snapPrice(100.2, 0.5), 100);
  assert.equal(UI.snapPrice(123.456789, null), 123.46);
  assert.equal(UI.snapPrice(12.345678, null), 12.3457);
  assert.equal(UI.snapPrice(0.0512345, null), 0.051235);
  assert.equal(UI.snapPrice(NaN, 0.5), null);

  assert.equal(UI.decimalsForPrice(150), 2);
  assert.equal(UI.decimalsForPrice(12.3), 4);
  assert.equal(UI.decimalsForPrice(0.05), 6);
  assert.equal(UI.decimalsForPrice(0.0005), 8);
  assert.equal(UI.roundToDecimals(3.14159, 2), 3.14);
});

test('线序校验：多头 SL<入场<TP1、空头 SL>入场>TP1；缺止损 / TP 不约束', () => {
  assert.deepEqual(
    UI.validateLineOrder({ side: 'long', entry: 100, sl: 95, tp1: 110 }),
    { valid: true, reason: '' },
  );
  const longBad = UI.validateLineOrder({ side: 'long', entry: 100, sl: 105, tp1: 110 });
  assert.equal(longBad.valid, false);
  assert.equal(longBad.reason, '多头需 SL<入场<TP1');

  assert.deepEqual(
    UI.validateLineOrder({ side: 'short', entry: 100, sl: 105, tp1: 90 }),
    { valid: true, reason: '' },
  );
  const shortBad = UI.validateLineOrder({ side: 'short', entry: 100, sl: 95, tp1: 90 });
  assert.equal(shortBad.valid, false);
  assert.equal(shortBad.reason, '空头需 SL>入场>TP1');

  const missing = UI.validateLineOrder({ side: 'long', entry: 100, sl: 95 });
  assert.equal(missing.valid, true);
  const noEntry = UI.validateLineOrder({ side: 'long', entry: 0, sl: 95, tp1: 110 });
  assert.equal(noEntry.valid, false);
  assert.equal(noEntry.reason, '价格必须大于 0');
});

test('未变化判定：数值逐项相等才视为未变；任一变化或快照缺失返回 false', () => {
  const prev = { entry: 100, sl: 95, tp1: 110, tp2: 115 };
  assert.equal(UI.linesUnchanged(prev, { ...prev }), true);
  assert.equal(UI.linesUnchanged(prev, { entry: 100.5, sl: 95, tp1: 110, tp2: 115 }), false);
  assert.equal(UI.linesUnchanged(prev, null), false);
  assert.equal(UI.linesUnchanged(null, prev), false);
});

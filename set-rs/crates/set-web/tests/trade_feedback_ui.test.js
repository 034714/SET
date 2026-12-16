/*
 * 交易预览与改单响应反馈纯映射断言（node:test，无第三方依赖）。
 * 运行：cd set-rs && node --test crates/set-web/tests/*.test.js
 */
const test = require('node:test');
const assert = require('node:assert/strict');

const UI = require('../static/trade_feedback_ui.js');

test('预览：名义价值 / 手续费 / 预估保证金按杠杆计算', () => {
  const p = UI.orderPreview({ qty: 2, price: 50, feeRate: 0.001, leverage: 10 });
  assert.equal(p.valid, true);
  assert.equal(p.notional, 100);
  assert.equal(p.fee, 0.1);
  assert.equal(p.margin, 10);
});

test('预览：缺少杠杆时保证金为 null；非法输入（0 / 负 / NaN）判定无效', () => {
  const noLev = UI.orderPreview({ qty: 2, price: 50, feeRate: 0.001 });
  assert.equal(noLev.valid, true);
  assert.equal(noLev.margin, null);

  for (const bad of [
    { qty: 0, price: 50 },
    { qty: -1, price: 50 },
    { qty: NaN, price: 50 },
    { qty: 2, price: 0 },
    { qty: 2, price: -3 },
    { qty: 2, price: NaN },
  ]) {
    const r = UI.orderPreview(bad);
    assert.equal(r.valid, false, JSON.stringify(bad));
    assert.equal(r.notional, 0);
    assert.equal(r.margin, null);
  }
});

test('限额判定：未超限 / 超限 / 限额未知 / 非法名义', () => {
  assert.equal(UI.exceedsLimit(80, 100), false);
  assert.equal(UI.exceedsLimit(120, 100), true);
  assert.equal(UI.exceedsLimit(120, null), false);
  assert.equal(UI.exceedsLimit(NaN, 100), false);
  assert.equal(UI.exceedsLimit(-1, 100), false);
});

test('拖拽未变化：数值逐项相等才视为未改动；任一变化或缺字段即提交候选', () => {
  const prev = { price: 50, qty: 2, sl: 45, tp1: 55, tp2: 58 };
  assert.equal(UI.valuesUnchanged(prev, { price: 50, qty: 2, sl: 45, tp1: 55, tp2: 58 }), true);
  assert.equal(UI.valuesUnchanged(prev, { price: 51, qty: 2, sl: 45, tp1: 55, tp2: 58 }), false);
  assert.equal(UI.valuesUnchanged(prev, { price: 50, qty: 3, sl: 45, tp1: 55, tp2: 58 }), false);
  assert.equal(UI.valuesUnchanged(prev, null), false);
  assert.equal(UI.valuesUnchanged(null, prev), false);
});

test('响应映射：saga 未完成必须未确认成功；降级 saga 为警告而非绿色成功', () => {
  const saga = UI.classifyResponse(502, {
    saga_incomplete: true,
    old_order_id: 'o1',
    new_client_order_id: 'c1',
    error: '旧单已撤销、新单未成交',
  });
  assert.equal(saga.kind, 'saga_incomplete');
  assert.equal(saga.level, 'err');
  assert.equal(saga.confirmed, false);
  assert.match(saga.title, /人工核对/);

  const degraded = UI.classifyResponse(200, {
    degraded: true,
    old_order_id: 'o1',
    new_order_id: 'o2',
    note: '撤旧与下新之间存在成交空档。',
  });
  assert.equal(degraded.kind, 'degraded');
  assert.equal(degraded.level, 'warn');
  assert.equal(degraded.confirmed, true);
  assert.match(degraded.detail, /成交空档/);
});

test('响应映射：幂等冲突 / 对账恢复 / 平台不支持 / 普通失败 / 成功', () => {
  const dup = UI.classifyResponse(200, { duplicate: true });
  assert.equal(dup.kind, 'duplicate');
  assert.equal(dup.level, 'warn');
  assert.equal(dup.confirmed, true);

  const recovered = UI.classifyResponse(200, { duplicate: true, recovered: true });
  assert.equal(recovered.kind, 'recovered');
  assert.equal(recovered.level, 'ok');

  const unsupported = UI.classifyResponse(501, {
    supports_trigger: false,
    error: '该交易所条件单暂未适配',
  });
  assert.equal(unsupported.kind, 'unsupported');
  assert.equal(unsupported.supported, false);
  assert.equal(unsupported.confirmed, false);

  const failed = UI.classifyResponse(400, { error: '参数非法' });
  assert.equal(failed.kind, 'error');
  assert.equal(failed.confirmed, false);

  const ok = UI.classifyResponse(200, {});
  assert.equal(ok.kind, 'success');
  assert.equal(ok.confirmed, true);
});

test('sideLabel：long/buy 做多，short/sell 做空，空或未知返回 —', () => {
  assert.equal(UI.sideLabel('long'), '做多');
  assert.equal(UI.sideLabel('BUY'), '做多');
  assert.equal(UI.sideLabel('short'), '做空');
  assert.equal(UI.sideLabel('SELL'), '做空');
  assert.equal(UI.sideLabel(''), '—');
  assert.equal(UI.sideLabel(null), '—');
  assert.equal(UI.sideLabel('unknown'), '—');
});

test('finiteNumber 仅接受有限数值；缺失、字符串和非法数字回退 null', () => {
  assert.equal(UI.finiteNumber(3.5), 3.5);
  assert.equal(UI.finiteNumber('3.5'), 3.5);
  assert.equal(UI.finiteNumber(null), null);
  assert.equal(UI.finiteNumber(undefined), null);
  assert.equal(UI.finiteNumber(NaN), null);
  assert.equal(UI.finiteNumber(Infinity), null);
  assert.equal(UI.finiteNumber('abc'), null);
});

test('预览：负手续费按 0 处理；非正杠杆不生成预估保证金', () => {
  const preview = UI.orderPreview({ qty: 2, price: 50, feeRate: -0.1, leverage: 0 });
  assert.equal(preview.valid, true);
  assert.equal(preview.qty, 2);
  assert.equal(preview.price, 50);
  assert.equal(preview.fee, 0);
  assert.equal(preview.margin, null);
});

test('valuesUnchanged：缺字段或数值非法即视为有变化', () => {
  const prev = { price: 50, qty: 2, sl: 45, tp1: 55, tp2: 58 };
  assert.equal(UI.valuesUnchanged(prev, { price: 50, qty: 2, sl: 45, tp1: 55 }), false);
  assert.equal(UI.valuesUnchanged(prev, { ...prev, qty: NaN }), false);
});

test('响应映射：缺失单号、不支持降级与 HTTP 错误兜底文案不抛异常', () => {
  const saga = UI.classifyResponse(200, { saga_incomplete: true });
  assert.equal(saga.confirmed, false);
  assert.match(saga.detail, /—/);

  const unsupported = UI.classifyResponse(400, { supports_trigger: false });
  assert.equal(unsupported.supported, false);
  assert.match(unsupported.detail, /限价|市价/);

  const degraded = UI.classifyResponse(200, { degraded: true });
  assert.equal(degraded.confirmed, true);
  assert.match(degraded.detail, /—/);

  const httpError = UI.classifyResponse(500, {});
  assert.equal(httpError.confirmed, false);
  assert.equal(httpError.detail, 'HTTP 500');
});

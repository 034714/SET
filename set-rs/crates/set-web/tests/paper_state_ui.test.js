const test = require('node:test');
const assert = require('node:assert/strict');
const PaperStateUI = require('../static/paper_state_ui.js');

const sample = {
  broker: {
    pending: [{ id: 2, status: 'pending' }],
    position: { order_id: 1, qty: 0.1, entry: 100 },
    fills: [{ order_id: 1, price: 100, qty: 0.1 }],
    exits: [{ order_id: 1, price: 105, net_r: 1.0 }],
  },
  summary: { open: 0, closed: 1, wins: 1, losses: 0, net_r: 1.0 },
  realized_net_r: 1.0,
  unrealized_net_r: null,
  last_price: 105,
  pending_count: 1,
  open_qty: 0,
  position_notional: 0,
  margin_used: 10,
};

test('normalizes pending, position, fills, exits and R summary', () => {
  const state = PaperStateUI.normalizeState(sample);
  assert.equal(state.pendingCount, 1);
  assert.equal(state.openQty, 0);
  assert.equal(state.realizedNetR, 1.0);
  assert.equal(state.lastPrice, 105);
  assert.deepEqual(PaperStateUI.pendingOrders(sample), sample.broker.pending);
  assert.deepEqual(PaperStateUI.fills(sample), sample.broker.fills);
  assert.deepEqual(PaperStateUI.exits(sample), sample.broker.exits);
  assert.equal(PaperStateUI.hasPosition(sample), true);
});

test('empty state is safe and reports no position', () => {
  const state = PaperStateUI.normalizeState({});
  assert.equal(state.pendingCount, 0);
  assert.equal(state.openQty, 0);
  assert.equal(state.realizedNetR, 0);
  assert.equal(PaperStateUI.hasPosition({}), false);
  assert.deepEqual(PaperStateUI.fills({}), []);
});

test('failure reason preserves backend error message without hiding it', () => {
  assert.equal(
    PaperStateUI.failureReason(new Error('502 Bad Gateway: upstream unreachable')),
    '行情或模拟状态读取失败：502 Bad Gateway: upstream unreachable'
  );
});

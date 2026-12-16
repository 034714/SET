/*
 * 提交状态机、防重复点击与幂等重试判定断言（node:test，无第三方依赖）。
 * 运行：cd set-rs && node --test crates/set-web/tests/*.test.js
 */
const test = require('node:test');
const assert = require('node:assert/strict');

const UI = require('../static/submit_state_ui.js');

test('提交中拒绝重复点击；非法 submit 迁移保持原状态', () => {
  assert.equal(UI.canSubmit('submitting'), false);
  assert.equal(UI.buttonDisabled('submitting'), true);

  const again = UI.transition('submitting', 'submit');
  assert.equal(again.ok, false);
  assert.equal(again.state, 'submitting');
});

test('成功后不可再提交；succeeded 不重试', () => {
  assert.equal(UI.canSubmit('succeeded'), false);
  assert.equal(UI.buttonDisabled('succeeded'), true);

  const again = UI.transition('succeeded', 'submit');
  assert.equal(again.ok, false);
  assert.equal(again.state, 'succeeded');

  const retry = UI.retryDecision('succeeded', { idempotent: true, sameKey: true });
  assert.equal(retry.retry, false);
});

test('超时仅在持有同一幂等键时允许安全重试；换键不自动重试', () => {
  assert.equal(UI.canSubmit('timeout'), true);
  assert.equal(UI.buttonDisabled('timeout'), false);

  const safe = UI.retryDecision('timeout', { idempotent: true, sameKey: true });
  assert.equal(safe.retry, true);

  const newKey = UI.retryDecision('timeout', { idempotent: true, sameKey: false });
  assert.equal(newKey.retry, false);

  const nonIdem = UI.retryDecision('timeout', { idempotent: false, sameKey: true });
  assert.equal(nonIdem.retry, false);
});

test('duplicate 不自动重试；submit 迁移保持 duplicate', () => {
  assert.equal(UI.canSubmit('duplicate'), false);
  assert.equal(UI.buttonDisabled('duplicate'), true);

  const again = UI.transition('duplicate', 'submit');
  assert.equal(again.ok, false);
  assert.equal(again.state, 'duplicate');

  const retry = UI.retryDecision('duplicate', { idempotent: true, sameKey: true });
  assert.equal(retry.retry, false);
  assert.match(retry.reason, /对账|查询/);
});

test('非法迁移不改变状态且不抛异常；未知状态归一为 idle', () => {
  const bad = UI.transition('idle', 'error');
  assert.equal(bad.ok, false);
  assert.equal(bad.state, 'idle');

  const unknown = UI.transition('bogus', 'success');
  assert.equal(unknown.state, 'idle');
  assert.equal(UI.canSubmit('bogus'), true);
});

test('reset 回到 idle；失败状态可经 submit 重新进入 submitting', () => {
  const resetFailed = UI.transition('failed', 'reset');
  assert.equal(resetFailed.ok, true);
  assert.equal(resetFailed.state, 'idle');

  const resetTimeout = UI.transition('timeout', 'reset');
  assert.equal(resetTimeout.state, 'idle');

  const retry = UI.transition('failed', 'submit');
  assert.equal(retry.ok, true);
  assert.equal(retry.state, 'submitting');
});

test('状态提示与禁用口径一致：idle 可提交且无提示', () => {
  assert.equal(UI.canSubmit('idle'), true);
  assert.equal(UI.buttonDisabled('idle'), false);
  assert.equal(UI.hint('idle'), '');
  assert.match(UI.hint('submitting'), /请勿重复点击/);
  assert.match(UI.hint('duplicate'), /核对|查询/);
});

test('重试判定：提交中 / idle 不重试；失败且缺少幂等条件不自动重试', () => {
  assert.equal(UI.retryDecision('submitting', {}).retry, false);
  assert.equal(UI.retryDecision('idle', {}).retry, false);
  assert.equal(UI.retryDecision('failed', { idempotent: true, sameKey: false }).retry, false);
  assert.equal(UI.retryDecision('failed', { idempotent: false, sameKey: true }).retry, false);
});

test('提示文案覆盖成功、失败与超时分支', () => {
  assert.match(UI.hint('succeeded'), /成功/);
  assert.match(UI.hint('failed'), /可重试/);
  assert.match(UI.hint('timeout'), /幂等键/);
});

test('提交回执迁移：success、error、timeout 进入对应状态', () => {
  assert.equal(UI.transition('submitting', 'success').state, 'succeeded');
  assert.equal(UI.transition('submitting', 'error').state, 'failed');
  assert.equal(UI.transition('submitting', 'timeout').state, 'timeout');
});

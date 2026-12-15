/*
 * 下单 / 撤单 / 改单提交状态机与防重复点击、幂等重试判定（无 DOM / 无网络依赖）。
 *
 * 浏览器中挂载为 `window.SubmitStateUI`；Node 测试环境通过 `module.exports` 导出。
 * 职责：纯状态迁移、按钮禁用与中文提示、超时 / 失败后的安全重试判定。
 * 不发起任何请求，不生成或更换客户端单号；是否复用同一幂等键由调用方保证。
 */
(function (root, factory) {
  const api = factory();
  if (typeof module !== 'undefined' && module.exports) {
    module.exports = api;
  } else {
    root.SubmitStateUI = api;
  }
})(typeof self !== 'undefined' ? self : this, function () {
  'use strict';

  var STATES = ['idle', 'submitting', 'succeeded', 'failed', 'timeout', 'duplicate'];

  /** 归一化未知状态为 idle，避免非法输入导致抛异常。 */
  function normalize(state) {
    return STATES.indexOf(state) >= 0 ? state : 'idle';
  }

  /**
   * 合法迁移表：from → 允许的事件集合。
   * - submit：发起一次提交（idle / failed / timeout 可进入 submitting）；
   * - success / error / timeout / duplicate：提交结果回执；
   * - reset：回到 idle，供表单清空或新委托使用。
   */
  var TRANSITIONS = {
    idle: ['submit', 'reset'],
    submitting: ['success', 'error', 'timeout', 'duplicate', 'reset'],
    succeeded: ['reset'],
    failed: ['submit', 'reset'],
    timeout: ['submit', 'reset'],
    duplicate: ['reset'],
  };

  /**
   * 状态迁移。返回 `{ state, ok, reason }`；
   * 非法迁移不抛异常，返回原状态且 `ok=false`。
   */
  function transition(state, event) {
    var from = normalize(state);
    var allowed = TRANSITIONS[from] || [];
    if (allowed.indexOf(event) < 0) {
      return { state: from, ok: false, reason: '非法迁移：' + from + ' → ' + event };
    }
    var next;
    switch (event) {
      case 'submit':
        next = 'submitting';
        break;
      case 'success':
        next = 'succeeded';
        break;
      case 'error':
        next = 'failed';
        break;
      case 'timeout':
        next = 'timeout';
        break;
      case 'duplicate':
        next = 'duplicate';
        break;
      case 'reset':
        next = 'idle';
        break;
      default:
        return { state: from, ok: false, reason: '未知事件：' + event };
    }
    return { state: next, ok: true, reason: '' };
  }

  /** 是否允许发起提交：仅 idle / failed / timeout；submitting / succeeded / duplicate 禁用。 */
  function canSubmit(state) {
    var s = normalize(state);
    return s === 'idle' || s === 'failed' || s === 'timeout';
  }

  /**
   * 重试判定。返回 `{ retry, reason }`：
   * - 仅 failed / timeout 且仍持有同一幂等键（idempotent && sameKey）时允许安全重试；
   * - duplicate 不自动重试，提示对账 / 查询；succeeded 不重试；submitting 防重复点击。
   */
  function retryDecision(state, opts) {
    var s = normalize(state);
    var o = opts && typeof opts === 'object' ? opts : {};
    var idempotent = o.idempotent === true;
    var sameKey = o.sameKey === true;

    if (s === 'succeeded') {
      return { retry: false, reason: '已提交成功，无需重试' };
    }
    if (s === 'duplicate') {
      return { retry: false, reason: '幂等冲突：请对账 / 查询原订单，不要自动重试' };
    }
    if (s === 'submitting') {
      return { retry: false, reason: '提交中，请勿重复点击' };
    }
    if (s === 'idle') {
      return { retry: false, reason: '尚无失败请求' };
    }
    if (idempotent && sameKey) {
      return { retry: true, reason: '可复用同一客户端单号 / 幂等键安全重试' };
    }
    return { retry: false, reason: '未持有同一幂等键：请先对账，或新建委托' };
  }

  /** 按钮是否禁用。 */
  function buttonDisabled(state) {
    var s = normalize(state);
    return s === 'submitting' || s === 'succeeded' || s === 'duplicate';
  }

  /** 按钮 / 表单中文提示；idle 为空串。 */
  function hint(state) {
    var s = normalize(state);
    switch (s) {
      case 'submitting':
        return '提交中，请勿重复点击';
      case 'succeeded':
        return '已提交成功';
      case 'failed':
        return '提交失败，可重试';
      case 'timeout':
        return '请求超时，可复用同一幂等键重试';
      case 'duplicate':
        return '重复提交已拦截，请核对 / 查询原订单';
      default:
        return '';
    }
  }

  return {
    STATES: STATES,
    initialState: 'idle',
    transition: transition,
    canSubmit: canSubmit,
    retryDecision: retryDecision,
    buttonDisabled: buttonDisabled,
    hint: hint,
  };
});

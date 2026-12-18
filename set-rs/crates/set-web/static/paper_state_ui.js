/*
 * 本地 PaperBroker 状态归一化与失败提示（无 DOM / 无网络依赖）。
 *
 * 浏览器挂载为 `window.PaperStateUI`；Node 测试通过 `module.exports` 导出。
 * 只负责把 `/api/paper/state` 返回的挂单、持仓、成交、平仓事件整理成面板可渲染的结构；
 * 不发起请求，也不生成模拟成交数据。
 */
(function (root, factory) {
  const api = factory();
  if (typeof module !== 'undefined' && module.exports) {
    module.exports = api;
  } else {
    root.PaperStateUI = api;
  }
})(typeof self !== 'undefined' ? self : this, function () {
  'use strict';

  function asNumber(value) {
    const n = Number(value);
    return Number.isFinite(n) ? n : 0;
  }

  function normalizeState(state) {
    const s = state || {};
    const broker = s.broker || {};
    const pending = Array.isArray(broker.pending) ? broker.pending : [];
    const fills = Array.isArray(broker.fills) ? broker.fills : [];
    const exits = Array.isArray(broker.exits) ? broker.exits : [];
    return {
      broker: broker,
      position: broker.position || null,
      pending: pending,
      fills: fills,
      exits: exits,
      summary: s.summary || {},
      realizedNetR: asNumber(s.realized_net_r),
      unrealizedNetR: s.unrealized_net_r == null ? null : asNumber(s.unrealized_net_r),
      lastPrice: s.last_price == null ? null : asNumber(s.last_price),
      pendingCount: asNumber(s.pending_count != null ? s.pending_count : pending.length),
      openQty: asNumber(s.open_qty != null ? s.open_qty : broker.open_qty),
      positionNotional: asNumber(s.position_notional),
      marginUsed: asNumber(s.margin_used),
    };
  }

  function hasPosition(state) {
    return normalizeState(state).position != null;
  }

  function pendingOrders(state) {
    return normalizeState(state).pending;
  }

  function fills(state) {
    return normalizeState(state).fills;
  }

  function exits(state) {
    return normalizeState(state).exits;
  }

  function failureReason(error) {
    const message = error && error.message ? error.message : String(error || '未知错误');
    return '行情或模拟状态读取失败：' + message;
  }

  return {
    normalizeState: normalizeState,
    hasPosition: hasPosition,
    pendingOrders: pendingOrders,
    fills: fills,
    exits: exits,
    failureReason: failureReason,
  };
});

/*
 * 信号复盘、订单 / 持仓 / 成交 / 盈亏与错误提示的纯映射逻辑（无 DOM / 无网络依赖）。
 *
 * 浏览器中挂载为 `window.ReviewUI`；Node 测试环境通过 `module.exports` 导出。
 * 所有能力判断在缺少字段、状态未知或未接通时回退为保守关闭，不伪造成功或可交易状态。
 */
(function (root, factory) {
  const api = factory();
  if (typeof module !== 'undefined' && module.exports) {
    module.exports = api;
  } else {
    root.ReviewUI = api;
  }
})(typeof self !== 'undefined' ? self : this, function () {
  'use strict';

  function finiteNumber(v) {
    if (v === null || v === undefined) return null;
    const n = Number(v);
    return Number.isFinite(n) ? n : null;
  }

  function normalizeText(v) {
    return String(v == null ? '' : v).trim().toLowerCase();
  }

  const REVIEW_STATUS_TEXT = {
    pending: '待处理',
    accepted: '风控通过',
    filled: '已成交',
    closed: '已平仓',
    rejected: '已拒绝',
  };

  /** 复盘状态中文标签；未知状态原样回退，不抛错。 */
  function reviewStatusLabel(status) {
    const key = normalizeText(status);
    return REVIEW_STATUS_TEXT[key] || (key || '未知');
  }

  const ORDER_STATUS_TEXT = {
    pending: '挂单等待',
    partially_filled: '部分成交',
    partiallyfilled: '部分成交',
    filled: '已成交',
    canceled: '已撤销',
    cancelled: '已撤销',
    rejected: '已拒绝',
  };

  /** 订单状态中文标签；未知状态返回“未知状态”。 */
  function orderStatusLabel(status) {
    const key = normalizeText(status);
    return ORDER_STATUS_TEXT[key] || '未知状态';
  }

  /** 净 R 盈亏状态；未结算或非法数值返回未结算。 */
  function pnlState(netR) {
    const value = finiteNumber(netR);
    if (value == null) {
      return { kind: 'flat', label: '未结算', netR: null };
    }
    if (value > 0) return { kind: 'win', label: '盈利', netR: value };
    if (value < 0) return { kind: 'loss', label: '亏损', netR: value };
    return { kind: 'flat', label: '持平', netR: 0 };
  }

  /** 净 R 格式化；缺少有限数值返回 `—`。 */
  function formatNetR(netR) {
    const value = finiteNumber(netR);
    if (value == null) return '—';
    const sign = value > 0 ? '+' : '';
    return sign + value.toFixed(2) + 'R';
  }

  /** 行情 / 账户模式保守标签。 */
  function marketModeLabel(mode) {
    const key = normalizeText(mode);
    if (key === 'paper' || key === 'sim' || key === 'local') return '模拟盘';
    if (key === 'readonly' || key === 'read_only') return '只读查询';
    if (key === 'unavailable' || key === 'disconnected' || key === 'offline' || key === 'mt5') {
      return '未接通';
    }
    return '未接通';
  }

  /**
   * 交易能力判断：只有后端同时明确返回行情与交易可用时才开启；
   * 任一字段缺失、null、false 或非布尔 true，都保持关闭。
   */
  function tradingCapability(cap) {
    const src = cap && typeof cap === 'object' ? cap : {};
    const marketOk = src.market_available === true || src.marketEnabled === true;
    const tradeOk = src.trading_available === true || src.tradingEnabled === true;
    const enabled = marketOk && tradeOk;
    return {
      enabled: enabled,
      label: enabled ? '可交易（需风控与确认）' : '交易未接通',
      reason: enabled
        ? '行情与交易通道均已明确可用；实际提交仍需通过风控和二次确认。'
        : '行情或交易通道未明确可用；当前不展示可下单状态。',
    };
  }

  /** 信号是否已过期；缺少有效期字段返回 false，交由后端风控判定。 */
  function signalExpired(signal, now) {
    const src = signal && typeof signal === 'object' ? signal : {};
    const expires = finiteNumber(src.expires_at);
    const current = finiteNumber(now);
    if (expires == null || current == null) return false;
    return current > expires;
  }

  /** 后端错误 / 警告提示映射；失败状态永远标记为未确认成功。 */
  function errorNotice(body, fallback) {
    const src = body && typeof body === 'object' ? body : {};
    const error = src.error != null && src.error !== '' ? String(src.error) : '';
    const detail = error || (fallback != null ? String(fallback) : '操作结果未确认成功');
    return {
      level: 'err',
      confirmed: false,
      title: '操作未确认成功',
      detail: detail,
    };
  }

  /** 安全提取复盘行展示字段；未知数值 / 字段不补默认价格或数量。 */
  function reviewRow(record) {
    const src = record && typeof record === 'object' ? record : {};
    return {
      id: src.id == null ? null : finiteNumber(src.id),
      status: reviewStatusLabel(src.status),
      symbol: src.symbol != null ? String(src.symbol) : '—',
      side: src.side != null ? String(src.side) : '—',
      reason: src.reason != null && String(src.reason) !== '' ? String(src.reason) : '—',
      rejectKind: src.reject_kind != null ? String(src.reject_kind) : null,
      pnl: pnlState(src.net_r),
      netR: formatNetR(src.net_r),
    };
  }

  /** 复盘摘要转成可渲染的计数卡片；缺失或非法计数按 0，不臆造。 */
  function reviewSummaryChips(summary) {
    const s = summary && typeof summary === 'object' ? summary : {};
    const count = v => {
      const n = finiteNumber(v);
      return n == null ? 0 : Math.max(0, Math.round(n));
    };
    return [
      { label: '总记录', value: count(s.total), tone: 'muted' },
      { label: '已平仓', value: count(s.closed), tone: 'muted' },
      { label: '盈利', value: count(s.wins), tone: 'win' },
      { label: '亏损', value: count(s.losses), tone: 'loss' },
      { label: '待处理', value: count(s.pending), tone: 'muted' },
      { label: '已拒绝', value: count(s.rejected), tone: 'loss' },
    ];
  }

  /** 启动恢复报告转成保守状态视图；缺字段时按缺口处理，不伪造完整。 */
  function recoveryView(report) {
    const r = report && typeof report === 'object' ? report : {};
    // 缺报告（如读取失败）按保守拦截处理；只有明确 fail_closed=false 且 restored=true 才放行。
    const failClosed = r.fail_closed === true || (r.fail_closed == null && r.restored !== true);
    const restored = r.restored === true && !failClosed;
    const missingActiveOrders = finiteNumber(r.missing_active_orders) || 0;
    const missingPosition = r.missing_position === true;
    const missingFills = finiteNumber(r.missing_fills) || 0;
    const message = typeof r.message === 'string' && r.message.trim() !== ''
      ? r.message
      : (failClosed ? '本地状态存在缺口，保守拒绝自动新开仓。' : '本地订单、持仓与成交状态完整。');
    return {
      failClosed: failClosed,
      restored: restored,
      missingActiveOrders: missingActiveOrders,
      missingPosition: missingPosition,
      missingFills: missingFills,
      message: message,
      tone: failClosed ? 'err' : 'ok',
      label: failClosed ? '保守拦截中' : '状态完整',
    };
  }

  return {
    finiteNumber: finiteNumber,
    reviewStatusLabel: reviewStatusLabel,
    orderStatusLabel: orderStatusLabel,
    pnlState: pnlState,
    formatNetR: formatNetR,
    marketModeLabel: marketModeLabel,
    tradingCapability: tradingCapability,
    signalExpired: signalExpired,
    errorNotice: errorNotice,
    reviewRow: reviewRow,
    reviewSummaryChips: reviewSummaryChips,
    recoveryView: recoveryView,
  };
});

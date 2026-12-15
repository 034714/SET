/*
 * 图表拖拽改单 / 止盈止损预览与确认状态机（无 DOM / 无网络依赖）。
 *
 * 浏览器中挂载为 `window.ChartDragUI`；Node 测试环境通过 `module.exports` 导出。
 *
 * 职责边界：
 * - 价格 ↔ 像素换算复用 `chart_lines_ui.js`；名义 / 手续费 / 保证金与限额判定复用
 *   `trade_feedback_ui.js`；线序校验复用 `chart_lines_ui.js`，不重复造校验。
 * - 本模块只做可离线单测的换算、预览（风险金额 / 盈亏比 / 精度 / 限额 / 线序）与
 *   draft → preview → confirmed / cancelled / failed 状态迁移；不发起请求、不生成或
 *   更换客户端单号；失败保留原参数与单号，不自动重试下单。
 * - 实际鼠标命中与坐标换算仍由 lightweight-charts 热路径负责；本模块不替代图表库。
 */
(function (root, factory) {
  var api = factory(
    typeof ChartLinesUI !== 'undefined' ? ChartLinesUI : require('./chart_lines_ui.js'),
    typeof TradeFeedbackUI !== 'undefined' ? TradeFeedbackUI : require('./trade_feedback_ui.js')
  );
  if (typeof module !== 'undefined' && module.exports) {
    module.exports = api;
  } else {
    root.ChartDragUI = api;
  }
})(typeof self !== 'undefined' ? self : this, function (Lines, Feedback) {
  'use strict';

  /** 取有限数字；非数字 / null / undefined 返回 NaN。 */
  function finite(v) {
    if (v === null || v === undefined) return NaN;
    var n = Number(v);
    return Number.isFinite(n) ? n : NaN;
  }

  /** 正数；非法 / 零 / 负数返回 null。 */
  function positive(v) {
    var n = finite(v);
    return Number.isNaN(n) ? null : n > 0 ? n : null;
  }

  /** 缺省数字；非法输入返回 `fallback`。 */
  function num(v, fallback) {
    var n = finite(v);
    return Number.isNaN(n) ? fallback : n;
  }

  /* ---------- 价格 / 数量换算（参数由调用方传入，不硬编码交易所规则） ---------- */

  /** 像素 y → 价格（委托图表线区间参数；复用 Lines.yToPrice）。 */
  function pixelToPrice(y, min, max, height, padding) {
    return Lines.yToPrice(y, min, max, height, padding);
  }

  /** 价格 → 像素 y（复用 Lines.priceToY）。 */
  function priceToPixel(price, min, max, height, padding) {
    return Lines.priceToY(price, min, max, height, padding);
  }

  /** 数量按数量 tick / 小数位取整；非法数量返回 null。 */
  function roundQty(qty, qtyTick, qtyDecimals) {
    var q = finite(qty);
    if (Number.isNaN(q) || q <= 0) return null;
    var t = finite(qtyTick);
    if (t > 0) return Math.round(q / t) * t;
    var d = Math.max(0, Math.floor(finite(qtyDecimals) || 0));
    return Number(q.toFixed(d));
  }

  /** 价格按价格 tick / 小数位取整；非法价格返回 null。 */
  function roundPrice(price, priceTick, priceDecimals) {
    var p = finite(price);
    if (Number.isNaN(p) || p <= 0) return null;
    var t = finite(priceTick);
    if (t > 0) return Math.round(p / t) * t;
    var d = Math.max(0, Math.floor(finite(priceDecimals) || 0));
    return Lines.roundToDecimals(p, d);
  }

  /**
   * 名义价值 → 数量：`qty = notional / (price * contractSize)`，再按数量精度取整。
   * 合约面值缺省 1；非法输入返回 null。
   */
  function qtyFromNotional(notional, price, contractSize, qtyTick, qtyDecimals) {
    var n = positive(notional);
    var p = positive(price);
    var cs = num(contractSize, 1);
    if (n == null || p == null || !(cs > 0)) return null;
    return roundQty(n / (p * cs), qtyTick, qtyDecimals);
  }

  /** 数量 → 名义价值：`notional = qty * price * contractSize`；非法输入返回 null。 */
  function notionalFromQty(qty, price, contractSize) {
    var q = positive(qty);
    var p = positive(price);
    var cs = num(contractSize, 1);
    if (q == null || p == null || !(cs > 0)) return null;
    return q * p * cs;
  }

  /* ---------- 拖拽预览：新价格 / 数量 / 风险金额 / 盈亏比 / 校验 ---------- */

  /**
   * 价格边界钳制：先按精度取整，再限制在 `[minPrice, maxPrice]`；
   * 越界返回边界值，基础输入非法返回 null。缺省边界表示不限制。
   */
  function clampPrice(price, opts) {
    var o = opts && typeof opts === 'object' ? opts : {};
    var p = roundPrice(price, o.priceTick, o.priceDecimals);
    if (p == null) return null;
    var lo = finite(o.minPrice);
    var hi = finite(o.maxPrice);
    if (!Number.isNaN(lo) && p < lo) return lo;
    if (!Number.isNaN(hi) && p > hi) return hi;
    return p;
  }

  /**
   * 数量边界钳制：先按精度取整，再限制在 `[minQty, maxQty]`；
   * 越界返回边界值，基础输入非法返回 null。缺省边界表示不限制。
   */
  function clampQty(qty, opts) {
    var o = opts && typeof opts === 'object' ? opts : {};
    var q = roundQty(qty, o.qtyTick, o.qtyDecimals);
    if (q == null) return null;
    var lo = finite(o.minQty);
    var hi = finite(o.maxQty);
    if (!Number.isNaN(lo) && q < lo) return lo;
    if (!Number.isNaN(hi) && q > hi) return hi;
    return q;
  }

  /**
   * 构建拖拽预览。返回：
   * `{ valid, reason, price, qty, notional, fee, margin, riskAmount, rewardRiskRatio,
   *    withinLimits, precisionOk, lineOrder, clientOrderId }`。
   * 校验顺序：基础数量 / 价格 → 精度取整 → 线序 → 风控限额；任一失败 `valid=false`。
   */
  function buildPreview(input) {
    var src = input && typeof input === 'object' ? input : {};
    var preview = Feedback.orderPreview({
      qty: src.qty,
      price: src.price,
      feeRate: src.feeRate,
      leverage: src.leverage
    });
    var contractSize = num(src.contractSize, 1);
    var qtyRounded = roundQty(src.qty, src.qtyTick, src.qtyDecimals);
    var priceRounded = roundPrice(src.price, src.priceTick, src.priceDecimals);
    var precisionOk =
      qtyRounded != null &&
      priceRounded != null &&
      qtyRounded === Number(src.qty) &&
      priceRounded === Number(src.price);

    var lineOrder = Lines.validateLineOrder({
      side: src.side,
      entry: src.entry,
      sl: src.sl,
      tp1: src.tp1
    });
    var withinLimits = !Feedback.exceedsLimit(preview.notional, src.maxNotional);

    var riskAmount = null;
    var rewardRiskRatio = null;
    var entry = finite(src.entry);
    var sl = finite(src.sl);
    var tp1 = finite(src.tp1);
    var q = positive(src.qty);
    if (!Number.isNaN(entry) && entry > 0 && !Number.isNaN(sl) && sl > 0 && q != null && contractSize > 0) {
      riskAmount = Math.abs(entry - sl) * q * contractSize;
      if (!Number.isNaN(tp1) && tp1 > 0) {
        rewardRiskRatio = riskAmount > 0 ? Math.abs(tp1 - entry) * q * contractSize / riskAmount : null;
      }
    }

    var valid = preview.valid;
    var reason = preview.reason;
    if (valid && !precisionOk) {
      valid = false;
      reason = '价格或数量未按精度 / 最小变动取整';
    }
    if (valid && !lineOrder.valid) {
      valid = false;
      reason = lineOrder.reason;
    }
    if (valid && !withinLimits) {
      valid = false;
      reason = '名义价值超过风控限额';
    }

    return {
      valid: valid,
      reason: reason,
      price: priceRounded,
      qty: qtyRounded,
      notional: preview.notional,
      fee: preview.fee,
      margin: preview.margin,
      riskAmount: riskAmount,
      rewardRiskRatio: rewardRiskRatio,
      withinLimits: withinLimits,
      precisionOk: precisionOk,
      lineOrder: lineOrder,
      clientOrderId: src.clientOrderId || null
    };
  }

  /* ---------- 确认 / 取消 / 失败状态机 ---------- */

  var STATES = ['draft', 'preview', 'confirmed', 'cancelled', 'failed'];

  var TRANSITIONS = {
    draft: ['preview'],
    preview: ['confirm', 'cancel', 'fail'],
    failed: ['retry'],
    confirmed: [],
    cancelled: []
  };

  /** 初始拖拽状态；`clientOrderId` 由调用方持有，本模块不生成单号。 */
  function createDragState(clientOrderId) {
    return {
      state: 'draft',
      clientOrderId: clientOrderId || null,
      params: null,
      retained: null,
      lastError: null
    };
  }

  /**
   * 状态迁移。非法迁移不抛异常，返回原状态且 `ok=false`。
   * `fail` 把当前参数与单号快照到 `retained`；`retry` 回到 draft 并保留该快照；
   * 状态机本身不自动发起下单 / 改单。
   */
  function transitionDrag(state, event, params) {
    var s = state && typeof state === 'object' ? state : createDragState(null);
    var from = STATES.indexOf(s.state) >= 0 ? s.state : 'draft';
    var allowed = TRANSITIONS[from] || [];
    if (allowed.indexOf(event) < 0) {
      return {
        state: from,
        ok: false,
        reason: '非法迁移：' + from + ' → ' + event,
        clientOrderId: s.clientOrderId,
        params: s.params,
        retained: s.retained,
        lastError: s.lastError
      };
    }

    switch (event) {
      case 'preview':
        return {
          state: 'preview',
          ok: true,
          clientOrderId: s.clientOrderId,
          params: params || s.params,
          retained: s.retained,
          lastError: s.lastError
        };
      case 'confirm':
        return {
          state: 'confirmed',
          ok: true,
          clientOrderId: s.clientOrderId,
          params: params || s.params,
          retained: s.retained,
          lastError: s.lastError
        };
      case 'cancel':
        return {
          state: 'cancelled',
          ok: true,
          clientOrderId: s.clientOrderId,
          params: params || s.params,
          retained: s.retained,
          lastError: s.lastError
        };
      case 'fail': {
        var retained = { params: s.params, clientOrderId: s.clientOrderId };
        return {
          state: 'failed',
          ok: true,
          clientOrderId: s.clientOrderId,
          params: s.params,
          retained: retained,
          lastError:
            (params && params.error ? params.error + '；' : '') +
            '提交失败，保留原参数与单号，未自动重试'
        };
      }
      case 'retry':
        return {
          state: 'draft',
          ok: true,
          clientOrderId: s.clientOrderId,
          params: s.retained ? s.retained.params : s.params,
          retained: s.retained,
          lastError: null
        };
      default:
        return {
          state: from,
          ok: false,
          reason: '未知事件：' + event,
          clientOrderId: s.clientOrderId,
          params: s.params,
          retained: s.retained,
          lastError: s.lastError
        };
    }
  }

  /** 是否可进入确认（仅 preview 态）。 */
  function canConfirm(state) {
    return !!(state && state.state === 'preview');
  }

  /** 是否终态（confirmed / cancelled）；failed 可 retry 回 draft，不算终态。 */
  function isTerminal(state) {
    return !!(state && (state.state === 'confirmed' || state.state === 'cancelled'));
  }

  return {
    STATES: STATES,
    pixelToPrice: pixelToPrice,
    priceToPixel: priceToPixel,
    roundQty: roundQty,
    roundPrice: roundPrice,
    qtyFromNotional: qtyFromNotional,
    notionalFromQty: notionalFromQty,
    clampPrice: clampPrice,
    clampQty: clampQty,
    buildPreview: buildPreview,
    createDragState: createDragState,
    transitionDrag: transitionDrag,
    canConfirm: canConfirm,
    isTerminal: isTerminal
  };
});

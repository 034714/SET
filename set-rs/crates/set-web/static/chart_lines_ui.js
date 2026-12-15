/*
 * 图表价格线几何与校验纯函数（无 DOM / 无网络依赖）。
 *
 * 浏览器中挂载为 `window.ChartLinesUI`；Node 测试环境通过 `module.exports` 导出。
 *
 * 说明：实际渲染与命中仍由 lightweight-charts 的 `priceToCoordinate` /
 * `coordinateToPrice` 负责（其缩放口径含可见区间与右侧留白）；本模块只提供
 * 可离线单测的线性换算、命中、tick 取整、线序校验与未变化判定，不替代图表库。
 */
(function (root, factory) {
  const api = factory();
  if (typeof module !== 'undefined' && module.exports) {
    module.exports = api;
  } else {
    root.ChartLinesUI = api;
  }
})(typeof self !== 'undefined' ? self : this, function () {
  'use strict';

  /** 取有限数字；非数字返回 NaN。 */
  function finite(v) {
    if (v === null || v === undefined) return NaN;
    const n = Number(v);
    return Number.isFinite(n) ? n : NaN;
  }

  /**
   * 价格 → 像素 y（顶部 y=0，价格越高 y 越小）。
   * 非法输入（NaN、负高度、零 / 反向区间）返回 null；价格越界时 y 钳制在边距内。
   */
  function priceToY(price, min, max, height, padding) {
    const p = finite(price);
    const lo = finite(min);
    const hi = finite(max);
    const h = finite(height);
    if (!(h > 0) || !(hi > lo) || Number.isNaN(p) || Number.isNaN(lo) || Number.isNaN(hi)) {
      return null;
    }
    const pad = Math.max(0, finite(padding) || 0);
    const usable = Math.max(1, h - pad * 2);
    let ratio = (p - lo) / (hi - lo);
    ratio = Math.min(1, Math.max(0, ratio));
    const y = pad + (1 - ratio) * usable;
    return Math.min(h - pad, Math.max(pad, y));
  }

  /** 像素 y → 价格；与 `priceToY` 互逆，价格钳制在 [min, max]，非法输入返回 null。 */
  function yToPrice(y, min, max, height, padding) {
    const yy = finite(y);
    const lo = finite(min);
    const hi = finite(max);
    const h = finite(height);
    if (!(h > 0) || !(hi > lo) || Number.isNaN(yy) || Number.isNaN(lo) || Number.isNaN(hi)) {
      return null;
    }
    const pad = Math.max(0, finite(padding) || 0);
    const usable = Math.max(1, h - pad * 2);
    let ratio = (yy - pad) / usable;
    ratio = Math.min(1, Math.max(0, ratio));
    const price = lo + (hi - lo) * (1 - ratio);
    return Math.min(hi, Math.max(lo, price));
  }

  /**
   * 拖拽命中判定：按 `lines` 输入顺序返回第一条 |line.y - mouseY| <= radius 的线；
   * 未命中或输入非法返回 null。优先级与现有 `hitOrderLine` 的遍历顺序一致。
   */
  function hitLine(mouseY, lines, radius) {
    const y = finite(mouseY);
    const r = finite(radius);
    if (Number.isNaN(y) || !(r > 0) || !Array.isArray(lines)) return null;
    for (let i = 0; i < lines.length; i += 1) {
      const line = lines[i];
      const ly = finite(line && line.y);
      if (!Number.isNaN(ly) && Math.abs(ly - y) <= r) return line;
    }
    return null;
  }

  /** 价格量级对应的小数位数（沿用终端 `tickDec` 既有口径）。 */
  function decimalsForPrice(price) {
    const a = Math.abs(finite(price) || 0);
    return a >= 100 ? 2 : a >= 1 ? 4 : a >= 0.01 ? 6 : 8;
  }

  /** 按指定小数位取整；非法价格返回 null。 */
  function roundToDecimals(price, decimals) {
    const p = finite(price);
    if (Number.isNaN(p)) return null;
    const d = Math.max(0, Math.floor(finite(decimals) || 0));
    return Number(p.toFixed(d));
  }

  /**
   * 拖拽价格吸附：tickSize 为正数时取最接近的 tick 整数倍；否则按价格量级小数位取整。
   * 非法价格返回 null。
   */
  function snapPrice(price, tickSize) {
    const p = finite(price);
    if (Number.isNaN(p)) return null;
    const t = finite(tickSize);
    if (t > 0) {
      return Math.round(p / t) * t;
    }
    return roundToDecimals(p, decimalsForPrice(p));
  }

  /**
   * 止损 / 止盈 / 入场相对顺序校验。
   * 仅在止损与 TP1 都为正数时校验；缺少其一不做方向约束。
   * 返回 `{ valid, reason }`，reason 为中文提示，合法时为空串。
   */
  function validateLineOrder(input) {
    const src = input && typeof input === 'object' ? input : {};
    const side = String(src.side || '').toLowerCase();
    const entry = finite(src.entry);
    const sl = finite(src.sl);
    const tp1 = finite(src.tp1);

    if (Number.isNaN(entry) || !(entry > 0)) {
      return { valid: false, reason: '价格必须大于 0' };
    }
    const hasSl = !Number.isNaN(sl) && sl > 0;
    const hasTp = !Number.isNaN(tp1) && tp1 > 0;
    if (hasSl && hasTp) {
      if (side === 'long' && !(sl < entry && tp1 > entry)) {
        return { valid: false, reason: '多头需 SL<入场<TP1' };
      }
      if (side === 'short' && !(sl > entry && tp1 < entry)) {
        return { valid: false, reason: '空头需 SL>入场>TP1' };
      }
    }
    return { valid: true, reason: '' };
  }

  /** 两个线价格快照是否逐项相等（与 `TradeFeedbackUI.valuesUnchanged` 同一数值口径）。 */
  function linesUnchanged(prev, next) {
    if (!prev || !next) return false;
    const keys = ['entry', 'sl', 'tp1', 'tp2'];
    return keys.every((k) => {
      const a = finite(prev[k]);
      const b = finite(next[k]);
      return !Number.isNaN(a) && !Number.isNaN(b) && a === b;
    });
  }

  return {
    priceToY: priceToY,
    yToPrice: yToPrice,
    hitLine: hitLine,
    decimalsForPrice: decimalsForPrice,
    roundToDecimals: roundToDecimals,
    snapPrice: snapPrice,
    validateLineOrder: validateLineOrder,
    linesUnchanged: linesUnchanged,
  };
});

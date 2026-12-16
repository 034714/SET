/*
 * 交易表单 / 改单响应反馈纯映射逻辑（无 DOM / 无网络依赖）。
 *
 * 浏览器中挂载为 `window.TradeFeedbackUI`；Node 测试环境通过 `module.exports` 导出。
 * 职责：名义价值 / 手续费 / 预估保证金预览、风控限额超限判定、拖拽未变化判定，
 * 以及后端响应（成功 / 幂等 / 对账恢复 / 降级 saga / saga 未完成 / 平台不支持）到
 * 前端提示级别的保守映射。不发起任何请求，不伪造成功。
 */
(function (root, factory) {
  const api = factory();
  if (typeof module !== 'undefined' && module.exports) {
    module.exports = api;
  } else {
    root.TradeFeedbackUI = api;
  }
})(typeof self !== 'undefined' ? self : this, function () {
  'use strict';

  /** 取有限数字；非数字 / null / undefined 返回 null。 */
  function finiteNumber(v) {
    if (v === null || v === undefined) return null;
    const n = Number(v);
    return Number.isFinite(n) ? n : null;
  }

  /** 数量 / 价格必须为有限正数；否则返回 null。 */
  function positiveNumber(v) {
    const n = finiteNumber(v);
    return n != null && n > 0 ? n : null;
  }

  /**
   * 下单 / 改单前预览。
   * 返回 { valid, reason, qty, price, notional, fee, margin }；
   * margin 在缺少有效杠杆时为 null（不臆造杠杆）。
   */
  function orderPreview(input) {
    const src = input && typeof input === 'object' ? input : {};
    const qty = positiveNumber(src.qty);
    const price = positiveNumber(src.price);
    const feeRate = finiteNumber(src.feeRate);
    const leverage = finiteNumber(src.leverage);

    if (qty == null || price == null) {
      return {
        valid: false,
        reason: '数量与价格必须为大于 0 的有效数字',
        qty: qty,
        price: price,
        notional: 0,
        fee: 0,
        margin: null,
      };
    }

    const notional = qty * price;
    const fr = feeRate != null && feeRate >= 0 ? feeRate : 0;
    const fee = notional * fr;
    const margin = leverage != null && leverage > 0 ? notional / leverage : null;
    return { valid: true, reason: '', qty: qty, price: price, notional: notional, fee: fee, margin: margin };
  }

  /** 单笔名义是否超过风控上限；限额未知或名义非法时返回 false（交由校验 / 风控拦截）。 */
  function exceedsLimit(notional, maxNotional) {
    const n = finiteNumber(notional);
    const m = finiteNumber(maxNotional);
    if (n == null || n <= 0) return false;
    if (m == null) return false;
    return n > m;
  }

  /** 两个数值字段是否逐项相等（NaN 安全；任一非法即视为有变化）。 */
  function valuesUnchanged(prev, next) {
    if (!prev || !next) return false;
    const keys = ['price', 'qty', 'sl', 'tp1', 'tp2'];
    return keys.every(function (k) {
      const a = finiteNumber(prev[k]);
      const b = finiteNumber(next[k]);
      return a != null && b != null && a === b;
    });
  }

  /** 交易方向中文标签；`long/buy` 做多，`short/sell` 做空，空或未知返回 `—`。 */
  function sideLabel(side) {
    const s = String(side || '').trim().toLowerCase();
    if (s === 'long' || s === 'buy') return '做多';
    if (s === 'short' || s === 'sell') return '做空';
    return '—';
  }

  /**
   * 后端响应 → 前端反馈映射。
   * 返回 { kind, level, confirmed, supported, title, detail }：
   * - confirmed=false 表示委托状态未确认成功，界面不得展示绿色成功；
   * - supported=false 表示平台 / 订单类型后端不支持。
   */
  function classifyResponse(status, body) {
    const b = body && typeof body === 'object' ? body : {};
    const ok = status >= 200 && status < 300;
    const err = b.error != null ? String(b.error) : '';

    if (b.saga_incomplete === true) {
      return {
        kind: 'saga_incomplete',
        level: 'err',
        confirmed: false,
        supported: true,
        title: '改单未完成（需人工核对委托）',
        detail:
          '旧单 ' + (b.old_order_id || '—') +
          '；新单 ' + (b.new_client_order_id || '—') + '。' +
          (err || '旧单已撤销、新单未成交；请立即在交易所核对并手动补单，不要重复提交改单。'),
      };
    }

    if (b.duplicate === true && b.recovered === true) {
      return {
        kind: 'recovered',
        level: 'ok',
        confirmed: true,
        supported: true,
        title: '已恢复返回原订单',
        detail: err,
      };
    }

    if (b.duplicate === true) {
      return {
        kind: 'duplicate',
        level: 'warn',
        confirmed: true,
        supported: true,
        title: '重复提交已拦截',
        detail: '相同客户端单号已有回执，未重复下单。',
      };
    }

    if (b.supports_trigger === false) {
      return {
        kind: 'unsupported',
        level: 'err',
        confirmed: false,
        supported: false,
        title: '该交易所条件单暂未适配',
        detail: err || '后端返回不支持；可改用限价 / 市价手动平仓，或撤旧单后重新下单。',
      };
    }

    if (!ok) {
      return {
        kind: 'error',
        level: 'err',
        confirmed: false,
        supported: true,
        title: '请求未确认成功',
        detail: err || ('HTTP ' + status),
      };
    }

    if (b.degraded === true) {
      return {
        kind: 'degraded',
        level: 'warn',
        confirmed: true,
        supported: true,
        title: '已撤旧单并重新下单（存在成交空档，请核对委托）',
        detail:
          '旧单 ' + (b.old_order_id || '—') +
          ' → 新单 ' + (b.new_order_id || b.new_order_id || '—') + '。' +
          (b.note || ''),
      };
    }

    return {
      kind: 'success',
      level: 'ok',
      confirmed: true,
      supported: true,
      title: '请求已确认',
      detail: '',
    };
  }

  return {
    finiteNumber: finiteNumber,
    orderPreview: orderPreview,
    exceedsLimit: exceedsLimit,
    valuesUnchanged: valuesUnchanged,
    sideLabel: sideLabel,
    classifyResponse: classifyResponse,
  };
});

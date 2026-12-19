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
   * 信号拒绝类别 → 中文可读原因。
   * 后端 `/api/live/status.status.last_signal_reject` 返回机器可读类别字符串；
   * 未收录的类别原样返回，不伪造成功，也不抛错。
   */
  const SIGNAL_REJECT_TEXT = {
    kill_switch: '熔断已开启：禁止新开仓',
    order_notional_too_large: '单笔名义价值超过风控上限',
    position_notional_too_large: '累计持仓名义价值超过风控上限',
    daily_loss_exceeded: '当日已实现亏损达到风控上限',
    invalid_input: '信号字段非法或缺失',
    duplicate_client_order: '客户端单号重复（幂等拦截）',
    leverage_too_high: '杠杆倍数超过风控上限',
    price_deviation_too_large: '价格偏离参考价过大',
    slippage_too_high: '预估滑点超过风控上限',
    margin_exceeds_equity: '所需保证金超过账户权益',
    snapshot_unavailable: '账户 / 持仓快照不可用，无法校验风控',
    signal_expired: '信号已超过有效期',
    signal_duplicate: '与近期信号重复，已去重',
    not_idle: '当前已有未平仓持仓或挂单，信号未提交',
    duplicate_signal: '重复信号已被去重拦截',
  };

  function signalRejectText(kind) {
    const k = String(kind == null ? '' : kind).trim();
    if (!k) return '';
    return SIGNAL_REJECT_TEXT[k] || k;
  }

  /**
   * 改单能力元信息。
   * 返回 `{ supported, label, title }`：
   * - `native`：交易所原生改单；
   * - `degraded_cancel_replace`：撤旧单 + 下新单，存在成交空档，需人工核对；
   * - `unsupported`（缺失 / 非法值）：不支持在线改单。
   */
  function amendCapabilityMeta(cap) {
    const v = String(cap == null ? '' : cap).trim().toLowerCase();
    if (v === 'native') {
      return {
        supported: true,
        label: '原生改单',
        title: '交易所原生支持修改挂单价格 / 数量。',
      };
    }
    if (v === 'degraded_cancel_replace') {
      return {
        supported: true,
        label: '降级撤旧下新',
        title: '无原生改单：将撤销旧单并重新下单；撤旧与下新之间存在成交空档，需人工核对委托。',
      };
    }
    return {
      supported: false,
      label: '不支持改单',
      title: '该交易所未适配在线改单；如需调整价格 / 数量，请撤旧单后重新下单。',
    };
  }

  /** 布尔字段安全归一化：仅 `true` 视为支持，其余（缺失 / null / 非法）一律 false。 */
  function boolCap(v) {
    return v === true;
  }

  /**
   * 能力对象归一化。缺失 / 非法字段安全回退为不支持布尔值；
   * `amend` 缺失或非法回退 `unsupported`。不修改入参对象。
   */
  function normalizeCapabilities(input) {
    const src = input && typeof input === 'object' ? input : {};
    const amend = amendCapabilityMeta(src.amend);
    return {
      place_order: boolCap(src.place_order),
      cancel: boolCap(src.cancel),
      amend: amend.supported
        ? String(src.amend).trim().toLowerCase()
        : 'unsupported',
      trigger: boolCap(src.trigger),
      client_id_lookup: boolCap(src.client_id_lookup),
    };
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
    signalRejectText: signalRejectText,
    amendCapabilityMeta: amendCapabilityMeta,
    normalizeCapabilities: normalizeCapabilities,
  };
});

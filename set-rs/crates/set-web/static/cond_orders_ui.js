/*
 * 条件单列表 UI 纯映射逻辑（无 DOM / 无网络依赖）。
 *
 * 浏览器中挂载为 `window.CondOrdersUI`；Node 测试环境通过 `module.exports` 导出。
 * 状态字符串与后端 `set-web/src/trigger_store.rs` 的 `CondStatus` serde 值一一对应：
 * pending / triggered / partially_filled / filled / cancel_pending / canceled /
 * cancel_failed / rejected / unknown。
 */
(function (root, factory) {
  const api = factory();
  if (typeof module !== 'undefined' && module.exports) {
    module.exports = api;
  } else {
    root.CondOrdersUI = api;
  }
})(typeof self !== 'undefined' ? self : this, function () {
  'use strict';

  var STATUS_META = {
    pending: { label: '待触发', color: 'var(--txt)', hint: '' },
    triggered: { label: '已触发', color: 'var(--amber)', hint: '' },
    partially_filled: { label: '部分成交', color: 'var(--amber)', hint: '' },
    filled: { label: '已成交', color: 'var(--green)', hint: '' },
    cancel_pending: { label: '撤单中', color: 'var(--amber)', hint: '' },
    canceled: { label: '已撤单', color: 'var(--muted)', hint: '' },
    cancel_failed: {
      label: '撤单失败',
      color: 'var(--red)',
      hint: '撤单未成功，请在交易所核对委托状态',
    },
    rejected: {
      label: '已拒绝',
      color: 'var(--red)',
      hint: '委托被交易所或本地校验拒绝，未进入成交',
    },
    unknown: {
      label: '状态未知',
      color: 'var(--red)',
      hint: '回报延迟或超时，需人工到交易所核对；系统不自动推进、不臆造成交',
    },
  };

  // 允许撤单的本地状态：尚未终态、且委托可被撤销。
  // Unknown 不允许自动撤单操作；CancelPending 撤单请求已在途；终态不可撤。
  var CANCELLABLE = ['pending', 'triggered', 'partially_filled'];

  function normalizeStatus(status) {
    return typeof status === 'string' && status.trim() !== ''
      ? status.trim().toLowerCase()
      : 'unknown';
  }

  function statusMeta(status) {
    var key = normalizeStatus(status);
    return STATUS_META[key] || STATUS_META.unknown;
  }

  /** 成交进度 0..1；数量非正数时返回 0，超出 1 截断。 */
  function fillProgress(qty, filledQty) {
    var q = Number(qty) || 0;
    var f = Number(filledQty) || 0;
    if (q <= 0) return 0;
    return Math.min(1, Math.max(0, f / q));
  }

  /** 成交百分比（整数 0..100）。 */
  function fillPercent(qty, filledQty) {
    return Math.round(fillProgress(qty, filledQty) * 100);
  }

  function finiteNumber(value) {
    var n = Number(value);
    return Number.isFinite(n) ? n : 0;
  }

  /**
   * 部分成交概况（纯计算，无 DOM / 无网络）。
   *
   * @param {Object} opts
   * @param {number|string} opts.qty         委托总量
   * @param {number|string} opts.filledQty   已成交量
   * @param {number|string} [opts.avgPrice] 成交均价（缺失 / 非正数返回 null）
   * @param {string} [opts.status]           后端 CondStatus 字符串
   * @returns {{valid:boolean, executed:number, remaining:number, avgPrice:number|null,
   *   percent:number, progress:number, state:string, text:string, reason:string}}
   *
   * state: `filled` 全部成交 / `partial` 部分成交 / `open` 尚未成交 / `invalid` 数量无效。
   */
  function fillInfo(opts) {
    opts = opts || {};
    var q = finiteNumber(opts.qty);
    var f = finiteNumber(opts.filledQty);
    var avgRaw = Number(opts.avgPrice);
    var avgPrice = Number.isFinite(avgRaw) && avgRaw > 0 ? avgRaw : null;
    var status = normalizeStatus(opts.status);
    var meta = statusMeta(status);

    if (!(q > 0)) {
      return {
        valid: false,
        executed: 0,
        remaining: 0,
        avgPrice: null,
        percent: 0,
        progress: 0,
        state: 'invalid',
        text: '数量无效',
        reason: '委托数量缺失或非正数，无法计算成交进度',
      };
    }

    var executed = Math.max(0, f);
    var remaining = Math.max(0, q - executed);
    var progress = fillProgress(q, executed);
    var percent = fillPercent(q, executed);

    var state;
    var text;
    var reason;
    if (executed >= q) {
      state = 'filled';
      text = '已成交';
      reason = avgPrice != null ? '全部成交，均价 ' + avgPrice : '全部成交';
    } else if (executed > 0) {
      state = 'partial';
      text = meta.label === '部分成交' ? '部分成交' : meta.label;
      reason = '部分成交，剩余 ' + remaining + (avgPrice != null ? '，均价 ' + avgPrice : '，均价缺失');
    } else {
      state = 'open';
      text = meta.label;
      reason = '尚未成交';
    }

    return {
      valid: true,
      executed: executed,
      remaining: remaining,
      avgPrice: avgPrice,
      percent: percent,
      progress: progress,
      state: state,
      text: text,
      reason: reason,
    };
  }

  /** 当前状态是否允许发起撤单（仅状态门控；单号与交易开关由调用方再校验）。 */
  function cancellable(status) {
    return CANCELLABLE.indexOf(normalizeStatus(status)) !== -1;
  }

  /** 条件单在线改单：后端未开放，恒为 false，前端保持禁用，不伪造成功。 */
  function amendable() {
    return false;
  }

  /** 撤单按钮 title；`hasOrderId` 为是否已有交易所单号，`canTrade` 为是否开启交易开关。 */
  function cancelTitle(status, hasOrderId, canTrade) {
    if (!cancellable(status)) {
      return '当前状态不可撤单：' + statusMeta(status).label;
    }
    if (!hasOrderId) return '等待交易所回执单号';
    if (!canTrade) return '只读：需开启交易开关';
    return '撤销该条件单';
  }

  /** 改单按钮 title（后端未开放条件单改单）。 */
  function amendTitle() {
    return '条件单在线改单后端未开放；如需调整请撤旧单后重新提交';
  }

  /** 按状态分组归类：`open` 进行中、`partial` 部分成交、`closed` 终态。 */
  var STATUS_GROUPS = {
    open: ['pending', 'triggered', 'cancel_pending'],
    partial: ['partially_filled'],
    closed: ['filled', 'canceled', 'cancel_failed', 'rejected'],
  };

  /**
   * 条件单列表纯筛选。
   *
   * @param {Array<Object>} orders 订单对象数组（每项含 `status`）。
   * @param {string} filter `all` / `open` / `partial` / `closed`，或精确状态字符串。
   * @returns {Array<Object>} 保持原顺序的浅拷贝；非法输入返回空数组。
   */
  function filterOrders(orders, filter) {
    if (!Array.isArray(orders)) return [];
    var group = String(filter || 'all').trim().toLowerCase();
    if (group === '' || group === 'all') return orders.slice();

    var list;
    if (Object.prototype.hasOwnProperty.call(STATUS_GROUPS, group)) {
      list = STATUS_GROUPS[group];
    } else {
      list = [group];
    }
    return orders.filter(function (order) {
      var status = normalizeStatus(order && order.status);
      return list.indexOf(status) !== -1;
    });
  }

  /** 交易所是否在已支持集合内（大小写不敏感；集合可为数组或 Set）。 */
  function exchangeSupported(exchange, supported) {
    var ex = String(exchange || '').trim().toLowerCase();
    if (ex === '') return false;
    var list = Array.isArray(supported)
      ? supported
      : supported instanceof Set
        ? Array.from(supported)
        : [];
    return list.some(function (item) {
      return String(item || '').trim().toLowerCase() === ex;
    });
  }

  /**
   * 不支持交易所的降级提示；已支持返回 `null`。
   * 仅用于前端文案门控，不阻断行情只读展示。
   */
  function exchangeHint(exchange, supported) {
    if (exchangeSupported(exchange, supported)) return null;
    return '当前交易所暂未接入条件单交易，仅展示行情 / 只读；如需下单请切换到已支持交易所';
  }

  function pad2(n) {
    return n < 10 ? '0' + n : String(n);
  }

  /**
   * 触发时间格式化（纯函数，无 DOM / 无网络）。
   * 接受 epoch 秒、epoch 毫秒（绝对值 ≥ 1e12 视为毫秒）、ISO 字符串或 Date；
   * 缺失或非法日期返回 `null`，输出本地时间 `YYYY-MM-DD HH:mm:ss`。
   */
  function formatTriggerTime(value) {
    if (value === null || value === undefined || value === '') return null;
    var date;
    if (value instanceof Date) {
      date = value;
    } else if (typeof value === 'number' && Number.isFinite(value)) {
      var ms = Math.abs(value) >= 1e12 ? value : value * 1000;
      date = new Date(ms);
    } else if (typeof value === 'string' && value.trim() !== '') {
      date = new Date(value.trim());
    } else {
      return null;
    }
    if (isNaN(date.getTime())) return null;
    return (
      date.getFullYear() +
      '-' +
      pad2(date.getMonth() + 1) +
      '-' +
      pad2(date.getDate()) +
      ' ' +
      pad2(date.getHours()) +
      ':' +
      pad2(date.getMinutes()) +
      ':' +
      pad2(date.getSeconds())
    );
  }

  // 常见机器原因码 → 中文文案；后端 `failure_reason` 目前为自由文本，未知码原样回传。
  var REASON_CODE_LABELS = {
    insufficient_balance: '账户余额 / 保证金不足',
    qty_too_small: '委托数量低于最小下单量',
    price_out_of_range: '价格超出允许区间',
    rate_limited: '请求过于频繁，已被限流',
    network_timeout: '网络超时，回报未确认',
    rejected_by_exchange: '交易所拒绝委托',
    idempotent_conflict: '幂等冲突：委托已存在，请勿重复提交',
  };

  /**
   * 失败原因前端可读映射。
   * 仅终态失败（`rejected` / `cancel_failed`）返回文案；其余状态返回 `null`。
   * 有原始原因时优先回传（已知原因码翻译，未知码原样保留并去空白）；缺失时按状态给兜底提示。
   */
  function failureReasonLabel(status, reason) {
    var key = normalizeStatus(status);
    var raw = typeof reason === 'string' ? reason.trim() : '';
    if (key !== 'rejected' && key !== 'cancel_failed') return null;
    if (raw === '') {
      return key === 'cancel_failed'
        ? '撤单未成功，请在交易所核对委托状态'
        : '委托被交易所或本地校验拒绝，未进入成交';
    }
    var code = raw.toLowerCase();
    if (Object.prototype.hasOwnProperty.call(REASON_CODE_LABELS, code)) {
      return REASON_CODE_LABELS[code];
    }
    return raw;
  }

  return {
    STATUS_META: STATUS_META,
    normalizeStatus: normalizeStatus,
    statusMeta: statusMeta,
    fillProgress: fillProgress,
    fillPercent: fillPercent,
    fillInfo: fillInfo,
    cancellable: cancellable,
    amendable: amendable,
    cancelTitle: cancelTitle,
    amendTitle: amendTitle,
    filterOrders: filterOrders,
    exchangeSupported: exchangeSupported,
    exchangeHint: exchangeHint,
    formatTriggerTime: formatTriggerTime,
    failureReasonLabel: failureReasonLabel,
  };
});

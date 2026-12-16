/*
 * 对账报告汇总、筛选与自动 / 人工分类（无 DOM / 无网络依赖）。
 *
 * 浏览器中挂载为 `window.ReconcileUI`；Node 测试环境通过 `module.exports` 导出。
 * 口径与后端 `set-web/src/reconcile.rs` 的 Bucket / 标志字段保持一致：
 * consistent（一致）/ diff（差异）/ pending（待确认）/ error（拉取错误）。
 * 本模块不发起请求、不生成单号；是否自动应用本地修正由后端在显式确认后决定。
 */
(function (root, factory) {
  const api = factory();
  if (typeof module !== 'undefined' && module.exports) {
    module.exports = api;
  } else {
    root.ReconcileUI = api;
  }
})(typeof self !== 'undefined' ? self : this, function () {
  'use strict';

  var BUCKETS = ['consistent', 'diff', 'pending', 'error'];

  var ACTION_LABELS = {
    mark_filled: '已确认成交',
    mark_partially_filled: '部分成交',
    mark_canceled: '已确认撤销',
    mark_rejected: '已拒绝',
    keep_pending: '保持挂单',
    query_again: '待再次查询确认',
    absent_manual_check: '确认缺失，需人工核对',
    conflict: '幂等冲突，需人工复核',
    pull_error: '对账拉取失败',
    filled: '已成交',
    partially_filled: '部分成交',
    canceled: '已撤单',
    rejected: '已拒绝',
    pending: '待触发',
    triggered: '已触发',
    unknown: '状态未知'
  };

  /** 归一化明细分类桶；非法 / 缺失归入 pending。 */
  function bucketOf(entry) {
    if (!entry || typeof entry !== 'object') return 'pending';
    var b = entry.bucket;
    return BUCKETS.indexOf(b) >= 0 ? b : 'pending';
  }

  /** 汇总计数：一致 / 差异 / 待确认 / 错误。 */
  function summarize(entries) {
    var summary = { consistent: 0, diff: 0, pending: 0, error: 0 };
    (entries || []).forEach(function (e) {
      var bucket = bucketOf(e);
      summary[bucket] += 1;
    });
    return summary;
  }

  /** 分类一条明细：桶 + 是否可本地自动修正 + 是否需要人工确认。 */
  function classify(entry) {
    return {
      bucket: bucketOf(entry),
      autoApplicable: !!(entry && entry.auto_applicable === true),
      requiresManual: !!(entry && entry.requires_manual === true)
    };
  }

  /** 按桶筛选；`bucket` 为 `all` 时返回全部。 */
  function filterEntries(entries, bucket) {
    var wanted = bucket || 'all';
    return (entries || []).filter(function (e) {
      return wanted === 'all' || bucketOf(e) === wanted;
    });
  }

  /** 仅返回拉取错误明细。 */
  function errorEntries(entries) {
    return filterEntries(entries, 'error');
  }

  /** 汇总条目总数；缺失或非法字段按 0 计。 */
  function summaryTotal(summary) {
    var s = summary && typeof summary === 'object' ? summary : {};
    return ['consistent', 'diff', 'pending', 'error'].reduce(function (acc, k) {
      var n = Number(s[k]);
      return acc + (Number.isFinite(n) && n > 0 ? n : 0);
    }, 0);
  }

  /** 是否存在需关注的差异（diff）或错误（error）明细。 */
  function hasReconcileIssue(summary) {
    var s = summary && typeof summary === 'object' ? summary : {};
    return Number(s.diff) > 0 || Number(s.error) > 0;
  }

  /** 建议动作中文标签；未知动作原样返回。 */
  function actionLabel(action) {
    if (!action) return '—';
    return ACTION_LABELS[action] || String(action);
  }

  /** 严重级别中文标签。 */
  function severityLabel(severity) {
    switch (severity) {
      case 'info':
        return '信息';
      case 'warn':
        return '提醒';
      case 'error':
        return '错误';
      default:
        return '信息';
    }
  }

  /** 错误态文案；非错误明细返回空串。 */
  function errorMessage(entry) {
    if (!entry || entry.severity !== 'error') return '';
    return entry.reason || '对账拉取失败：本地状态未被覆盖，请检查网络或凭据后重试。';
  }

  /** 处理建议文案：自动修正 / 人工确认 / 等待对账。 */
  function handlingHint(entry) {
    var c = classify(entry);
    if (c.bucket === 'error') return '需检查网络或凭据后重新对账';
    if (c.requiresManual) return '需人工确认；撤单 / 改单 / 补单不在对账内自动执行';
    if (c.autoApplicable) return '可在有交易所证据时更新本地状态（需后端二次确认）';
    return '等待后续对账回报';
  }

  /** 条目处置分类：`auto`（本地自动修正）/ `manual`（人工确认）/ `wait`（等待对账）。 */
  function disposition(entry) {
    var c = classify(entry);
    if (c.autoApplicable) return 'auto';
    if (c.requiresManual) return 'manual';
    return 'wait';
  }

  /** 人工处理应定位到的现有面板：挂单 / 条件单 / 持仓；无法定位时返回 none。 */
  function manualTarget(entry) {
    if (!entry || typeof entry !== 'object') return 'none';
    switch (entry.kind) {
      case 'conditional':
        return 'triggers';
      case 'position':
        return 'positions';
      case 'order':
      case 'fill':
      case 'idempotent':
        return 'orders';
      default:
        return 'none';
    }
  }

  /** 自动修正二次确认文案：明确只更新本地状态，不向交易所发起写请求。 */
  function applyConfirmText(entry) {
    var cid = (entry && entry.client_order_id) ? `（单号 ${entry.client_order_id}）` : '';
    return `确认仅更新本地幂等记录 / 条件单状态与成交汇总${cid}？\n注意：不会向交易所下单、撤单或改单；交易所侧操作仍需在挂单 / 条件单表格手动确认。`;
  }

  /** 定时对账是否开启（间隔 > 0 秒）。 */
  function intervalEnabled(secs) {
    return Number(secs) > 0;
  }

  /** 间隔中文描述；0 表示关闭。 */
  function describeInterval(secs) {
    var n = Number(secs) || 0;
    if (n <= 0) return '关闭';
    if (n < 60) return `每 ${n} 秒`;
    if (n < 3600) return `每 ${Math.round(n / 60)} 分钟`;
    return `每 ${(n / 3600).toFixed(1).replace(/\.0$/, '')} 小时`;
  }

  /** 最近一次对账状态中文标签。 */
  function statusText(status) {
    switch (status) {
      case 'ok':
        return '最近对账成功';
      case 'error':
        return '最近对账失败（本地状态未覆盖）';
      case 'idle':
        return '等待下次对账';
      case 'disabled':
        return '定时对账已关闭';
      default:
        return '尚未对账';
    }
  }

  /**
   * 解析本地修正模式：`none` 只读；`local` / `auto`（兼容别名）仅本地安全修正；
   * 未显式指定时跟随 `autoApplyLocal` 设置。与后端 `resolve_apply` 口径一致。
   */
  function resolveApplyMode(param, autoApplyLocal) {
    var p = param == null ? '' : String(param);
    if (p === 'none') return 'none';
    if (p === 'local' || p === 'auto') return 'local';
    return autoApplyLocal ? 'local' : 'none';
  }

  var SOURCE_LABELS = {
    on_demand: '按需触发',
    scheduled: '后台定时',
    manual: '人工确认'
  };

  /** 审计记录来源中文标签。 */
  function sourceLabel(source) {
    return SOURCE_LABELS[source] || String(source || '—');
  }

  /** 审计条目一行摘要：字段 before → after，附单号。 */
  function auditText(entry) {
    if (!entry || typeof entry !== 'object') return '';
    var before = entry.before == null ? '—' : entry.before;
    var after = entry.after == null ? '—' : entry.after;
    var cid = entry.client_order_id ? `（${entry.client_order_id}）` : '';
    return `${entry.symbol || '—'} ${entry.field || 'status'}: ${before} → ${after}${cid}`;
  }

  return {
    BUCKETS: BUCKETS,
    bucketOf: bucketOf,
    summarize: summarize,
    classify: classify,
    filterEntries: filterEntries,
    errorEntries: errorEntries,
    summaryTotal: summaryTotal,
    hasReconcileIssue: hasReconcileIssue,
    actionLabel: actionLabel,
    severityLabel: severityLabel,
    errorMessage: errorMessage,
    handlingHint: handlingHint,
    disposition: disposition,
    manualTarget: manualTarget,
    applyConfirmText: applyConfirmText,
    intervalEnabled: intervalEnabled,
    describeInterval: describeInterval,
    statusText: statusText,
    resolveApplyMode: resolveApplyMode,
    sourceLabel: sourceLabel,
    auditText: auditText
  };
});

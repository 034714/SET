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

  return {
    BUCKETS: BUCKETS,
    bucketOf: bucketOf,
    summarize: summarize,
    classify: classify,
    filterEntries: filterEntries,
    errorEntries: errorEntries,
    actionLabel: actionLabel,
    severityLabel: severityLabel,
    errorMessage: errorMessage,
    handlingHint: handlingHint
  };
});

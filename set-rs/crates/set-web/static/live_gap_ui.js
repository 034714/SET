/*
 * 实时会话 K 线缺口提示的纯映射逻辑（无 DOM / 无网络依赖）。
 *
 * 后端在检测到跳过的缺失 K 线时通过 gap_count / last_gap 上报；
 * 前端只负责判断是否需要弹 toast 与渲染面板提示，不补造 K 线。
 */
(function (root, factory) {
  const api = factory();
  if (typeof module !== 'undefined' && module.exports) {
    module.exports = api;
  } else {
    root.LiveGapUI = api;
  }
})(typeof self !== 'undefined' ? self : this, function () {
  'use strict';

  /** 缺口计数增加时返回 toast 内容；未增加或会话未运行返回 null。 */
  function gapNotice(prev, next) {
    if (!next || !next.running) return null;
    const before = Number((prev && prev.gap_count) || 0);
    const after = Number(next.gap_count || 0);
    if (after <= before) return null;
    return {
      title: '行情出现 K 线缺口',
      body: next.last_gap || `累计跳过 ${after} 根缺失 K 线，已按现有 K 线继续，不补造。`,
    };
  }

  /** 面板内提示文案；无缺口返回空字符串。 */
  function gapBanner(st) {
    const n = Number((st && st.gap_count) || 0);
    if (n <= 0) return '';
    return st.last_gap || `累计跳过 ${n} 根缺失 K 线，已按现有 K 线继续，不补造。`;
  }

  return { gapNotice, gapBanner };
});

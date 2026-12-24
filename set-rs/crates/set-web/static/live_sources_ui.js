/*
 * 实时模拟行情源下拉的纯映射逻辑（无 DOM / 无网络依赖）。
 *
 * 浏览器中挂载为 `window.LiveSourcesUI`；Node 测试环境通过 `module.exports` 导出。
 * 后端 `GET /api/live/sources` 返回权威列表，前端只负责把它渲染成选项；
 * 拉取失败时保留静态「离线模拟」兜底，不伪造远程源。
 */
(function (root, factory) {
  const api = factory();
  if (typeof module !== 'undefined' && module.exports) {
    module.exports = api;
  } else {
    root.LiveSourcesUI = api;
  }
})(typeof self !== 'undefined' ? self : this, function () {
  'use strict';

  /** 把后端 sources 映射成下拉选项；非法 / 缺 id 的条目跳过，local 永远保留。 */
  function buildOptions(sources) {
    const out = [];
    for (const s of Array.isArray(sources) ? sources : []) {
      if (!s || typeof s.id !== 'string' || !s.id) continue;
      out.push({
        value: s.id,
        label: typeof s.label === 'string' && s.label ? s.label : s.id,
        kind: typeof s.kind === 'string' ? s.kind : 'unknown',
        requiresKey: !!s.requires_key,
      });
    }
    // 保证离线模拟始终在最前，即使后端漏返回。
    if (!out.some((o) => o.value === 'local')) {
      out.unshift({
        value: 'local',
        label: '离线模拟（确定性 K 线，不联网）',
        kind: 'sim',
        requiresKey: false,
      });
    }
    return out;
  }

  /** 填充 select，保留当前已选值；select 缺失时返回 false。 */
  function populateSelect(select, sources) {
    if (!select) return false;
    const options = buildOptions(sources);
    const current = select.value;
    select.innerHTML = '';
    for (const o of options) {
      const opt = document.createElement('option');
      opt.value = o.value;
      opt.textContent = o.label;
      select.appendChild(opt);
    }
    if (current && options.some((o) => o.value === current)) {
      select.value = current;
    }
    return true;
  }

  /** 选中行情源时的提示文案；本地模拟返回空字符串。 */
  function sourceHint(kind) {
    if (kind === 'futures_public') {
      return '只读公共合约行情，无需 Key；网络或区域受限会显示失败原因，不会静默空表。';
    }
    if (kind === 'sim') {
      return '离线确定性 K 线，仅用于纸面成交，不代表真实流动性。';
    }
    return '';
  }

  /** 拉取并填充；成功返回选项数组，失败时静默保留静态兜底选项并返回 null。 */
  async function load(select, fetchImpl) {
    try {
      const f = fetchImpl || fetch;
      const resp = await f('/api/live/sources');
      if (!resp.ok) return null;
      const data = await resp.json();
      const options = buildOptions(data && data.sources);
      populateSelect(select, data && data.sources);
      return options;
    } catch (e) {
      return null;
    }
  }

  return { buildOptions, populateSelect, sourceHint, load };
});

/*
 * Tauri/CLI 打包边界离线审计（node:test，无第三方依赖）。
 * 运行：cd set-rs && node --test crates/set-web/tests/*.test.js
 */
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');

const root = path.resolve(__dirname, '..', '..', '..');
const repoRoot = path.resolve(root, '..');
const configPath = path.resolve(root, 'crates/set-desktop/tauri.conf.json');
const staticDir = path.resolve(root, 'crates/set-web/static');
const readmePath = path.resolve(root, 'README.md');
const packagingPath = path.resolve(root, 'docs/PACKAGING_WINDOWS.md');

const config = JSON.parse(fs.readFileSync(configPath, 'utf8'));
const readme = fs.readFileSync(readmePath, 'utf8');
const packaging = fs.readFileSync(packagingPath, 'utf8');

test('Tauri 前端资源指向内嵌静态目录，且未声明额外 bundle 资源', () => {
  assert.equal(config.build.frontendDist, '../set-web/static');
  assert.equal(config.bundle.resources, undefined);
  assert.equal(config.bundle.externalBin, undefined);
});

test('Tauri 打包目标为 NSIS 与 MSI，配置图标文件全部存在', () => {
  assert.deepEqual(config.bundle.targets.sort(), ['msi', 'nsis']);
  const iconDir = path.resolve(root, 'crates/set-desktop/icons');
  for (const icon of config.bundle.icon) {
    const file = icon.replace(/^icons\//, '');
    assert.ok(fs.existsSync(path.join(iconDir, file)), `缺少图标: ${icon}`);
  }
});

test('rust-embed 目录中的入口页面、图表库与 UI 纯函数模块均存在', () => {
  const expected = [
    'index.html',
    'terminal.html',
    'vendor/lightweight-charts.js',
    'chart_drag_ui.js',
    'chart_lines_ui.js',
    'cond_orders_ui.js',
    'reconcile_ui.js',
    'submit_state_ui.js',
    'paper_state_ui.js',
    'trade_feedback_ui.js',
    'review_ui.js',
  ];
  for (const file of expected) {
    assert.ok(fs.existsSync(path.join(staticDir, file)), `缺少前端资源: ${file}`);
  }
});

test('旧 Python/旧架构目录已从工作区移除，打包文档不把它们列为运行依赖', () => {
  const legacyDirs = [
    'web',
    'sim',
    'tests',
    'viz',
    'microstructure',
    'tools',
    'episodes',
    'knowledge',
  ];
  for (const dir of legacyDirs) {
    assert.equal(fs.existsSync(path.join(repoRoot, dir)), false, `旧目录仍存在: ${dir}`);
  }
  for (const text of [readme, packaging]) {
    assert.match(text, /PyInstaller|Nuitka/);
  }
  assert.match(packaging, /set-rs\/scripts\/smoke\.py/);
  assert.match(packaging, /bundle\.resources|externalBin/);
});

test('桌面 Cargo 依赖不引用旧 Python 包或运行时脚本', () => {
  const cargo = fs.readFileSync(
    path.resolve(root, 'crates/set-desktop/Cargo.toml'),
    'utf8',
  );
  for (const forbidden of ['fastapi', 'uvicorn', 'numpy', 'pandas', 'pyarrow', 'python-dotenv']) {
    assert.equal(cargo.includes(forbidden), false, `不应声明旧 Python 依赖: ${forbidden}`);
  }
});

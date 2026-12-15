# 提交说明

## 变更概述

<!-- 简要描述本次 PR 解决的问题与改动范围（哪些 crate / 前端文件 / 工作流）。 -->

## 变更类型

- [ ] 功能新增（纯函数 / 服务逻辑 / 前端接线）
- [ ] Bug 修复
- [ ] 文档整理
- [ ] CI / 工作流调整
- [ ] 测试补充
- [ ] 其他（请说明）

## 影响范围

- [ ] Rust 后端（`set-rs/crates/*`）
- [ ] 前端静态脚本（`set-rs/crates/set-web/static/*`）
- [ ] 工作流（`.github/workflows/*`）
- [ ] 文档（`docs/`、根 README）

## 自检清单

- [ ] `cargo fmt --all -- --check` 通过
- [ ] `cargo test --offline --workspace` 通过（记录通过 / 失败数）
- [ ] `cargo clippy --offline --workspace --all-targets` 未新增告警
- [ ] `node --check crates/set-web/static/*.js` 通过
- [ ] `node --test crates/set-web/tests/*.test.js` 通过
- [ ] 改动未引入新的第三方依赖；未修改交易 trait 对外接口
- [ ] 工作区无 `*.jsonl`、日志、凭据、`.env`、`*.key` 等被提交

## 测试与验证记录

<!-- 粘贴门禁实测数字：Rust 测试通过数 / 失败数、Clippy 告警数、前端测试通过数。离线无法验证的联网 / 真机项请在此注明。 -->

## 关联 Issue

<!-- 例如 Closes #123；无则填“无”。 -->

## 安全说明

本 PR 不包含 API Key、密钥或本机账户数据；默认保持只读，不绕过交易所风控或项目内的交易开关与人工确认。

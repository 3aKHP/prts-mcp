# ADR-0025：公开 Issue 的后量子加密诊断块机制（`issue-seal`）

- 状态：Accepted
- 决策日期：2026-12-07
- 关联：[`.github/issue-seal.json`](../../../.github/issue-seal.json)、[`.github/private-context.pub`](../../../.github/private-context.pub)、[`.github/workflows/pages.yml`](../../../.github/workflows/pages.yml)、[`SECURITY.md`](../../../SECURITY.md)

## 背景与问题

PRTS-MCP 的缺陷排查经常需要用户提供无法完全公开的非凭据上下文，例如私有镜像或内网代理地址（`GITHUB_MIRRORS`、`HTTPS_PROXY`、`PRTS_DATA_SOURCE_REPO`）、本机目录路径、自定义 CA 证书路径、客户端配置片段，以及原始 `stderr` 日志或 `/debug/*` 输出。公开 GitHub Issue 直接粘贴这类文本会暴露部署细节，而全部转入邮件私聊又割裂了 Issue 追踪上下文。同时，安全漏洞与 `GITHUB_TOKEN`、`PRTS_DEBUG_TOKEN` 等凭据必须继续留在独立私密渠道，不能与普通排障诊断文本混淆。

## 备选方案

1. **继续仅靠人工脱敏与邮件私发**：实现零成本，但复杂环境复现信息在脱敏过程中容易失真，且维护者侧缺少统一的结构化接收边界。
2. **托管后端表单或第三方密文服务**：引入线上服务运维、可用性依赖与服务端托管风险，不符合本仓轻量、自托管优先的工程边界。
3. **采用每仓独立的 `issue-seal`（`private-context:v1`）机制与零出网 GitHub Pages 静态加密页**：基于 `age` 后量子混合加密（`mlkem768x25519`），仓库仅保存公钥清单 `.github/issue-seal.json`、派生公钥 `.github/private-context.pub` 及静态加密页 `.github/pages/seal/`；私钥仅由维护者离线持有，不进入 Git 仓库或 CI 环境。

## 决定

采纳方案 3，为 `3aKHP/prts-mcp` 引入独立的 `issue-seal` 加密诊断块机制：

1. **公钥信任根与隔离**：为 `3aKHP/prts-mcp`（`repo_id = "1204990174"`）生成独立后量子密钥对（首个 `key_id` 为 `prts-mcp-2026-v1`）。`.github/issue-seal.json` 作为单源清单，`.github/private-context.pub` 为派生公钥文件（兼容原生 `age >= 1.3.0` 执行 `age -a -R .github/private-context.pub`）。密钥支持轮换与零 active 应急撤销。
2. **零出网静态加密页与最小权限部署**：`.github/pages/seal/` 提供零出网静态加密页（强制 CSP `connect-src 'none'` 与 `script-src 'self'`、禁用输入拼写检查、明文 24 KiB / 内层 JSON 32 KiB / 密文块 48 KiB 上限；本地离线打开时需经由本机静态 HTTP 服务以匹配 `script-src 'self'`）。`.github/workflows/pages.yml` 仅在 `refs/heads/main` 部署至 GitHub Pages，且将只读构建校验与携带 `pages: write` / `id-token: write` 的部署 job 分离。
3. **CI 一致性守门**：新增 `tools/ci/issue-seal.mjs` 及单元测试并接入 `ci.yml` 的 `workflow-lint` 与 `pages.yml` 的 `build` job，校验仓库身份绑定、清单不变量、`.pub` 逐字节一致性、静态页实际 CSP/脚本结构与 `recipient` 解析可用性，并支持针对基线核验 manifest 历史单调性。
4. **安全分类与协作边界**：安全漏洞须走 `SECURITY.md` 规定的私密渠道；API Key、Token、密码及高风险个人信息禁止放入公开 Issue、加密诊断块或未脱敏的漏洞报告中。公开 Issue 正文仍须提供脱敏后的问题描述，确保无私钥外部贡献者与 KHPilot 自动分诊可以正常工作；维护者解密后的文本按外部不可信含隐私数据处理，防范提示词注入，严禁回流到公开评论、PR、commit、源码、测试或文档。
5. **分支与上线节奏**：本机制按常规开发路径进入 `develop`，随正式版本发布合并至 `main` 后配合仓库 GitHub Pages 设置（Source 选 GitHub Actions）正式对外生效；不向 `lts/2.8` 与 `lts/1.7` 移植。若发生密钥泄露或需紧急停用，按 `CLAUDE.md` 路径 C（Hot-Fix）经由 Hot-Fix PR 将撤销清单合入 `main` 并确认禁用页上线，再回灌 `develop`。

## 后果

- **正面后果**：不触及 Rust 核心代码、Cargo 依赖许可清单或五条发行渠道产物（`.github/` 均不在分发白名单内），为普通故障排查补齐受控的隐私上下文通道。
- **限制与维护义务**：静态长期公钥在私钥泄露时不提供前向保密，因此必须严守“不放凭据与漏洞”红线；浏览器缓存与离线保存的旧副本无法远程召回，紧急撤销后需核对线上 Pages 部署结果，必要时先停用 Pages。首次合并至 `main` 前须由维护者确认 GitHub Pages Source 已切为 GitHub Actions，并离线备份私钥及执行恢复验证。

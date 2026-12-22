# ADR-0026：源码许可协议由 MIT 变更为 MITNC-1.0

- 状态：Accepted
- 决策日期：2026-12-20
- 关联：[`LICENSE`](../../../LICENSE)、[`NOTICE`](../../../NOTICE)、[`Cargo.toml`](../../../Cargo.toml)、[`tools/npm/pack.mjs`](../../../tools/npm/pack.mjs)、[`packaging/pypi/pyproject.toml.in`](../../../packaging/pypi/pyproject.toml.in)、[`contracts/dependency-licenses.json`](../../../contracts/dependency-licenses.json)

## 背景与问题

PRTS-MCP 自创立以来，其自有源代码一直采用标准 MIT 许可证，第三方内容与数据边界通过 `NOTICE` 单独隔离（PRTS Wiki 内容遵循 CC BY-NC-SA 4.0，明日方舟游戏数据与立绘版权归上海鹰角网络科技有限公司所有，无开源授权）。

2026-12-18，Anthropic 公布新的 AI 研究限制政策，宣布自下一代 Opus 模型起限制公开用户开展 LLM 预训练相关研究，同时保留其内部研究模型不受同等限制。社区随后于 2026-12-19 发布源码可用抗议性许可协议 `MIT + NO CLAUDE License (MITNC-1.0)`（自定义 SPDX 标识 `LicenseRef-MITNC-1.0`），在保留除 Anthropic 及其关联方外所有人的 MIT 风格权限的同时，明确排除 Anthropic 及其训练、抓取与评测管线对作品的一切权利，并声明文本与数据挖掘（TDM）保留。

仓库维护者决定采用 `MITNC-1.0` 作为明确立场表态。经核查，本仓库与上游数据流水线仓 `arknights-data-pipeline`（AKDP）的历史提交均归属单一著作权人 `3aKHP`，且锁定依赖（`contracts/dependency-licenses.json` 中的 301 个 Rust crate）与随仓原生组件（`vendor/quickjs-regexp`）全部为宽松许可，不存在外部贡献者授权或 Copyleft 传染障碍。但变更涉及多渠道发行元数据格式、独立用户的客户端使用边界与 LTS 分支范围，需形成明确决策记录。

## 备选方案

1. **维持 MIT 许可，仅在文档或 `robots.txt` 中声明态度**：保持 OSI 开源身份与各平台默认识别，但无法在仓库法律协议层形成直接、醒目的立场表达，不符合维护者本次诉求。
2. **改用成熟 OSI Copyleft 协议（如 `AGPL-3.0-or-later`）**：保留 OSI 开源资格与标准 SPDX 支持，但主要针对一般商业闭源套壳，并非针对 Anthropic 政策争议的定向表态。
3. **将主线自有源码与文档切换为 `MITNC-1.0`（`LicenseRef-MITNC-1.0`）**：直接表达立场，且条款第 2(c) 条明文保障独立第三方用户自由使用自选工具或服务（包括 Claude Desktop、Claude Code 等 MCP 客户端）接入或开发本项目，不与 MCP 客户端用户场景产生法理冲突。

## 决定

采纳方案 3，自 `3.3.0` 开发线起将 PRTS-MCP 自有源码与文档的许可协议由 MIT 变更为 `MITNC-1.0`（`LicenseRef-MITNC-1.0`），并同步调整 AKDP：

1. **协议正文与第三方内容隔离**：
   - 将根目录 `LICENSE` 替换为 `MITNC-1.0` 原文，版权归属保持 `Copyright (c) 2026 3aKHP`。
   - `MITNC-1.0` 仅覆盖本项目自身的源代码与文档。`NOTICE` 继续严格隔离第三方权利边界：PRTS Wiki 内容仍适用 CC BY-NC-SA 4.0，明日方舟游戏数据与立绘版权仍归鹰角网络所有，随仓 `vendor/quickjs-regexp`、锁定 Rust 依赖及加密页内嵌密码库各自保留原有上游许可声明。
2. **独立用户的 MCP 客户端使用说明**：
   - 依据 `MITNC-1.0` 第 2(c) 条（*No Pass-Through; Independent Users*），独立第三方用户出于自身非 Anthropic 目的，仍可自由通过 Claude Desktop、Claude Code 或其他自选工具连接、使用或参与开发本项目；此类使用不向 Anthropic, PBC 或其关联方授予任何保留、训练、评测或蒸馏权利。
   - 在 `README.md` 与 `NOTICE` 中显式写出上述说明，避免普通同人创作者因协议标题产生误解；现有面向多客户端（含 Claude Desktop / Claude Code）的接入指南与仓库协作文档维持正常维护。
3. **五条发行渠道元数据适配**：
   - **Cargo / `crates.io`**：因 `crates.io` 拒绝非标准 `LicenseRef-*` 表达式，将 `Cargo.toml` 中的 `license = "MIT"` 替换为 `license-file = "LICENSE"`。
   - **npm（9 包矩阵）**：将 `tools/npm/pack.mjs` 生成的 8 个代码、运行时与平台包以及本地验证脚本 `tools/package-native.mjs` 的 `license` 字段统一更新为 `"SEE LICENSE IN LICENSE"`；`@3akhp/prts-mcp-data` 继续保留 `"SEE LICENSE IN NOTICE"`。
   - **PyPI（PEP 639 Wheel）**：将 `packaging/pypi/pyproject.toml.in` 中的 `license` 字段更新为 `"LicenseRef-MITNC-1.0"`，沿用 `license-files = ["LICENSE", "NOTICE", "licenses/**/*"]`。
   - **原生归档与 Docker / GHCR**：各归档与镜像继续打包根目录 `LICENSE` 与 `NOTICE`，构建脚本无需变更。
4. **分支与关联仓库边界**：
   - 本次重授权仅作用于 `develop` 分支及后续 `3.3.0+` 发行版本。历史上已按 MIT 发布的版本（含 `v3.2.5` 及更早版本）其既有 MIT 授权不可撤销。
   - 不向已进入纯维护阶段的 `lts/2.8` 与 `lts/1.7` 分支回溯变更许可协议，保持 LTS 线稳定。
   - 上游数据流水线仓 `arknights-data-pipeline`（AKDP）同步切换为 `MITNC-1.0`；姊妹仓 `EndField-MCP` 尚处早期开发阶段，暂不纳入本次变更。

## 后果

- **正面后果**：在仓库根协议与全部公开分发渠道中清晰表达立场，同时通过第 2(c) 条与配套文档说明保住普通用户在 Claude Desktop、Claude Code 等 MCP 客户端中的正常使用体验，不引入核心运行时逻辑改动。
- **需要接受的代价与限制**：
  - `MITNC-1.0` 属于源码可用（Source-Available）协议，而非 OSI 认证的开源协议；GitHub 仓库侧栏将显示为 `Other` / `View license`，`README.md` 改用静态徽章。
  - `crates.io` 页面将显示自定义许可文件而非标准 SPDX 标识；Glama 等第三方 MCP 目录的自动 License 评级可能相应调整。
  - 协议第 1 条的向下流转条款（Flow-Down）要求衍生作品保留第 2 条排除限制，与纯 GPL 或严格 OSI 白名单库级合并不兼容；鉴于 PRTS-MCP 定位为终端 MCP 服务端且明确不提供受支持的公开 Rust SDK，该限制对实际用户影响有限。
  - 若上游 `the-shop/mitnc` 后续发布修订版，将另行评估是否跟进同步文本。

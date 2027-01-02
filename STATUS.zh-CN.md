# PRTS-MCP 项目状态

[English](STATUS.md)

## 分支与版本线状态

| 分支 / 版本线 | 当前状态 |
| --- | --- |
| 公开稳定版（`main`） | [`3.4.0`](https://github.com/3aKHP/prts-mcp/releases/tag/v3.4.0)（原生 Rust），已发布至 npm（`latest`）、PyPI、crates.io、GitHub Releases 与 GHCR（`:latest`、`:3`）。 |
| 主开发分支（`develop`） | `3.4.0-dev.0`（根目录原生 Rust Cargo 工程）。 |
| `lts/2.8` | Python 与 TypeScript 2.8.x 长期维护线（最新补丁版本 `2.8.2`，功能基线 `2.8.1`，24 个工具）。 |
| `lts/1.7` | Python 与 TypeScript 1.7.x 长期维护线（最新补丁版本 `1.7.3`，功能基线 `1.7.0`，32 个工具）。 |
| LTS 维护截止日（EOL） | `lts/2.8` 与 `lts/1.7` 均维护至 **2027-07-02**。 |

## 3.x 架构与仓库结构

- **运行时**：仓库根目录为原生 Rust 工程，静态链接 C 正则引擎组件（`vendor/quickjs-regexp/`），无需 JavaScript 或 Python 业务运行时。
- **核心能力**：提供 26 个 MCP 工具（`IMAGES_ENABLED=false` 时为 25 个），同时支持传统有状态会话（legacy）与 `2026-07-28` 无状态现代信封（modern）两代 MCP 协议，支持 Streamable HTTP 与 stdio 两种传输方式，并具备感知数据代际激活的游戏表、关卡、剧情与立绘自动同步能力。
- **各入口默认传输方式**：
  - `prts-mcp`（原生二进制、Cargo 安装与 npm 新主包）：默认使用 Streamable HTTP（`:3000/mcp`）；设置 `PRTS_TRANSPORT=stdio` 切换为 stdio。
  - `prts-mcp-ts`、`prts-mcp-ts-bun`（HTTP）与 `prts-mcp-ts-stdio`（stdio）：底层调用 Rust 二进制，保留 2.x 固定传输行为。
  - `prts-mcp-ghcr`（Docker 镜像默认入口，3.2.2+ PyPI Wheel 启动桥同样调用该入口）：保留默认 `stdio`；设置 `PRTS_TRANSPORT=http` 切换为 HTTP。
  - `prtsctl`（3.2.2 新增）：提供管理子命令（`config`、`doctor`、`data`、`service`、`runtime`、`serve`、`completion`），无参数运行时仅输出帮助信息。
- **仓库目录结构**：根目录包含 `Cargo.toml`、`src/`、`native/`、`vendor/`、`tests/`、`contracts/`、`tools/`、`packaging/` 与 `Dockerfile`。旧 Python 与 TypeScript 实现在 `lts/2.8` 与 `lts/1.7` 分支独立维护（见 [LTS 维护政策](docs/dev/LTS.md)）。源码许可证与第三方内容版权声明分别见 [LICENSE](LICENSE) 与 [NOTICE](NOTICE)。

## 3.4.0 — 架构加固、跨仓发布签名与 v2 探针停用

在保持 3.x 零配置无感升级、SQLite `user_version=1` 兼容与 **26 工具**契约不变的前提下，整合内部架构与并发加固并落地跨仓算法敏捷发布签名及 `images2-*` 探针停用（#421–#435）：默认源强制启用 fail-closed 分离签名校验（游戏数据 `manifest.json.sig` 与 `images-*` 立绘 `index.json.sig`，首期采用 Minisign 预哈希 `ED`，[ADR-0031](docs/dev/adr/ADR-0031-release-signing-and-agile-keyring.md)），内置双钥官方钥匙串（`contracts/trusted-keys.json`），严格校验 `tag`/`file` 绑定与按源成对拉取，并在验签开启时关闭非 `datarev-*` 遇 `manifest.json` 404 的历史放行后门；新增面向自定义 `PRTS_DATA_SOURCE_REPO` 的可选 `PRTS_DATA_SOURCE_PUBKEY` 验签配置，并在 `prtsctl config show` 与 `prtsctl doctor` 中展示生效签名策略；依据 [ADR-0032](docs/dev/adr/ADR-0032-retire-images-v2-activation.md) 停用 `src/sync/images_sync.rs` 中的 `images2-*` 自动发现探针并保留只读解析兼容；同期通过 `src/contracts/` 解耦模块边界，为 SQLite/JSON/本地立绘查询与 `/debug/*` 快照提供有界阻塞池、协作式取消与 30 秒超时，将原生正则单次堆上限收紧至 16 MiB，并加固存储路径校验、SQLite 准入/巡检、本地 PNG 完整性、现代 MCP 信封/路由头校验、同步诊断脱敏、统一 `GITHUB_MIRRORS` 校验、Wiki 解析与 `issue-seal` 脚本完整性。

## 3.3.3 — 原生正则、传输、同步与输入边界安全加固

围绕 3.x 原生 Rust 服务端落地全链路安全与稳定性加固，保留 `HOST=0.0.0.0` 默认值、SQLite Schema 兼容性与冻结的 v2.8.1 工具契约（#410–#416）：将 `native/regexp.c` 捕获/寄存器缓冲区扩大至 QuickJS `libregexp` 完整的 765 槽位并补齐 `lre_get_alloc_count` 与 `c_int::MAX / 2` UTF-16 边界检查，修补 `vendor/quickjs-regexp/libunicode.c` 分配失败清理逻辑并同步更新 `SOURCE.json`；全量强制 JavaScript `MAX_SAFE_INTEGER` 工具整型上界、对齐 `read_activity.page` 非空语义并改为防溢出分页切片；修复 MediaWiki 立绘 LRU 缓存淘汰下标错位，收紧 Wiki 重定向、全链路读体超时/上限、XML 128 层嵌套深度与 `get_imageinfo` 返回标题核验；加固同步激活锁 RAII 租约、`GITHUB_MIRRORS` 合法源校验与脱敏告警、读体超时镜像回退（独立 `.part` 原子提交）、不可信/缺失 `datarev-*` 资产默认拒绝、先验清单再解 ZIP、游戏数据 ZIP 与 SQLite 128 MiB 解压上限与双端 `canonicalize` 立绘目录隔离；为 HTTP `/mcp` 增设 2 MiB 请求体上限、64 项 / 32 MiB 批处理上限、1,024 会话 LRU 上限（禁用空闲超时时仍生效）、RFC 6454 `Origin` 校验（HTTPS 反代服务浏览器客户端时须转发对外 `Host`/`X-Forwarded-Host` 与 `X-Forwarded-Proto`）及 Unix/Windows 控制面瞬态错误退避恢复；同时完成发布工作流 40 位 Action SHA 锁定、`rustup-init` `1.29.4` 与 `npm@11.21.0` 完整性校验、`native-v6-*` C/FFI 缓存键补齐与 Linux npm `libc: ['glibc']` 数组修正。

## 3.3.2 — 卫戍协议历史赛季归档、旧版 SSE/Ping 修复与失败重跑加固

新增卫戍协议可选历史退役赛季与版本归档消费支持（`zh_CN/gamedata/excel/_akdp/stronghold_protocol.json`、`prts-mcp-stronghold-archive/v1`，[ADR-0029](docs/dev/adr/ADR-0029-stronghold-historical-archive.md)），在解压 JSON、内置只读 ZIP（`prts-mcp-bundle/v2`）与 SQLite 三种后端统一生效且零 SQLite Schema 变更，支持已退役的 `act1autochess`、`act2autochess` 与撤下的 `AUTOCHESS` 历史版本与活表 `activity_table.json` 无缝共存且不做跨版本元数据拼接。同步修复旧版 Streamable HTTP 空闲 SSE 清理并恢复旧版 HTTP/stdio `ping` 响应，通过按 `attempt-<n>` 隔离汇总前平台工件与 `collect.mjs` 同平台同 attempt 确定性选取加固 `gh run rerun --failed` 恢复链路（保持最终候选快照不可变），补强集成战略同名月度小队与搜索摘要双后端回归测试，并补齐 Legacy 协议版本文档（`2025-11-25`）。

## 3.3.1 — 卫戍协议多版本 VFS、内置备用数据归档存储与发布链路加固

为卫戍协议版本化赛季（`AUTOCHESS`）新增 `/stronghold_protocol/<season_id>/versions/<version_id>/...` 全版本挂载视图，支持视图内闭合链接与显式 `path_prefix` 单版本或跨版本检索（[ADR-0027](docs/dev/adr/ADR-0027-stronghold-multiversion-vfs.md)）。将 npm（`@3akhp/prts-mcp-data`）、五平台原生归档与 Docker 镜像内置的只读备用数据切换为 `prts-mcp-bundle/v2`（`layout: "archives"`，[ADR-0028](docs/dev/adr/ADR-0028-bundled-archive-data-storage.md)）三份原始未解压 ZIP 归档，将 `@3akhp/prts-mcp-data` 解压规模由 4,011 个文件 / 约 522 MB 缩减至 8 个文件 / 约 60.6 MB，并保留构建期校验、代际缓存只读 ZIP 读取与 `prtsctl data verify` 校验能力。同步补齐 PyPI Wheel 全部层级第三方许可文件及 PEP 639 端到端核验，加固 GHCR 写前预检与有限读回重试，并通过 `main` 原生缓存预热、按操作系统族去重 MSRV 检查与 npm 两波发布提速 CI 与发版流水线。

## 3.3.0 — 子玩法 VFS 架构、同步凭据隔离与 MITNC-1.0

引入类 Linux 虚拟文件系统（VFS）子玩法挂载树（`list_modes`、`get_mode_entry` 与 `search(scope="modes", path_prefix=...)`），将工具面扩展至 **26 个**（`IMAGES_ENABLED=false` 时为 25 个），在零 SQLite Schema 变更（保持 `user_version=1`）下覆盖集成战略（`rogue_1`–`rogue_6` 通用资料、主题独有模块、按手记名查结局与按干员查月度小队）和卫戍协议（支持新版 `AUTOCHESS` 与旧版 `AUTOCHESS_SEASON`、分模式首领生命值、策略限制、基础与精锐干员对照、驻防特质、盟约与装备合成）。同步将 `GITHUB_TOKEN` 严格收敛至 `api.github.com` Release 列表首跳请求，新增后量子加密 Issue 诊断块支持（`issue-seal` / `private-context:v1`），更新锁定 Rust 与 PyPI 打包依赖，并将自有源码与文档许可协议切换为 `MITNC-1.0`（`LicenseRef-MITNC-1.0`，见 [ADR-0026](docs/dev/adr/ADR-0026-mitnc-source-license.md)）。

## 3.2.5 — 稳定化、五渠道验收与里程碑收官

`3.2.x` 收官纪念版本（利刃所指）：为 `prtsctl doctor` 新增只读磁盘空间余量检查，将 v1 本地立绘 SHA-256 校验迁至 `spawn_blocking` + 流式 `ring` 摘要，在自动生成的 GitHub Release 说明中补齐全部五条发行渠道，通过 3 层依赖波次并行校验提速 npm 发布，并完成全仓 80 篇公开文档全量审查与修订。

## 3.2.4 — 立绘修复与依赖维护

Wiki 立绘默认下载上限提高至 8 MiB（可通过环境变量或 TOML 的 `PRTS_MAX_IMAGE_BYTES` 调整），并完整保留图片原始字节。同时将 `zip` 依赖升级至 `9.0.5`，并在 CI 中加入了锁定依赖许可证清单的自动生成与校验。

## 3.2.3 — 统一应用配置

统一 TOML 配置已覆盖网络代理、Wiki 附加 CA、本机管理通道与既有运行参数。服务端与 `prtsctl` 共用这套启动配置，环境变量仍保持更高优先级；修改网络或管理通道设置后需重启服务生效。详见 [CLI 手册](docs/admin/cli.md)。

## 3.2.2 — 管理 CLI 与 PyPI 原生发行

- **管理 CLI（`prtsctl`）**：提供本地配置管理、环境诊断、一次性同步、`systemd` 生命周期控制，以及显式启用的本机运行期管理。
- **多渠道分发**：PyPI 开始提供五平台原生 Rust Wheel（要求 `Python >= 3.11`，不含内置备用数据），Cargo 安装则包含全部六个公开二进制入口。详见 [CLI 手册](docs/admin/cli.md) 与 [候选发行流程](docs/dev/RELEASE-CANDIDATES.md)。

## 3.2.1 — Cargo 源码发行

`crates.io` 渠道支持从源码安装原生服务器（需 `Rust >= 1.89` 与 C 编译器），不含内置备用游戏数据。安装验证与发布配置见 [候选发行流程](docs/dev/RELEASE-CANDIDATES.md#5-cargo-源码发行)。

## 3.2 — 默认 SQLite 与 v2 图片

- **默认 SQLite 后端**：游戏数据默认采用 SQLite 后端。未设置 `PRTS_DATA_BACKEND`、`PRTS_DATA_DB` 且无自定义 JSON 路径时，服务会在数据库完成校验前自动使用 JSON 备用数据，就绪后自动切换新请求；显式指定 SQLite 后端或 `PRTS_DATA_DB` 时不回落 JSON，设置 `PRTS_DATA_BACKEND=json` 则继续使用既有 JSON 数据卷。
- **v2 立绘同步**：本地立绘同步引入了 v2 多分片发布解析能力。根据 [ADR-0032](docs/dev/adr/ADR-0032-retire-images-v2-activation.md)，AKDP 已正式取消 `akdp-images/v2`（`images2-*`）生产激活（继续维持已签名的 v1），`3.4.0` 已停用 `images2-*` 自动发现探针并保留只读解析兼容。详见 [数据同步说明](docs/admin/data-and-sync.md)。

## 3.1.3 — 自定义 GitHub 数据源

通过 `PRTS_DATA_SOURCE_REPO=owner/repo` 可指定兼容的 GitHub 仓库作为数据与本地立绘同步源，并在独立目录下隔离存储；默认源部署继续沿用既有路径与数据卷。详见 [数据同步说明](docs/admin/data-and-sync.md#发布签名与自定义-github-数据源)。

## 3.1 — 可选 SQLite 后端

3.1 默认仍使用 JSON 后端，同时新增了通过 `PRTS_DATA_BACKEND=sqlite` 或 `PRTS_DATA_DB` 启用的可选 SQLite 后端，并完整保持工具契约与既有 JSON 数据卷兼容。

## 3.0 迁移阶段进展

- **M0–M1（基线冻结与根目录导入 — 已完成）**：冻结 TS/v2.8.1 行为对照契约（`contracts/`），完成 `lts/2.8` 发布隔离，将原生 Rust 工程导入仓库根目录并建立 Rust CI 与源码包校验。
- **M2（五平台原生、npm 与 Docker 分发包装 — 已完成）**：
  - **M2A**：完成五大目标平台（`linux-x64`、`linux-arm64`、`windows-x64`、`darwin-arm64`、`darwin-x64`）的原生构建、ABI 审计（Linux `glibc 2.28`、Windows 静态 CRT、macOS `14.0`）与独立归档运行验证（见 [NATIVE-PLATFORMS.md](docs/dev/NATIVE-PLATFORMS.md)）。
  - **M2B**：完成 9 包结构的 npm 分发包装（`prts-mcp`、`prts-mcp-ts`、`@3akhp/prts-mcp-runtime`、`@3akhp/prts-mcp-data` 及 5 个平台包）与内置备用数据在五大平台的安装运行验证（见 [NPM-DISTRIBUTION.md](docs/dev/NPM-DISTRIBUTION.md)）。
  - **M2C**：完成 Linux `x64` / `arm64` 双架构 Docker 镜像构建与旧版数据卷兼容验证（见 [DOCKER-DISTRIBUTION.md](docs/dev/DOCKER-DISTRIBUTION.md)）。
- **M3（候选版发布自动化 — 已完成）**：通过 `.github/workflows/release-rust.yml` 公开发布 [`3.0.0-alpha.3`](https://github.com/3aKHP/prts-mcp/releases/tag/v3.0.0-alpha.3)，完成 9 个 npm 包的 OIDC provenance 签名发布、GitHub Release 44 项资产上传与 GHCR 双架构镜像发布，同时保持 `latest` 及 LTS 渠道标签不变（见 [RELEASE-CANDIDATES.md](docs/dev/RELEASE-CANDIDATES.md)）。
- **M4（候选版真机 E2E、升级与回滚 — 已完成）**：在 WSL 环境下基于公开 `3.0.0-alpha.3` 完成 24 工具套件校验、真实 MCP 客户端干员与立绘交互、游戏数据与立绘基线/增量同步，以及 npm `2.8.1` 旧数据卷的平滑升级与回滚验证（见 [E2E.md](docs/dev/E2E.md)）。
- **M5（3.0.0 正式版发布 — 已完成）**：`3.0.0-rc.3` 通过生产服务器全生命周期观测（含一次自然的数据与立绘代际更新）及与 2.8.1 的同负载内存对照。`3.0.0` 从 `main` 发布，npm、GHCR 与 GitHub Releases 的 `latest` 已切换，并已回灌 `develop`。`crates.io` 独立上架、管理 CLI 与新功能开发均安排在 3.0.0 正式发布之后。

## 历史版本发布记录（Python / TypeScript）

下表汇总已发布的 1.x 与 2.x 版本（含 1.7 LTS 维护补丁）。完整的版本变更明细请参阅 [CHANGELOG.zh-CN.md](CHANGELOG.zh-CN.md)。

| 版本 | 日期 | 亮点 |
|------|------|------|
| 2.8.2 | 2026-10-22 | LTS：除名已被泄露的 eMudhra CA 根证书（3.1.2 安全响应的回移） |
| 2.8.1 | 2026-10-11 | 肉鸽剧情补充目录：六个事件的发现、读取、搜索与角色追踪；旧数据包兼容 |
| 2.8.0 | 2026-10-10 | 干员深度数值（面板插值 / 技能逐等级 / 天赋逐档 + `skills` 搜索范围）；连字符 `versionId` 同步兼容 |
| 2.7.4 | 2026-09-15 | HTTP 会话空闲淘汰双实现一致（Python 支持 `SESSION_IDLE_TIMEOUT_MS`；TS 剩余预算重排 + 严格十进制解析） |
| 2.7.3 | 2026-09-05 | 数据修订（`datarev-`）发现与校验；缓存恢复防降级；章节摘要一致性 |
| 2.7.2 | 2026-08-22 | ID 回显引号双实现统一；artwork/item 列表排序码点序对齐 |
| 2.7.1 | 2026-08-18 | 图片同步应用完整 AKDP 增量链（#179）；结构不符的 `building_data` 在双实现中一致降级（#178） |
| 2.7.0 | 2026-08-15 | 干员基建技能（`basic_info` 新段 + `building_skills` 搜索范围）；本地立绘皮肤元数据；2.7 模块重构收口 |
| 2.6.2 | 2026-08-12 | GameData 成对同步幂等性修复：未变化同步周期不再替换激活元数据或清空缓存（#152） |
| 2.6.1 | 2026-08-10 | 模板嵌套字段安全渲染与响应格式错误处理；活动剧情页码校验与越界提示 |
| 2.6.0 | 2026-08-09 | MCP SDK v2 双时代协议支持；阿米娅升变形态立绘；聚合指标、六会话内存基准与同机金丝雀对照 |
| 2.5.2 | 2026-08-09 | npm 生产依赖安全更新；AKDP 直接敌人数据库支持；剧情标量 `Decision`；立绘 token 归属校验 |
| 2.5.1 | 2026-08-07 | GameData 成对同步重试修复；manifest 404 时兼容降级；图片 SHA-256 校验；CI 升级 Node 24 |
| 2.5.0 | 2026-08-07 | 干员立绘工具 `operator_artwork`；数据源切换至自建 `arknights-data-pipeline`；TS stdio HTTP 泄漏修复 |
| 2.4.0 | 2026-07-29 | 常驻服务自动同步；GameData excel/levels 原子成对发布；共享卷跨进程协调与锁续租 |
| 2.3.1 | 2026-07-10 | TypeScript 生产依赖安全更新；同步 `prts-mcp-ts-stdio` npm 锁文件 bin 元数据 |
| 2.3.0 | 2026-07-08 | 传输方式对齐：Python 新增 Streamable HTTP，TypeScript 新增 stdio，两套实现均支持两种传输 |
| 2.2.0 | 2026-07-08 | TypeScript 默认生产运行时切换为 Bun（Dockerfile/CI/scripts）；Node 保留为可选路径 |
| 2.1.0 | 2026-07-07 | TypeScript 正式支持 Bun 可选运行时；新增 `prts-mcp-ts-bun` 与 Bun Dockerfile |
| 2.0.2 | 2026-07-07 | TS HTTP MCP 冒烟测试程序；Bun 候选运行路径；`search_prts` 重定向解析与技术页面过滤修复 |
| 2.0.1 | 2026-07-03 | 修复 `list_story_events` 缺失剧情数据时的输出通道包装；统一 TS 文本结果辅助函数；补充 MCP 示例配置 |
| 2.0.0 | 2026-07-03 | 工具面收敛（32 → 23）与连接级结构化输出通道（`structuredContent`） |
| 1.7.3 | 2026-10-22 | LTS：除名已被泄露的 eMudhra CA 根证书（3.1.2 安全响应的回移） |
| 1.7.2 | 2026-09-26 | LTS：共享同步元数据兼容与原子写入；镜像归一化；分页、Unicode 排序/正则、剧情决策与敌人数据库修复；依赖安全更新 |
| 1.7.1 | 2026-07-10 | LTS：PRTS 搜索重定向与技术页过滤；Docker 离线备用数据；TS 生产依赖安全更新 |
| 1.7.0 | 2026-07-02 | 1.7 LTS 基线：剧情角色追踪 + 模块拆分（32 工具） |
| 1.6.1 | 2026-06-03 | 干员密录发现 + 搜索缓存优化（30 工具） |
| 1.6.0 | 2026-05-28 | 关卡敌人跨源融合 + 物品/材料数据域（29 工具） |
| 1.5.0 | 2026-05-25 | 关卡数据域：`list_stages`、`get_stage_info`、`search_stages`（24 工具） |
| 1.4.2 | 2026-05-25 | 修复 Streamable HTTP 会话池 400 错误 |
| 1.4.1 | 2026-05-19 | 生产修复：ZipStore 缓存、会话泄漏、`httpx` 复用与双实现一致性修正 |
| 1.4.0 | 2026-05-19 | 模板提取工具 + 敌人图鉴（含战斗属性） |
| 1.3.1 | 2026-05-19 | 修复 trap/token 同名干员 ID 碰撞 |
| 1.3.0 | 2026-05-18 | PRTS 深度集成：章节列表、分类标签、链接遍历 |
| 1.2.0 | 2026-05-14 | 剧情摘要工具 + LLM 管线 |
| 1.1.1 | 2026-05-14 | PRTS API 修复（`action=parse` 替代 `prop=extracts`） |
| 1.1.0 | 2026-05-14 | 全文搜索工具 |
| 1.0.0 | 2026-05-13 | 首个稳定版，1.x 工具面冻结 |

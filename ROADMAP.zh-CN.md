# PRTS-MCP 路线图

[English](ROADMAP.md)

当前公开稳定版为 `3.4.0`，服务端已统一为单一的原生 Rust 实现，并完整保留 TS/v2.8.1 的产品与工具契约；主开发分支 `develop` 继续推进（`3.4.0-dev.0`）。

## 3.4.0 — 架构加固、跨仓发布签名与 v2 探针停用

在保持 3.x 零配置无感升级且工具面维持 **26 个**（`IMAGES_ENABLED=false` 时为 **25 个**）不变的前提下，已完成内部架构加固并交付跨仓发布签名与 `images2-*` 探针停用（#421–#435）：

- **内部架构、并发隔离与可靠性地基**：已通过 `src/contracts/` 破除跨层与循环模块依赖、统一生产 SHA-256 至 `ring`、补齐 JSON 后端查询取消/阻塞隔离与本地立绘异步读取、优化剧情缓存代际身份与 SQLite 查询谓词，并收尾 `3.3.3` 延后的同步与协议边界审查项。
- **跨仓算法敏捷发布签名（[ADR-0031](docs/dev/adr/ADR-0031-release-signing-and-agile-keyring.md)）**：已引入算法中性的 detached `<asset>.sig` 签名资产（`manifest.json.sig` 与 `index.json.sig`，首期采用 Minisign 预哈希 `ED`）以及双钥托管（`ci-auto-1` + `maintainer-cold-1`）的算法敏捷钥匙串（`contracts/trusted-keys.json`）；默认源强制 fail-closed 验签并关闭非 `datarev-*` 遇 `manifest.json` 404 的旧放行后门，自定义源（`PRTS_DATA_SOURCE_REPO`）默认不强制配密钥并支持可选 `PRTS_DATA_SOURCE_PUBKEY` 启用同等级验签。
- **取消 `images2-*` 生产激活并停用自动探针（[ADR-0032](docs/dev/adr/ADR-0032-retire-images-v2-activation.md)）**：已正式取消 `akdp-images/v2`（`images2-*`）生产激活，继续以已签名的 `akdp-images/v1`（`images-*`）稳定服务至 `lts/2.8` EOL（`2027-07-02`），并在 `src/sync/images_sync.rs` 中停用 `images2-*` 自动发现探针，同时保留只读解析兼容。

## 3.5.0（规划中）— 统一多分组美术资产体系（`artwork-*`）

下一小版本规划方向，直接建立在 `3.4.0` 发布签名基础设施之上：

- **统一多分组美术资产体系（`artwork-*`）**：独立设计与交付新一代多分组美术资产通道，统一接入干员与非干员美术资产（剧情 CG、NPC/剧情立绘等），采用分层 WebP + 可选 PNG 原图、不可变 `STORE` ZIP、内容寻址存储（CAS）与可选按需 HTTP `206` 冷读，并在创世阶段直接复用 [ADR-0031](docs/dev/adr/ADR-0031-release-signing-and-agile-keyring.md) 签名钥匙串，不破坏既有 `images-*` 消费者。

## 3.3.3 — 原生正则、传输、同步与输入边界安全加固

完成 3.x 原生 Rust 服务端全链路安全与防崩加固（#410–#416），保留 `HOST=0.0.0.0` 默认值、SQLite Schema 兼容性与冻结的 v2.8.1 工具契约：加固原生 C FFI 正则捕获与寄存器缓冲区（765 槽位 + `lre_get_alloc_count` + `c_int::MAX / 2` UTF-16 上限）及内置 `libunicode.c` 分配失败清理；强制全量工具 `MAX_SAFE_INTEGER` 整型上界与安全分页切片；修复 MediaWiki 立绘 LRU 淘汰索引错位并收紧 Wiki 重定向、响应体上限、XML 深度与标题核验；加固同步激活锁租约（`LeaseGuard`）、`GITHUB_MIRRORS` 合法源过滤与脱敏告警、读体超时镜像回退、不可信/缺失 `datarev-*` 资产默认拒绝、先验清单再解 ZIP、游戏数据 ZIP/SQLite 128 MiB 解压上限与规范化目录隔离；为 HTTP `/mcp` 增设 2 MiB 请求体上限、64 项 / 32 MiB 批处理上限、1,024 会话 LRU 上限（禁用空闲超时时仍生效）、RFC 6454 `Origin` 校验（HTTPS 反代服务浏览器客户端时须转发对外 `Host`/`X-Forwarded-Host` 与 `X-Forwarded-Proto`，详见 `docs/admin/deployment.md`）与控制面监听容错；同步锁定发布工作流 Actions/安装器校验并补齐 `native-v6-*` C/FFI 缓存失效键。

## 3.3.2 — 卫戍协议历史赛季归档、旧版 SSE/Ping 修复与失败重跑加固

完成 AKDP 与 PRTS-MCP 跨仓卫戍协议历史赛季与版本归档交付（`zh_CN/gamedata/excel/_akdp/stronghold_protocol.json`、`prts-mcp-stronghold-archive/v1`，[ADR-0029](docs/dev/adr/ADR-0029-stronghold-historical-archive.md)），在解压 JSON、内置 ZIP 与 SQLite 三后端零 SQLite Schema 变更生效，并通过 `3.3.1`、`lts/2.8`、`lts/1.7` 与两大兼容投影仓全链路验收。同期修复旧版 Streamable HTTP 空闲 SSE 回收与旧版 HTTP/stdio `ping` 兼容，以按 `attempt-<n>` 隔离前置工件与 `collect.mjs` 同平台同 attempt 选取加固失败任务重跑，补强集成战略月度小队与搜索摘要回归覆盖，并补齐 Legacy 协议版本清单（`2025-11-25`）。

## 3.3.1 — 卫戍协议多版本 VFS、内置备用数据归档存储与发布链路加固

已交付卫戍协议版本化赛季（`AUTOCHESS`）多版本 VFS 视图（`/stronghold_protocol/<season_id>/versions/<version_id>/...`），提供视图内闭合链接与显式 `path_prefix` 检索（[ADR-0027](docs/dev/adr/ADR-0027-stronghold-multiversion-vfs.md)），上游历史赛季归档作为后续方向继续评估。同步将 npm（`@3akhp/prts-mcp-data`）、五平台原生归档与 Docker 镜像的内置只读备用数据迁移为 `prts-mcp-bundle/v2`（`layout: "archives"`，[ADR-0028](docs/dev/adr/ADR-0028-bundled-archive-data-storage.md)），将 `@3akhp/prts-mcp-data` 解压体积由 4,011 文件 / 约 522 MB 降至 8 文件 / 约 60.6 MB；补齐 PyPI 第三方许可文件完整性校验与 GHCR 写后读回重试，并通过 `main` 原生缓存预热、按操作系统族去重 MSRV 检查及 npm 两波发布与逐包遥测提速 CI/CD 流水线。

## 3.3.0 — 子玩法 VFS 架构、同步凭据隔离与 MITNC-1.0

已交付类 Linux 虚拟文件系统（VFS）挂载树与 `ModeProvider` 插件层，新增 `list_modes` / `get_mode_entry` 两个通用工具并扩展 `search(scope="modes", path_prefix=...)`，将工具总数稳定在 **26 个**（`IMAGES_ENABLED=false` 时为 **25 个**），避免工具面随子玩法线性膨胀。一期覆盖**集成战略**（`rogue_1`–`rogue_6` 通用资料、按 `moduleTypes` 显式门控的各主题独有模块，以及按手记标题与干员成员检索）与**卫戍协议**（当前数据包中的正式赛季，支持新版 `AUTOCHESS` 与旧版 `AUTOCHESS_SEASON`、分模式首领生命值、基础与精锐干员对照、驻防特质、盟约与装备合成），零 SQLite Schema 侵入（保持 `user_version=1`），并与 `read_story`、`get_operator_basic_info`、`get_enemy_info`、`get_stage_info` 建立经快照核验的跨工具跳转（[ADR-0024](docs/dev/adr/ADR-0024-gamemode-vfs-architecture.md)）。同期收紧 `GITHUB_TOKEN` 作用域、新增 `issue-seal` 后量子加密诊断块支持（[ADR-0025](docs/dev/adr/ADR-0025-issue-seal-encrypted-diagnostics.md)），并将自有源码与文档许可切换为 `MITNC-1.0`（[ADR-0026](docs/dev/adr/ADR-0026-mitnc-source-license.md)）。卫戍协议同赛季多版本浏览与上游历史赛季归档将作为 `3.3.x` 后续方向继续推进。

## 3.2.5 — 稳定化、五渠道验收与里程碑收官

作为 `3.2.x` 五渠道原生发行的收官纪念版本（利刃所指），交付了 `prtsctl doctor` 磁盘空间余量诊断、v1 立绘 `spawn_blocking` + `ring` 流式校验、五渠道发布说明补齐、npm 分层并行发布提速以及全仓公开文档全量审查与修订。

## 3.2.4 — 立绘修复与依赖维护

Wiki 立绘默认下载上限提高至 8 MiB（可通过环境变量或 TOML 的 `PRTS_MAX_IMAGE_BYTES` 调整），并完整保留图片原始字节。同时将 `zip` 依赖升级至 `9.0.5`，并在 CI 中加入了锁定依赖许可证清单的自动生成与校验。

## 3.2.3 — 统一应用配置

网络代理、Wiki 附加 CA 与本机管理设置均已纳入统一 TOML 配置，服务端与 `prtsctl` 共用解析结果，同时保持与既有环境变量部署的兼容。

## 3.2 — 默认 SQLite 与 v2 图片

- **默认 SQLite 后端**：游戏数据默认采用 SQLite 后端，数据库就绪前自动使用 JSON 备用数据，校验通过后自动切换新请求。
- **v2 立绘同步**：本地立绘同步引入了 v2 多分片发布解析、增量更新与跨基线校验复用。AKDP 生产始终维持在 v1（`images2-*` 发布数为 `0`）；根据 [ADR-0032](docs/dev/adr/ADR-0032-retire-images-v2-activation.md)，已正式取消 `akdp-images/v2`（`images2-*`）生产激活，并在 `3.4.0` 停用 `images2-*` 自动发现探针，后续由 `3.5.0` 的统一 `artwork-*` 通道直接承接。

## 3.1.3 — 自定义 GitHub 数据源

新增 `PRTS_DATA_SOURCE_REPO`，支持在独立目录中从兼容的 GitHub 仓库同步游戏数据与本地立绘。对象存储源与发布签名作为独立方向推进，见 [ADR-0017](docs/dev/adr/ADR-0017-custom-github-data-source.md)。

## 3.1 — 可选 SQLite 数据后端

3.1 仍以 JSON/ZIP 作为默认后端，同时引入了完整保留源数据、控制剧情扫描资源并支持独立原子同步的可选 SQLite 后端。自 3.2 起 SQLite 成为默认后端，3.x 全程继续支持 JSON。

## 3.0 Rust 迁移阶段

| 阶段 | 工作内容 | 状态 |
| --- | --- | --- |
| **M0** | 冻结 3.0 范围、入口默认行为、根目录布局、LTS 维护策略与分发架构。 | 已完成 |
| **M1A** | 建立 `lts/2.8` 分支，将旧线维护发布与稳定版 `latest` 标签隔离。 | 已完成 |
| **M1B** | 将原生 Rust 工程导入仓库根目录，从 `develop` 移除旧语言目录，建立 Rust CI 与源码包验证。 | 已完成（PR #228） |
| **M2A** | 完成五大目标平台的原生构建、ABI 基线审计与独立归档运行验证（见 [NATIVE-PLATFORMS.md](docs/dev/NATIVE-PLATFORMS.md)）。 | 已完成（PR #229） |
| **M2B** | 完成 `prts-mcp`、`prts-mcp-ts`、共享启动桥/内置备用数据及 5 个平台包的 npm 分发验证（见 [NPM-DISTRIBUTION.md](docs/dev/NPM-DISTRIBUTION.md)）。 | 已完成 |
| **M2C** | 完成 Linux `x64`/`arm64` 双架构 Docker 镜像与旧版数据卷兼容验证（见 [DOCKER-DISTRIBUTION.md](docs/dev/DOCKER-DISTRIBUTION.md)）。 | 已完成 |
| **M3** | 建立候选发行物汇总、单一版本校验与隔离的公开发布自动化（见 [RELEASE-CANDIDATES.md](docs/dev/RELEASE-CANDIDATES.md)）。 | 已完成（[`3.0.0-alpha.3`](https://github.com/3aKHP/prts-mcp/releases/tag/v3.0.0-alpha.3)） |
| **M4** | 基于公开候选发行物完成真实客户端 E2E、数据与立绘同步、以及 2.8.1 旧卷升级与回滚验证（见 [E2E.md](docs/dev/E2E.md)）。 | 已完成 |
| **M5** | 完成 RC 在生产服务器上的全生命周期观测和专项压测，发布 `3.0.0` 正式版，切换 `latest` 稳定标签并回灌 `develop`。 | 已完成（[`3.0.0`](https://github.com/3aKHP/prts-mcp/releases/tag/v3.0.0)） |

## 3.0 之后的规划（Post-3.0 Backlog）

在完成 3.0 Rust 运行时统一后，后续主题按一次聚焦一个方向逐步交付：

- **已交付 — 上架 crates.io（3.2.1）**：支持从源码安装并通过 OIDC 自动发布，详见 [候选发行流程](docs/dev/RELEASE-CANDIDATES.md#5-cargo-源码发行)。
- **已交付 — PyPI 原生发行（3.2.2）**：提供五平台原生 Rust Wheel（要求 `Python >= 3.11`，不含备用游戏数据），通过 OIDC 发布。
- **已交付 — 管理 CLI（3.2.2）**：`prtsctl` 涵盖配置管理、环境诊断、一次性数据操作、`systemd` 生命周期控制、本机在线查询、异步同步任务与白名单配置重载，详见 [CLI 手册](docs/admin/cli.md)；独立守护进程暂缓。
- **待规划 — 新工具与数据域扩展**：公开招募标签反查、干员模组数据、技能专精/升级材料消耗、攻击范围形状等。
- **已交付 — 跨仓发布签名（3.4.0）**：分离签名校验（`manifest.json.sig` 与 `index.json.sig`）、内置双钥官方钥匙串与自定义源可选 `PRTS_DATA_SOURCE_PUBKEY` 验签均已上线（[ADR-0031](docs/dev/adr/ADR-0031-release-signing-and-agile-keyring.md)）。
- **待规划 — 数据容灾与 AKDP 协同**：多源对象存储备份镜像（[ADR-0016](docs/dev/adr/ADR-0016-self-hosted-object-storage-data-source.md)）与统一多分组美术资产通道 `artwork-*`（`3.5.0`，[ADR-0032](docs/dev/adr/ADR-0032-retire-images-v2-activation.md)）作为后续方向持续跟进。

## 维护与兼容政策

`lts/2.8`（24 个工具）与 `lts/1.7`（32 个工具）均维护至 **2027-07-02**，期间仅接收兼容性、安全性、数据同步与关键缺陷修复，且不更新稳定版 `latest` 标签。旧线修复若同样适用于 Rust，将在 `develop` 上单独移植实现，绝不跨语言目录整分支合并。详细规则请参阅 [VERSIONING.md](docs/dev/VERSIONING.md) 与 [LTS.md](docs/dev/LTS.md)。

---

## 已交付里程碑与历史设计记录

以下章节保留 1.x 与 2.x 各关键版本发布时的功能主题与设计背景。完整的逐版本变更记录见 [CHANGELOG.zh-CN.md](CHANGELOG.zh-CN.md) 与 [STATUS.zh-CN.md](STATUS.zh-CN.md)。

### 1.6.0 — 关卡跨源融合 + 道具/材料数据域

已于 2026-05-28 发布。发布详情见 [项目 CHANGELOG](CHANGELOG.zh-CN.md)。

**关卡跨源融合**
- `get_stage_enemies(stage_id)` — 该关卡出现的敌人 + **关卡级数值**（而非 `get_enemy_info` 返回的 level-0 默认值）。
- `get_enemy_appearances(name)` — 反向查询：该敌人出现在哪些关卡。
- `get_enemy_info(name)` 增加可选 `stage_id` 参数，返回该关卡下的具体数值变体。

**主要主题：道具数据域**
- `list_items(category?)` — 按类别列出物品（材料、装置、芯片等）。
- `get_item_info(name)` — 物品详情：用途、获取方式。
- `search_items(pattern)` — 正则搜索。

### 1.7.0 — 剧情角色追踪（LTS）

**剧情角色追踪（无新数据源——基于现有剧情 JSON 索引化）**
- `find_character_appearances(name, scope?, max_events?)` — 该角色出现的章节 / 活动（说话：对话角色名精确匹配；被提及：名字作为子串出现在台词/旁白中）。已随 1.7.0 发布。
- `find_speakers_in(event_id)` — 该活动中所有发言角色及其台词数。已随 1.7.0 发布。

1.7.0 是最后一个 1.x 功能版本。原计划中的干员深度能力不再继续作为 1.x 新工具加入，而是推迟到 2.0 工具面重设计中重新评估。

### 2.0 边界变化

三个值得 major 升级的结构性变更。

#### 工具面合并（上下文预算）

1.x 工具面在 1.7.0 LTS 时已达到 32 个。旗舰长上下文模型不在乎；但对 128K 级别模型，每个工具 schema 都吃 prompt 预算并降低工具选择准确率。2.0 按 *schema 形态* 在服务端合并——合并参数结构和输出形态相似的工具，保留语义真正不同的工具——把工具面降到 **23 个**，不损失能力。

**背景**：MCP 协议层目前无原生 deferred tool loading 支持。已关闭提案：lazy hydration（#1978）、lazyRegistration（#2376）。开放草案：tool-search query（#1821）、token-bloat 缓解（#1576）。Claude Code 的 ToolSearch 是 Anthropic API 层特性（`tool_reference` blocks），不能移植到 Cursor / Cline / Chatbox。

**已在 2.0 交付**：

- `search(scope, pattern, max_results)` 把 `search_data` / `search_enemies` / `search_stages` / `search_items` / `list_search_scopes` 合并为一个以 `scope` enum（`operators` / `enemies` / `stages` / `items`）为键的工具。剧情台词搜索仍为独立的 `search_stories`，因其过滤器（角色、台词类型、上下文行）形态不同。
- `prts_page(page_title, action, ...)` 把 `read_prts_page` / `list_prts_sections` / `get_prts_categories` / `get_prts_links` / `get_prts_template` 合并为一个以 `action` enum 为键的工具。
- `list_stories(event_id, include_summaries=true)` 现前置活动级 LLM 概览，吸收了原 `get_event_summary`。单章深摘要工具 `get_story_summary` 不变。
- 这三次合并背后的 deprecated 旧别名从 2.0 工具面移除。1.7 LTS 线保留现有 32 工具面。

**明确不合并的部分**：

- 干员三件套（`get_operator_archives` / `voicelines` / `basic_info`）：输出形态和长度差异大，合并反而降低 LLM 选择准确率，得不偿失。
- 敌人成对工具（`list_enemies` / `get_enemy_info`）：同上。（敌人搜索工具 `search_enemies` 已并入跨域 `search(scope="enemies")`，见上方说明。）
- 剧情工具（`read_story` / `read_activity` / `get_story_summary`）：在相关但不同的数据上做真正不同的动作。

合并的门槛：参数形态相同、输出长度和结构相似、LLM 在它们之间做选择本质上是在选近义词。

#### 输出通道（structuredContent）

2.0 经 MCP 原生 `structuredContent` 字段新增结构化输出。控制面是单个**连接级** `output_channel` 开关（`content`（默认）/ `structured` / `both`），Python 经 `PRTS_OUTPUT_CHANNEL` 环境变量设置，TypeScript 经查询字符串 / 请求头 / 环境变量设置。结构化工具（17 个）携带真实结构化载荷，含可链式调用的 ID 与 raw/label 字段对；叙事工具（6 个）仅 content。默认 `content` 通道保留 1.x 人类可读的 markdown 输出，故不支持的客户端（如 Chatbox）无需配置即不受影响。

**设计选择——用通道，而非 per-call 格式参数。** 原路线图提出 per-call 的 `output_format=markdown|json` 参数，并在 2.0 把默认翻转为 `json`。**该形态在设计阶段被否决。** 主要消费者是 LLM agent，JSON 会令 prompt token 膨胀 ~15–30%——这将抵消工具面合并带来的上下文预算收益。因此 markdown 始终作为 `content` 文本，结构化数据走独立通道，两轴正交。**默认不**翻转为 JSON。

各工具的通道映射与客户端配置见 [2.0 迁移指南](docs/migration-1.x-to-2.0.md)。

#### 双实现等价化（Python ↔ TypeScript）

2.0 收窄但未取消两套实现之间事实上的角色分工。**已在 2.0 交付**：

- npm 包和 PyPI 包的**能力面对等**——相同的 23 个工具名、参数、structuredContent 载荷，以及跨实现共享的 parity fixture。
- 环境变量名称和默认值统一（`PRTS_OUTPUT_CHANNEL`、`GAMEDATA_PATH`、`STORYJSON_PATH`、`GITHUB_TOKEN`、`GITHUB_MIRRORS`）。

**跨传输协议同步——已于 2.3.0 交付。** 原目标“两套实现都同时支持 stdio **和** Streamable HTTP”（Python 上 HTTP、TypeScript 上 stdio）曾后置到 2.0 之后，已在 2.3.0 交付。Python 经 `PRTS_TRANSPORT` 选择传输（stdio 默认 | http）；TypeScript 经 bin 选择（`prts-mcp-ts`[-bun] = HTTP，`prts-mcp-ts-stdio` = stdio）。自 2.3.0 起部署推荐为“按场景选择，而非按语言”。

#### 清理

- 移除晚期 1.x 仍残留的 0.x 兼容 shim（如果有）。
- 移除 2.0 迁移方案引入的 deprecated 工具别名（见上方“工具面合并”部分）。

#### 2.0 不包含的工作

- 不重写 MCP 协议层。
- 不引入 stdio + HTTP 之外的传输方式。
- 不破坏数据同步语义。
- **不实现自定义的 deferred tool loading 方案**。若 MCP spec 标准化（如 SEP-1821 合入），则采纳；否则合并 + 描述优化就是我们的回答。

---

### 2.7.0 — 已于 2026-08-15 发布

原草案中的干员基建技能（`get_operator_basic_info` 携带有界 `building_skills` 区，以及 `search` 新增 `building_skills` scope）与时装/立绘元数据条目已随 2.7.0 发布——详见 [项目 CHANGELOG](CHANGELOG.zh-CN.md)。`LOCAL_IMAGE=true` 下 `operator_artwork(action="list")` 的皮肤元数据富化是从原 2.8.0 候选提前的条目；该次 2.8.0 占位仅为目标版本号，未承载主题。

### 2.8.0 — 已于 2026-10-10 发布

主题：补齐干员数值查询的三个缺口——特定等级面板、技能各等级效果、天赋逐档效果。发布内容详见 [项目 CHANGELOG](CHANGELOG.zh-CN.md)。

- `get_operator_basic_info(name, action="skills")`：干员战斗技能的逐等级效果（Lv1-7 与专精各级）。`skill_table.json` 提升为经过验证的数据集契约条目。
- `get_operator_basic_info(name, action="stats", phase?, level?)`：干员特定精英阶段与等级的面板数据，按关键帧线性插值并以 PRTS Wiki 公开面板值校准；省略 phase/level 时返回各精英阶段 Lv1/满级面板 + 信赖/潜能加成摘要。
- `get_operator_basic_info` 天赋段增量扩展：每个天赋槽输出逐档候选（解锁精英阶段/等级、潜能档），既有最高档 `name`/`description` 字段语义不变。
- `search` 新增 `skills` scope：按技能效果关键词跨干员反查。
- 工具面保持 24。技能与面板通过 `get_operator_basic_info` 的可选 action 查询；默认 `basic` 保留既有短档案，每次只返回所选内容，避免默认输出膨胀。
- 该版本未包含技能升级材料费用、模组和攻击范围形状；1.7 LTS 工具面不动。实现层细节（数据路径、占位符语法、插值与校准口径）由各 feature PR 的 CHANGELOG 承载。

### 2.8.1 — 已于 2026-10-11 发布

肉鸽剧情补充目录接入既有剧情工具，支持六个事件的发现、章节读取、搜索与角色追踪；兼容不携带可选目录的旧数据包，工具面保持 24。

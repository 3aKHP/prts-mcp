# ADR-0024：3.3.0 子玩法资料的虚拟文件系统（VFS）挂载树架构

- 状态：Accepted
- 决策日期：2026-12-01
- 关联：[Issue #350](https://github.com/3aKHP/prts-mcp/issues/350)、[Issue #354](https://github.com/3aKHP/prts-mcp/issues/354)、[VERSIONING.md](../VERSIONING.md)、[ADR-0001](ADR-0001-sqlite-data-backend.md)、[ADR-0014](ADR-0014-branch-model-and-merge-back.md)、[contracts/sqlite-schema-v1.sql](../../../contracts/sqlite-schema-v1.sql)

## 背景与问题

截至 3.2.x，PRTS-MCP 的 24 个工具（`IMAGES_ENABLED=false` 时为 23 个）按全游戏通用的**实体种类**划分（干员、敌人、关卡、物品、剧情、Wiki）。2.8.1 已通过补充剧情目录（`story_supplement.json`）将集成战略六主题的剧情章节接入既有剧情工具，但子玩法的大量专有资料仍不可达。

准备重启集成战略适配（[#350](https://github.com/3aKHP/prts-mcp/issues/350)）并面向即将接入的**卫戍协议**（Stronghold Protocol）以及未来可能的危机合约、生息演算等子玩法时，暴露出四个核心架构张力：

1. **维度正交导致的工具面膨胀风险**：每个子玩法均包含多种主题/赛季与专有机制。例如集成战略六常驻主题含 6,249 条物品记录、131 个跨主题同名但效果不同的名称、66 组强化变体、2,852 条场景片段，以及各主题独有的机制模块（如水月的 `SANCHECK`/`DICE`，萨米的 `CHAOS`/`TOTEMBUFF`/`VISION`，岁的 `COPPER`/`WRATH`/`CANDLE`/`SKY`，黑流树海的 `GRID_ZONE`/`WEATHER`/`SCRAP`）；卫戍协议在 `activity_table.json` 的 `AUTOCHESS_SEASON` 下亦分 `act1autochess` / `act2autochess` 多赛季，含盟约（`bondInfoDict`）、策略分队（`bandDataListDict`）、干员驻防特质（`garrisonDataDict`）、装备（`trapChessDataDict`）、效果词条（`effectInfoDataDict`）、首领与关卡，且同一 ID（如 `yanShip`、`band_bldsk`）在不同赛季的数值与文案存在差异。若按子玩法分别新增工具，工具面将线性失控。
2. **层级深度不统一**：不同玩法、不同主题与不同机制的自然分类深度并非固定三层（例如卫戍协议的「赛季 → 盟约」，集成战略的「主题 → 藏品 / 强化变体 / 场景片段」，以及岁主题通宝等带大量子变体的结构）。
3. **语义污染与事实重叠风险**：将藏品、盟约、词条、场景片段硬塞进现有的 `get_item_info` 会破坏普通物品（掉落、加工、商店）的既有语义；反之，某些实体在通用表与玩法表中同时存在但承载不同维度的事实（例如 `act1autochess_m01` 同时存在于普通 `stage_table` 与卫戍协议两期 `stageDatasDict`，普通表保存基础关卡档案，两期玩法表分别记录权重 60 与 50 及适用子模式），不能简单按“老工具能否读到 ID”一刀切。
4. **物理存储与版本节奏约束**：3.x 须同时兼容默认 SQLite（[ADR-0018](ADR-0018-sqlite-default-with-json-fallback.md)）与 JSON 后端（含自定义 `GAMEDATA_PATH`）；且 `3.2.5` 聚焦跨渠道升级验收与稳定化，新增公共工具按 [VERSIONING.md](../VERSIONING.md) 惯例优先排入 Minor 版本（`3.3.0`）。

## 备选方案

1. **按子玩法分别新增专属工具（如 `list_roguelike_relics`、`get_stronghold_bond`）**
   - 否决：工具数量随玩法数量成倍增长，劣化 LLM 工具选择准确率与上下文占用。
2. **零新增工具：将子玩法资料硬塞进现有 `list_items` / `get_item_info` / `list_stages`**
   - 否决：跨主题/跨赛季同名冲突严重，普通物品字段对藏品无意义，且遭遇场景、结局索引、坍缩范式、盟约等实体在现有工具中无语义落脚点。
3. **仅新增 1 个路由工具（将 `list` 与 `get` 合并为 `action="list" | "get"`）**
   - 否决：虽可将工具总数仅增至 25（对比本方案的 26），但单工具参数语义混杂；既然已决定为子玩法引入通用入口，拆分为语义清晰的一对工具更利于调用方理解与参数校验。
4. **首版不抽插件 trait，先用具体类型硬编码集成战略**
   - 否决：卫戍协议已明确排在近期接入序列中，且已通过本地真实数据（`AUTOCHESS_SEASON`）与集成战略（`roguelike_topic_table`）完成双玩法结构交叉验证，直接建立轻量化 `ModeProvider` 抽象层可避免二次返工。
5. **为子玩法新建独立的第二份 SQLite 数据库文件**
   - 否决：双 DB 会使现有的同步下载、校验、代际原子切换、跨进程锁与备用数据卷管理复杂度翻倍。

## 决定

### 1. 逻辑模型：类 Linux 虚拟文件系统（VFS）挂载树与路径契约

所有子玩法资料对外统一呈现为一棵**支持任意深度嵌套的虚拟目录树**，每个子玩法作为根路径 `/` 下的一级挂载点：

- **命名分层规则（有意区分对外语义与底层稳定 ID）**：
  - **一级挂载目录**：统一采用官方英文 `snake_case`，避免混用游戏底层表名（如 `crisis`、`climb_tower`）：
    - `/integrated_strategies/...`（集成战略，对应 `roguelike_topic_table` / `roguelike_table`）
    - `/stronghold_protocol/...`（卫戍协议，对应 `activity_table` 下 `AUTOCHESS_SEASON`）
    - 未来扩展：`/contingency_contract/...`（危机合约）、`/reclamation_algorithm/...`（生息演算）、`/stationary_security_service/...`（保全派驻）等。
  - **二级主题/赛季目录与叶子 ID**：有意沿用上游稳定 ID（如 `rogue_6`、`act2autochess`、`rogue_3_relic_legacy_16`、`yanShip`），避免因展示文案变动破坏引用；玩家俗称（如「傀影」「IS#6」「水月」）由名称搜索与展示名元数据承载。
  - **中间分类目录名**：由 PRTS-MCP 统一定义规范英文复数/单数名词（如 `relic`、`ending`、`scene`、`bonds`、`bands`），不直接暴露上游不稳定字段名。
- **目录出现规则**：机制目录必须依据上游显式声明决定（例如 `roguelike_topic_table` 中各主题的 `moduleTypes`——傀影为 `[]`，黑流树海为 `GRID_ZONE`/`WEATHER`/`SCRAP`），不得仅按 `modules` 字典是否存在 key 判断（上游在各主题下均可能保留全量空 key）。不在 Tool Schema 中硬编码各主题专有分类枚举。
- **路径（`path`）稳定性承诺**：
  - **同快照一致性**：同一数据快照内，`list_modes` 与 `search(scope="modes")` 对同一叶子条目返回同一条规范 `path`；其中 `type="entry"` 的路径原样传给 `get_mode_entry` 保证读回同一条目，`type="dir"` 的路径继续传回 `list_modes` 向下展开。
  - **跨代稳定性**：当上游仍提供同一条目且 ID 延续时，一级挂载点、主题/赛季 ID 与上游条目 ID 承诺跨代稳定；若上游撤下条目，按旧路径读取返回未找到。PRTS-MCP 定义的中间分类目录名在 3.x 内保持稳定，若确需调整须保留兼容别名或按 [VERSIONING.md](../VERSIONING.md) 的 Minor 受控调整流程过渡。

### 2. 工具面：新增 `list_modes` / `get_mode_entry` + 扩展 `search`

工具总数由 24 增至 **26**（`IMAGES_ENABLED=false` 时由 23 增至 **25**），后续新增任何子玩法均不再增加工具数量：

- **`list_modes`（`ls` 语义）**：浏览目录树。不传 `path` 时列出根目录 `/` 下已挂载的玩法；传入任意目录 `path` 时返回其子节点列表（含 `path`、类型 `dir | entry`、中文展示名、计数与分页信息）。
- **`get_mode_entry`（`cat` 语义）**：**只接受精确 `path`**，读取单个叶子条目的结构化详情（效果、背景、已有解锁文案、强化变体及关联链接）。不承担模糊名查询，避免与 `search` 职责重叠。
- **`search`（`grep` 语义，公开 Schema 扩展）**：复用现有 `search` 工具，新增 `scope="modes"` 与可选路径前缀过滤参数（如 `path_prefix`），统一承担关键词查找、跨主题/跨赛季同名消歧（返回带主题名、摘要与规范 `path` 的候选列表）。上述 schema 变更同步更新工具发现快照与契约测试。

### 3. 边界铁律与跨工具关联

- **事实归属分工**：
  - 既有通用工具继续负责全游戏基础档案（`read_story` / `search_stories` 负责剧情正文、`get_operator_basic_info` 负责干员基础档案、`get_enemy_info` 负责敌人图鉴、`get_stage_info` 负责普通关卡基础档案）；
  - 玩法 VFS 目录负责**玩法/赛季上下文专属语义与实体**（藏品、强化变体、场景片段、主题机制、结局索引、卫戍协议盟约/策略/装备/赛季关卡权重等）。当某实体同时存在于通用表与玩法表时（如 `act1autochess_m01`），VFS 赛季条目呈现该赛季的适用模式与权重，并链接回通用基础档案。
- **区分「关系依据」与「可调用目标」**：
  - 条目详情通过带类型的关联字段衔接既有工具，遵循 [#350](https://github.com/3aKHP/prts-mcp/issues/350) 的三级来源口径：`direct`（上游显式 ID 关系）、`catalog`（既有补充目录映射）、`hint`（文本线索或 PRTS Wiki 说明页名；`hint` 仅给出页面名，**绝不主动发起网络请求**，保持 VFS 离线可用）。
  - 因既有 `get_enemy_info` / `get_operator_basic_info` 接受中文 `name` 而非上游原始 ID，且剧情包可能缺章，Provider 须区分“原始关联依据（保留上游 ID 与来源类型）”与“可调用目标（仅在当前数据快照中解析并核对目标存在后，才附上目标 `tool` 与可直接回传的 `args`）”。
- **扩展约束**：新玩法接入允许在目录树中长出任意**新名词**（新目录/新条目类型）；仅当未来引入带输入状态的**新操作**（如局内伤害模拟、路线求解）时，才单独评估新增工具。
- **3.3.0 一期范围裁决**：
  - **肉鸽关卡暂不纳入 3.3.0 一期**（与 [#350](https://github.com/3aKHP/prts-mcp/issues/350) 保持一致，避免一期出现无法跳转 `get_stage_enemies` 的半成品，留待二期统一打通）；
  - **卫戍协议一期仅纳入正式赛季 `AUTOCHESS_SEASON`**（`act1autochess` / `act2autochess`），初版验证活动 `act1vautochess`（`AUTOCHESS_VERIFY1`）暂不纳入。

### 4. 内部解耦：`ModeProvider` 插件层

在 `src/domain/` 下设立独立的玩法目录模块，工具层仅做极薄的参数校验与分发：

- **VFS 核心层**：负责路径规范化与路由、挂载点注册表、统一分页、跨主题/跨赛季检索聚合与关联目标核对骨架。
- **`ModeProvider` trait**：各子玩法（如 `integrated_strategies/`、`stronghold_protocol/`）作为独立模块实现挂载、目录列举、条目读取与检索记录投影，彼此零耦合。
- **缺表降级与损坏报错分离**：旧数据包缺少可选玩法表，或表存在但尚无对应玩法区块（例如早期 `activity_table.json` 尚无 `activity.AUTOCHESS_SEASON`）时，属于正常缺失，根目录略过该挂载点（不报错）；若目标表或对应区块存在但 JSON/结构解析失败，访问该玩法时显式返回存储/解析错误，避免静默吞错。
- **按数据代次惰性投影**：每个 Provider 随当前数据代次惰性解析一次原始表并缓存轻量化投影，避免每次请求重复展开大表（AKDP 实际发布的 `roguelike_topic_table.json` 约 12 MB，Kengxxiao 上游快照约 18 MB），数据切换代次时同步失效。

### 5. 物理存储：阶段一零侵入复用 `zh_CN.sqlite`，阶段二按需编译预投影

- **阶段一（3.3.0 落地，零 Schema 侵入）**：不修改 [contracts/sqlite-schema-v1.sql](../../../contracts/sqlite-schema-v1.sql)（保持 `user_version=1`），不改动 AKDP 发布制品契约。各 `ModeProvider` 统一通过现有 `DataView::excel_store()` 读取 Excel 源表（SQLite 后端读 `excel` 命名空间，JSON 后端读 Excel 目录，发布 ZIP 由同步层先解包；同时兼容自定义 `GAMEDATA_PATH`），按代次在内存中构建轻量化 VFS 投影。阶段一在 SQLite 后端下，`search(scope="modes")` 同样走该内存投影检索（区别于其他走 `searches` 表的域）。
- **阶段二（按实测按需演进）**：若未来接入多个大型子玩法后，实测内存或冷启动延迟需要优化，可由 `data_compiler` 在编译期将 VFS 节点与检索记录预写入现有泛化表 `entities(dataset, bucket, key, ordinal, payload, aux)` 与 `searches(scope, ordinal, text, payload)`，继续保持单数据库文件部署。阶段二读取派生表时，**必须确认该玩法的预投影已完整生成**，不得仅凭 `user_version=1 && derived_complete=1` 盲目切换；遇到无玩法预投影的旧数据库时，自动回退至阶段一的原表运行时投影。

### 6. 版本排期与 `next/*` 临时分支策略

本架构与集成战略一期适配归属 **`3.3.0`**，从 `3.2.5` 候选范围解耦。参照 [ADR-0014](ADR-0014-branch-model-and-merge-back.md) 的长期分支模型：

- 在 `3.2.5` 收尾期间，从 `develop` 临时拉出集成分支 **`next/3.3`**，承接 `3.3.0` 系列的短命 `feat/v3.3.0-*` PR；预发布候选分支继续沿用 `release/v<version>`（与现行发布校验脚本一致），npm 预发布沿用 `next` dist-tag；
- **治理与 CI 边界**：`next/3.3` 为临时集成分支，不构成第五条长期分支。所有指向 `next/3.3` 的 PR 均触发 PR CI，按现行策略分档（docs 档 / 普通档 / `ci:full` 全量档），但 `next/3.3` 本身的 push 不触发常设 push CI 且默认不在 `develop-protect` Ruleset 覆盖内，合并仍严格遵循人工审查与双轨 CR；
- **同步、版本号与合回衔接**：`next/3.3` 存续期间暂不提前修改 `Cargo.toml` 与 `versions.json`，并定期以 **merge**（不 rebase）将 `develop` 的新提交同步至 `next/3.3` 以避免后期冲突堆积。先行在双语 `ROADMAP` 登记 `3.3.0` Minor 主题，待 `3.2.5` 发布时按 [ADR-0014](ADR-0014-branch-model-and-merge-back.md) 在 release 分支的 Reopen 提交中直接将 `develop` 推进至 `3.3.0-dev.0` 并回灌，随后通过 **PR（不 squash）** 将 `next/3.3` 合回 `develop` 并删除临时分支。

## 后果

### 正面

- **外部工具面封顶**：以 +2 工具的固定增量承接集成战略、卫戍协议及未来所有同类子玩法，杜绝工具数量线性膨胀。
- **契约边界清晰**：`list_modes` / `get_mode_entry` / `search(scope="modes")` 职责完全正交；事实归属分工与可调用目标核对机制避免了跨工具失效跳转与数据语义丢失。
- **阶段一存储零侵入**：不破坏现有 SQLite Schema、AKDP 契约、JSON 备用卷与自定义 `GAMEDATA_PATH` 部署，同时为阶段二单库预投影预留平滑路径。
- **4.0 演进试验田**：在子玩法域先行实证 VFS 挂载树与三元组交互，为 [#354](https://github.com/3aKHP/prts-mcp/issues/354) 的 4.0 评估提供真实依据。

### 负面与代价

- 通用目录工具的描述较专用工具更抽象，依赖逐层发现（`list_modes` → `get_mode_entry`）与高质量 `search` 摘录来引导 Agent 下钻。
- 阶段一采用按代次惰性解析与内存检索，需以 AKDP 实际发布包（约 12 MB 的 `roguelike_topic_table.json` 与 `activity_table.json`）实测冷路径延迟与常驻内存增量。
- 新增 2 个公共工具与 `search` 新域/参数需同步更新工具发现快照、契约测试与用户文档。

### 验证与下一步

1. 基于 `next/3.3` 首个实现 PR 优先交付 `ModeProvider` 核心骨架与 **4 条纵向切片**：
   - 集成战略「残破合影」（跨主题同名消歧，并验证带主题俗称如「傀影」「水月」时的别名检索命中）；
   - 集成战略萨米「地形图」（`difficultyUpgradeRelicGroups` 四强化变体）；
   - 集成战略水月结局「平凡即是喜乐」（手记解析并核对 `story_key` 后跳转 `read_story`）；
   - 卫戍协议关卡 `act1autochess_m01`（跨两赛季不同权重 + 链接普通基础关卡档案，验证第二个 Provider 对同一抽象的适配）。
2. 以真实 Agent 仅凭工具声明跑通上述 4 条任务，验证交互体验与内存/延迟基线后，再铺开集成战略六主题全量与卫戍协议完整接入。

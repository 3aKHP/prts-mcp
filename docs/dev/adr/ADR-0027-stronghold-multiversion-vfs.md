# ADR-0027：卫戍协议多版本 VFS 双视图与前缀检索契约

- 状态：Accepted
- 决策日期：2026-12-24
- 关联：[ADR-0024](ADR-0024-gamemode-vfs-architecture.md)、[VERSIONING.md](../VERSIONING.md)、[docs/user/tools-guide.md](../../user/tools-guide.md)

## 背景与问题

[ADR-0024](ADR-0024-gamemode-vfs-architecture.md) 确立了 3.3.0 的子玩法 VFS 挂载树与规范路径契约，其中要求同一快照内 `list_modes` 与 `search(scope="modes")` 返回一致的规范路径，并在上游延续同一条目 ID 时保持路径跨代稳定。3.3.0 对 `activity_table.json` 中的版本化卫戍协议区块 `activity.AUTOCHESS[season_id]` 仅取最高语义版本挂载至 `/stronghold_protocol/<season_id>/<category>/<entry_id>`，快照内并存的早期版本（例如同一赛季下并存的 `V3_1` 与 `V3_1_1`）无法通过 VFS 浏览或对比。

将多版本卫戍协议资料暴露到 VFS 时，需要同时裁决四个契约问题：

1. **双视图身份与向后兼容**：既要 100% 保持 3.3.0 既有默认路径 `/stronghold_protocol/<season_id>/<category>/<entry_id>` 的语义不变，又要为快照中的全部真实版本提供可独立访问的规范路径。
2. **单版本显示边界**：如果只在版本数大于等于 2 时才挂载 `versions/` 目录，当上游从双版本缩减为单版本时，剩余版本已经公开的显式路径会突然消失，违背跨代路径稳定性承诺。
3. **默认搜索去重与跨版本对比**：若将显式版本与默认视图一同投入无前缀或赛季前缀的 `search(scope="modes")`，每次默认搜索都会对最新版本的全部条目返回重复结果，并挤占 `max_results` 配额。
4. **内存占用与版本隔离**：每个版本需要独立构建盟约成员、驻防归属、精锐棋子与装备合成关系，严禁跨版本拼补或串链；同时应避免对最新版本做整树深拷贝，也不能为此引入过度设计的通用 VFS 符号链接系统。

## 备选方案

1. **仅在版本数不少于 2 时挂载 `versions/` 目录**
   - 否决：单版本升级为双版本时显式路径才出现，后续上游若撤下旧版本导致版本数回退为 1，仍在快照中的最新版显式路径也会随之消失，破坏外部引用稳定性。
2. **废除默认分类路径，要求所有版本化赛季一律经由 `versions/<version_id>/...` 访问**
   - 否决：破坏 3.3.0 已发布的 `/stronghold_protocol/<season_id>/<category>/<entry_id>` 规范路径，不符合 3.3.x Patch 兼容承诺。
3. **将所有版本条目全部纳入默认 `search(scope="modes")` 索引**
   - 否决：默认搜索会在最新版上产生双份重复命中，并把旧版本条目混入默认查询，降低检索信噪比且影响 `max_results` 截断结果。
4. **对最新版本执行两次完整挂载并深拷贝条目，或在 VFS 核心层引入通用符号链接**
   - 否决：两次挂载会重复保存不可变条目载荷、关系边与正文；通用符号链接则会把仅属于卫戍协议的双视图需求扩散至整个 VFS 核心层与集成战略模块。
5. **保持 `versions/` 按默认字典序排列**
   - 否决：当存在两位数版本段（如 `V3_2` 与 `V3_10`）时，纯字典序会把 `V3_10` 排在 `V3_2` 之前，不符合版本演进顺序。

## 决定

本 ADR 作为 [ADR-0024](ADR-0024-gamemode-vfs-architecture.md) 的增补记录生效，不改写 ADR-0024 的既有历史正文。

### 1. 双视图规范路径与挂载规则

为卫戍协议的版本化赛季正式定义两个正交视图，同一视图内 `list_modes`、`search`、`get_mode_entry` 与内部 `links` 完全闭合：

- **默认视图**：`/stronghold_protocol/<season_id>/<category>/<entry_id>` 跟随当前快照该赛季的最高语义版本（按 `compare_version_keys` 判定），100% 保持 3.3.0 路径、展示名与字段语义不变。
- **显式版本视图**：凡 `activity.AUTOCHESS[season_id]` 存在非空版本映射（无论包含 1 个还是多个版本），一律在 `/stronghold_protocol/<season_id>/versions/<version_id>/<category>/<entry_id>` 下挂载该映射中的**全部真实版本（含最新版）**。
- **数据来源边界**：
  - 旧版无版本层的 `activity.AUTOCHESS_SEASON` 赛季不挂载 `versions/`，不虚构版本号。
  - `activity.AUTOCHESS[season_id]` 为空映射时不虚构版本，也不覆盖同名旧版赛季。
  - 当同一 `season_id` 同时出现在 `AUTOCHESS_SEASON` 与非空 `AUTOCHESS` 中时，非空 `AUTOCHESS` 覆盖 `AUTOCHESS_SEASON`。
  - 两个视图均继续跳过空分类目录，不强制每个版本生成 9 个非空分类。

### 2. 单次投影与共享不可变条目

- 每个真实版本仅执行一次 `Season::mount()`，独立构建各自的 `Relations` 以及盟约、驻防、精锐棋子、效果参数与装备合成关系，严禁跨版本拼补或串链。
- 最新版本的不可变条目载荷与关系边仅在内存中持有一份（以 `Arc<dyn ModeEntry>` 封装并由默认视图与显式最新版视图共享）。读取详情时按请求路径所属视图注入各自的 `ModeNodeSummary`，使 `relations.rs` 通过路径后缀推导出的本视图前缀在默认视图下闭合到 `/stronghold_protocol/<season_id>/...`，在显式版本视图下闭合到 `/stronghold_protocol/<season_id>/versions/<version_id>/...`。

### 3. `versions/` 数值排序与路径安全校验

- 仅在列举 `/stronghold_protocol/<season_id>/versions` 目录子节点时，复用 `compare_version_keys` 按数值版本升序排列（确保 `V3_1`、`V3_1_1`、`V3_2`、`V3_10` 顺序正确），随后再经 VFS 核心层统一分页；其余目录继续保持既有字典序。
- 赛季 ID、版本 ID 与条目 ID 统一执行 `valid_segment` 路径安全校验，拒绝空段、`.`、`..`、路径分隔符与 ASCII 控制字符，同时不无依据地拒绝历史上合法的非标准版本键。

### 4. 默认搜索去重与显式前缀版本检索

- `MountedMode` trait 新增带默认实现的前缀感知记录接口 `search_records_for(&self, segments: &[&str]) -> &[ModeSearchRecord]`（默认委托 `search_records()`），集成战略等单视图 Provider 无需新增任何字段。
- 卫戍协议 Provider 在正则匹配与 `max_results` 截断之前按规范化前缀选择可见记录集：
  - `path_prefix` 为空、`/`、`/stronghold_protocol`、`/stronghold_protocol/<season_id>` 或默认分类/条目路径时，仅检索默认视图（零重复）。
  - `path_prefix` 落入 `/stronghold_protocol/<season_id>/versions` 或其下子路径（如 `.../versions/V3_1`、`.../versions/V3_1/stages`）时，检索对应显式版本视图（含最新版，支持跨版本对比）。
- 显式版本条目的 `topic` 与 `subtitle` 均携带版本 ID（例如 `卫戍协议:规程 (act3autochess · V3_1)`），在 `content`、`structured`、`both` 三种输出通道中均保持版本身份清晰可辨；默认视图保持原 `topic` 与 `subtitle` 不变，且 `search.rs` 的 `total` 字段语义保持不变。

### 5. 可发现性、文档同步与故障隔离

- `versions/` 目录的 `subtitle` 明确标明版本总数、默认版本 ID 以及跨版本搜索指引（例如 `共 2 个版本，默认 V3_1_1。将本目录路径作为 search 的 path_prefix 可跨版本搜索。`）；各版本子目录在 `versionInfoDict` 元数据键、`versionId` 与 `activityId` 三者一致时展示赛季名与时间戳，错配元数据一律忽略。
- 同步更新 `src/tools/schemas/list_modes.tool.json`、`src/tools/schemas/search.tool.json` 与 [docs/user/tools-guide.md](../../user/tools-guide.md)，保持工具数量（26 个，禁用图片时 25 个）与 SQLite Schema（`user_version=1`）不变。
- 损坏版本或无效 ID 继续遵循 [ADR-0024](ADR-0024-gamemode-vfs-architecture.md) 的双层故障隔离语义：根目录浏览与全局搜索保留健康 Provider 并暴露告警，直接访问损坏 Provider 返回显式错误。

## 后果

### 正面

- **零破坏兼容 3.3.0**：既有默认路径、默认搜索结果与输出通道结构完全保持兼容。
- **跨代路径稳定**：单版本赛季即提供 `versions/<version_id>`，避免版本增减导致已公开显式路径消失。
- **检索信噪比与跨版本对比兼得**：默认搜索无重复命中，显式前缀可一次性跨版本检索或精确锁定单一历史版本。
- **控制内存增量与实现复杂度**：无需复制最新版条目载荷或引入通用符号链接，保持各版本关系严格隔离。

### 负面与代价

- 最新版本条目在默认视图与显式版本视图下各维护一条轻量化检索索引记录（用于区分默认 `topic` 与带版本 ID 的 `topic`），在版本化赛季上引入少量额外搜索索引内存。
- Agent 需要依据 `list_modes`、`search` 的工具说明及 `versions/` 目录副标题感知跨版本搜索入口，因此须同步维护工具声明测试与用户文档。

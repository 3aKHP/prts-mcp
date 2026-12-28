# ADR-0029：卫戍协议历史赛季归档的跨仓数据契约与消费规则

- 状态：Accepted
- 决策日期：2026-12-28
- 关联：[ADR-0002](ADR-0002-lts-akdp-projection.md)、[ADR-0024](ADR-0024-gamemode-vfs-architecture.md)、[ADR-0027](ADR-0027-stronghold-multiversion-vfs.md)、[ADR-0028](ADR-0028-bundled-archive-data-storage.md)

## 背景与问题

[ADR-0024](ADR-0024-gamemode-vfs-architecture.md) 与 [ADR-0027](ADR-0027-stronghold-multiversion-vfs.md) 确立了卫戍协议（Stronghold Protocol）的 VFS 挂载树与同快照多版本双视图契约。然而上游客户端在游戏版本迭代中会从 `activity_table.json` 移除已结束的历史赛季（例如第一期 `act1autochess`、第二期 `act2autochess` 在新版数据包中均已被移除，仅余第三期 `act3autochess`），未来亦可能从活动中的 `AUTOCHESS` 赛季内撤下早期版本（如仅保留较新版本而移除 `V3_1`）。

将已退役的历史赛季与历史版本持续保留并带入后续数据包，同时满足消费端零破坏升级，需要裁决五个跨仓问题：

1. **存储落点与既有生态兼容**：归档文件必须同时进入 `zh_CN-excel.zip`、`zh_CN.zip` 与 SQLite 数据库，且不能破坏原始 `activity_table.json` 语义、不能抬升 SQLite Schema 版本（保持 `user_version=1`），也不能触发 `lts/2.8`、`lts/1.7` 或两个兼容投影仓（`ArknightsGameData`、`ArknightsStoryJson`，见 [ADR-0002](ADR-0002-lts-akdp-projection.md)）的门禁报错或发布说明污染。
2. **赛季形态辨识与元数据隔离**：早期历史快照（如 `datarev-26-10-08-04-51-28-56071834-r2`）中，`act1autochess` 与 `act2autochess` 属于无版本层的 `AUTOCHESS_SEASON`，但其 `autoChessData.versionInfoDict` 包含四个 `versionId` 为 `null` 的元数据键（`V1_1`、`V1_2`、`V2_1`、`V2_2`）。归档契约必须显式区分无版本赛季与版本化赛季，严禁从这些元数据键虚构版本，并防止跨版本元数据（`bandDataDict`、`bossInfoDict`、`versionInfoDict`）相互覆盖或拼接。
3. **生产端增量累积与故障防护**：上游数据包在某次提取中可能缺失或损坏 `activity_table.json`。生产端必须严格区分“正常退役”与“表缺失/损坏”，任何异常均须 fail-closed 阻断发布，同时禁止新提取物覆盖归档保留路径。
4. **消费端冲突优先级与局部版本撤下**：当归档与活表 `activity_table.json` 同时存在时，需要明确同赛季冲突、单版本撤下、旧季复活及无归档旧数据包的行为，避免字段级合并或跨版本拼补。
5. **非卫戍通用表的外链边界**：历史赛季引用的干员、关卡与敌人条目存在于通用表（`character_table`、`stage_table`、`enemy_handbook_table`）中；需要明确这些通用表是否随赛季重复归档，以及目标缺失时的退化契约。

## 备选方案

1. **直接回填或改写 `activity_table.json`**
   - 否决：篡改上游原始数据表会破坏原表 SHA-256 可验证性、影响既有 `release_notes` 差异统计与下游投影仓对原表语义的假设，也无法为归档版本保留独立的来源元数据与 `autoChessData` 作用域。
2. **新增独立 ZIP 资产或提升 SQLite Schema 至 `user_version=2`**
   - 否决：需要同步改动同步清单契约（`prts-mcp-data/v1`）、`data_compiler` 与全线客户端同步器，违反 3.3.x 零配置、零数据卷迁移的补丁兼容承诺。
3. **采用无类型字典猜测历史赛季形态，或在归档中重复拷贝 `character_table` / `stage_table` / `enemy_handbook_table`**
   - 否决：无类型字典容易混淆 `AUTOCHESS_SEASON` 与单版本 `AUTOCHESS`；重复打包通用表会成倍膨胀数据包体积并制造多套权威源，违背可调用目标须按当前快照实时核验的原则。
4. **消费端在活表与归档同季冲突时实行“整季互斥、忽略归档内已撤下旧版本”**
   - 否决：若上游仅从在营 `AUTOCHESS` 赛季撤下单个旧版本（如撤下 `V3_1` 而保留 `V3_2`），整季互斥会导致生产端已归档的 `V3_1` 无法被消费端访问；为每个归档版本独立封装 `autoChessData` 后，可在绝不跨版本拼接的前提下安全补齐活表缺失的版本。

## 决定

### 1. 保留路径与打包契约

- 归档文件固定位于 `zh_CN/gamedata/excel/_akdp/stronghold_protocol.json`（保留前缀 `zh_CN/gamedata/excel/_akdp/`）。
- 原始 `activity_table.json` 保持完全原样，SQLite Schema 维持 `user_version=1`，无需升级或改动 `data_compiler`：
  - `zh_CN-excel.zip` 与 `zh_CN.zip` 自动收录 `zh_CN/gamedata/excel/_akdp/stronghold_protocol.json`；
  - SQLite `data_compiler` 自动将其编入 `sources` 表的 `original`（`zh_CN/gamedata/excel/_akdp/stronghold_protocol.json`）与 `excel`（`_akdp/stronghold_protocol.json`）命名空间并共享同一 `source_blobs` 去重行；
  - 消费端通过既有的 `read_mode_table(view, "_akdp/stronghold_protocol.json")` 在 JSON 解压目录、内置只读 ZIP（[ADR-0028](ADR-0028-bundled-archive-data-storage.md)）与 SQLite 三种后端下统一读取；
  - 生产端在 `normalize` 与 `merge` 阶段均禁止新提取物写入或覆盖 `gamedata/excel/_akdp/`，并在打包阶段强制校验候选目录、`zh_CN-excel.zip`、`zh_CN.zip` 与 `zh_CN.sqlite` 四处归档文件 SHA-256 逐字节一致。

### 2. 数据结构（`prts-mcp-stronghold-archive/v1`）

归档采用确定性 JSON（键按字典序排序、UTF-8 无转义中文），顶层声明 `schemaVersion: "prts-mcp-stronghold-archive/v1"` 与 `seasons` 映射。每个赛季显式标注 `kind` 标签：

- **`kind: "AUTOCHESS_SEASON"`（无版本赛季，如 `act1autochess`、`act2autochess`）**：
  - 携带 `source`（`releaseTag`、`versionId`、`publicationRevision`、`activityTableSha256`、`firstCaptured`、`lastVerified`）、`basicInfo`（对应 `basicInfo[season_id]` 完整对象）、`autoChessData`（仅包含该赛季引用的 `bandDataDict`、`bossInfoDict`，且 `versionInfoDict` 为空对象 `{}`）以及完整的 `season` 载荷。
  - 严禁从历史快照的 `versionInfoDict`（其 `versionId` 为 `null`）虚构版本目录。
- **`kind: "AUTOCHESS"`（版本化赛季，如未来退役或局部撤下版本的 `act3autochess`）**：
  - 携带赛季级 `basicInfo` 与非空 `versions` 映射；每个 `<version_id>` 独立携带自身的 `source`、`autoChessData`（仅包含该版本匹配的 `versionInfoDict[version_id]` 及该版本引用的 `bandDataDict`、`bossInfoDict`）以及完整 `payload`。
- 测试活动 `act1vautochess`（`AUTOCHESS_VERIFY1`）在生产端、校验门禁与消费端一律排除或拒绝。
- 不归档 `stage_table`、`enemy_handbook_table` 与 `character_table`。

### 3. 生产端增量累积与发布门禁（AKDP）

- **初始种子**：以校验通过的历史快照（`datarev-26-10-08-04-51-28-56071834-r2`）作为 `act1autochess` 与 `act2autochess` 的初始可信种子。
- **四类演化规则**：
  1. **整季退役**：`baseline` 活表存在而新提取活表缺失的正式赛季，连同其来源身份与元数据写入归档；
  2. **单版本撤下**：`baseline` 与新活表均存在同一 `AUTOCHESS` 赛季、仅部分 `version_id` 消失时，仅将消失的 `version_id` 及其独立 `autoChessData` 归档并与既有归档版本取并集；
  3. **表缺失或损坏**：新提取缺失 `activity_table.json`、JSON 解析失败、`basicInfo`/`activity`/`autoChessData` 缺失或为空，或已有 `baseline` 归档损坏时，立即 fail-closed 阻断构建与发布；
  4. **旧季/旧版本复活**：归档中的赛季或版本若重新出现在新活表中，则从归档中剪除已复活项（保持活表与归档严格不相交）并回收未引用元数据；未变更的既有归档条目保持 `source` 原样不变以避免无意义字节抖动。
- **单调性校验**：校验门禁验证 `(live ∪ archived)` 相对 `baseline` 不丢失任何正式赛季或已归档版本，且活表与归档严格不相交。

### 4. 消费端合并优先级与故障隔离（PRTS-MCP）

- **向后兼容**：旧数据包不含 `_akdp/stronghold_protocol.json` 时，行为与 3.3.1 完全一致。
- **独立元数据作用域**：每个活表或归档赛季/版本严格使用自身的 `autoChessData`（`versionInfoDict`、`bandDataDict`、`bossInfoDict`）执行 `Season::mount()`，杜绝跨版本元数据污染；赛季级名称（`basicInfo`）在赛季仍存在于活表时统一以活表为准，仅对纯归档赛季使用归档 `basicInfo`（各显式版本自身仍可经由独立的 `versionInfoDict` 保留所属版本的 `seasonName` 与时间戳）。
- **确定性优先级**：
  1. 活表 `AUTOCHESS_SEASON` 存在同 `season_id` 时，活表整季胜出，忽略同 ID 归档；
  2. 活表 `AUTOCHESS` 存在非空版本映射时，活表版本始终胜出；仅当归档同 `season_id` 亦为 `kind: "AUTOCHESS"` 时，补充挂载活表中不存在的归档 `version_id`（沿用活表赛季级 `basicInfo`，但每个归档版本严格使用其独立的 `autoChessData`；默认视图继续按全量可用版本的最高语义版本判定，遵循 [ADR-0027](ADR-0027-stronghold-multiversion-vfs.md)）；若归档 `kind` 不同则忽略归档；
  3. 活表缺失的 `season_id` 直接按归档原始形态与归档 `basicInfo` 挂载（`AUTOCHESS_SEASON` 不生成 `versions/`，`AUTOCHESS` 生成默认视图与 `versions/<version_id>`）；
  4. 即使活表当前不包含任何正式卫戍赛季，只要归档非空仍正常挂载。
- **可调用目标与检索契约**：延续 [ADR-0027](ADR-0027-stronghold-multiversion-vfs.md) 的默认搜索去重、`versions/` 显式前缀搜索与同名关卡权重区分（60/50）；所有指向干员、关卡与敌人的可调用 `target` 继续按当前快照通用表实时校验，目标缺失时展示名回退至原 ID 且不生成无效跳转。
- **损坏隔离**：归档文件存在但 JSON 损坏、schema 版本不识别、来源元字段类型或值非法、含非法路径段（包括被活表覆盖的归档载荷内的全部 VFS 条目 ID）、`AUTOCHESS` 版本映射为空或含 `act1vautochess` 时，`StrongholdProtocol::load()` 在冲突裁决前即返回显式错误，由 [ADR-0024](ADR-0024-gamemode-vfs-architecture.md) 的两级隔离保障 `/integrated_strategies` 正常可用并在根目录浏览/全局搜索中暴露告警。

## 后果

### 正面

- **零迁移恢复历史赛季**：用户无需更改配置、重建数据卷或升级 SQLite Schema，即可在同一快照中完整浏览第一期、第二期与第三期及后续历史卫戍协议内容。
- **跨代兼容全链安全**：`data_compiler`、`v3.3.1`、`lts/2.8`、`lts/1.7` 及兼容投影仓均无需修改即可兼容新增的 `_akdp/stronghold_protocol.json`。
- **单版本撤下无缝衔接**：即使上游未来从在营多版本赛季中撤下早期版本，该版本仍保留其原始 `autoChessData` 与显式路径，无跨版本拼接风险。

### 负面与代价

- 随着历史赛季累积，`zh_CN-excel.zip`、`zh_CN.zip` 与 `zh_CN.sqlite` 体积将线性增加（当前第一、二期合并归档压缩前约 1.4 MB、压缩后约 150 KB），属可控增量。
- 若上游未来从通用表（`character_table` / `stage_table` / `enemy_handbook_table`）彻底删除某个早期历史实体，归档赛季中对应条目将保留原始 ID 且省略可调用工具目标。

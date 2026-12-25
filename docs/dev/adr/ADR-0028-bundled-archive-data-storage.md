# ADR-0028：内置只读备用数据的未解压归档存储契约（`prts-mcp-bundle/v2`）

- 状态：Accepted
- 决策日期：2026-12-25
- 关联：[Issue #391](https://github.com/3aKHP/prts-mcp/issues/391)、[ADR-0001](ADR-0001-sqlite-data-backend.md)、[ADR-0018](ADR-0018-sqlite-default-with-json-fallback.md)

## 背景与问题

[ADR-0018](ADR-0018-sqlite-default-with-json-fallback.md) 确定 3.2 起普通默认后端切换为 SQLite，同时发行包（npm 的 `@3akhp/prts-mcp-data`、五平台原生候选归档与双架构 Docker 镜像）继续内置只读 JSON 备用数据，以保障首次启动、离线启动与显式 `PRTS_DATA_BACKEND=json` 的开箱可用性。

在 `prts-mcp-bundle/v1` 布局中，`examples/package_data.rs` 虽保留了 `storyjson/zh_CN.zip` 的未解压单文件形态，却对 `zh_CN-excel.zip`（10.47 MB）和 `zh_CN-levels.zip`（14.25 MB）执行了构建期全量解压。基于锁定快照 `datarev-26-10-08-04-51-28-56071834-r2`（2026-12-25 实测）：

- `gamedata/` 展开为 59 个文件（104.32 MB，膨胀 10.0 倍），`gamedata-levels/` 展开为 3,946 个关卡波次 JSON 文件（381.43 MB，膨胀 26.8 倍），叠加 `storyjson/zh_CN.zip`（35.86 MB）、`manifest.json`、`BUNDLE.json` 与 4,008 行 `SHA256SUMS` 后，备用数据目录包含 **4,009 个文件**，解压总体积达 **522.25 MB**；
- `@3akhp/prts-mcp-data` 包含 **4,011 个文件**、解压体积 `522.3 MB`、`.tgz` 体积 `58.80 MB`，在五平台构建、Docker 镜像层（`/app/data` 占 `522.3 MB` 与 4,009 个 inode）以及终端用户和 CI 的 `npm install` / `npx` / `npm ci` 中引发严重的大量小文件元数据 I/O 与磁盘写入放大（尤其在 macOS APFS 与 Windows Defender 实时扫描环境下）。

需要重新选定发行包内置只读备用数据的物理存储形态，同时满足四项硬约束：只读安装目录不可变（POSIX `0555`/`0444` 及 Docker `--read-only` 零写入）、五平台独立打包的字节确定性（`tools/release/collect.mjs` 要求 `@3akhp/prts-mcp-data` 整包 SHA-256 一致）、默认 SQLite 回退与显式 `PRTS_DATA_BACKEND=json` 语义零退化，以及不恶化压缩后发行体积。

## 备选方案

以下实测数据均基于同一锁定快照 `datarev-26-10-08-04-51-28-56071834-r2` 于 2026-12-25 在 Linux `x64` 主机测得：

| 维度 | 既有 `bundle/v1`（解压 `excel`/`levels`） | B1a：内置未压缩 `zh_CN.sqlite` | B1b：内置压缩 `.sqlite.zst` / `.gz` | B2：内置三份原始未解压 ZIP（采纳） | B3：合并/分片裸 JSON |
| --- | --- | --- | --- | --- | --- |
| `@3akhp/prts-mcp-data` 文件数 | 4,011（`data/` 4,009） | 6（`data/` 4） | 6（`data/` 4） | **8（`data/` 6）** | ~8–70 |
| 解压体积（unpackedSize） | 522.25 MB | 301.37 MB（新版快照已达 331.4 MB） | 91.3–111.1 MB（运行期须额外解压 301+ MB） | **60.64 MB（-88.39%）** | ~521.6 MB |
| `.tgz` 压缩包体积 | 58.80 MB | 109.64 MB（新版达 134.8 MB，+86%~+129%） | 91.3–111.1 MB | **58.51 MB（-0.5%）** | ~56.5–58.5 MB |
| 五平台字节确定性 | 通过 | 本地编译高风险（跨架构 SIMD DEFLATE 与 SQLite 编译产物差异） | 同左（叠加压缩器差异） | **100% 天然确定**（原样拷贝已锁定 SHA-256 的 ZIP） | 须自研确定性打包格式 |
| 只读安装目录不可变（`0555`） | 通过 | 通过 | **不通过**（只读环境无处落盘解压） | **通过**（纯 `O_RDONLY` 读取，零副文件） | 通过 |
| `PRTS_DATA_BACKEND=json` 兼容 | 完全兼容 | **破坏**离线/空卷 JSON 兜底 | **破坏** | **完全兼容** | 兼容，但增加第三套长期维护格式 |

- **方案 B1a（内置未压缩 `zh_CN.sqlite`）与 B1b（内置压缩 `.sqlite.zst/.gz`）**：否决。`prts-mcp-sqlite/v1` 为运行时低内存和毫秒级查询保留了三层冗余结构（已 DEFLATE 压缩的 `source_blobs` 51.22 MB、未压缩实体与名称表 49.89 MB，以及剧情与搜索派生索引 ~70.4 MB），导致外层 gzip 对高熵段无法二次压缩，发行包体积由 `58.8 MB` 暴涨至 `109.6–134.8 MB`，直接违背 [ADR-0018](ADR-0018-sqlite-default-with-json-fallback.md) 的压缩体积底线；同时会破坏 `PRTS_DATA_BACKEND=json` 与离线空卷 `GAMEDATA_PATH` 的回退路径及只读容器 `available_backend === "json"` 契约。B1b 还额外违背 `--read-only` 不可变约束（无法在只读目录解压 301+ MB 数据库，若解压到内存则破坏 [ADR-0001](ADR-0001-sqlite-data-backend.md) 内存目标）。
- **方案 B3（合并或分片裸 JSON）**：否决。不压缩无法消除 522 MB 的解压磁盘写入与 Docker 镜像层占用；若再叠加逐条目偏移索引与压缩，实质上是在重新发明标准 ZIP 容器，却增加了第三套格式与校验器的长期维护成本。
- **方案 B2（内置三份原始未解压 ZIP + `DirectoryStore` 共享只读 ZIP 后端）**：采纳。静态调用审计确认全部 26 个工具与领域模块对游戏表和关卡的读取 100% 收敛于 `DataView::excel_store()` 与 `DataView::levels_store()` 返回的 `DirectoryStore`，零代码直接对 `excel_root`/`levels_root` 执行 `std::fs` 读取；与早已采用单文件 ZIP 形态的 `storyjson/zh_CN.zip` 保持完全对称。

## 决定

1. **升级备用数据打包契约至 `prts-mcp-bundle/v2`（`layout: "archives"`）**：
   - `examples/package_data.rs` 继续在构建期执行完整的资产 SHA-256、`manifest.json`、必需成员及全部 6,360 个 JSON 条目与 ZIP CRC32 流式校验；
   - 不再在构建期解压 `zh_CN-excel.zip` 与 `zh_CN-levels.zip`，改为原样拷贝至 `gamedata/zh_CN-excel.zip`、`gamedata-levels/zh_CN-levels.zip`，与 `storyjson/zh_CN.zip` 并列；
   - `BUNDLE.json` 升级 `schema` 为 `"prts-mcp-bundle/v2"` 并新增 `"layout": "archives"`，保留 `productVersion`、`repo`、`releaseTag`、`sourceVersion`、`assets` 与 `validatedJsonEntries` 字段；
   - `SHA256SUMS` 覆盖 `BUNDLE.json`、`manifest.json` 与三份 `.zip`，共 5 行；`tools/npm/prepare-data.mjs`、`tools/npm/pack.mjs`、`tools/release/common.mjs`（`verifyBundle`）与 `tools/docker/build.mjs` 同步校验 `prts-mcp-bundle/v2` 与 `layout: "archives"`。
2. **`DirectoryStore` 扩展共享只读 ZIP 后端并在 `DataView` 代际缓存**：
   - 新增 `ZipDirectoryBackend`（纯 `std::fs::File::open` 只读打开，零临时文件、零锁文件、无 `unsafe`）：打开时一次性解析中央目录构建不可变 `HashMap<String, usize>` 索引，实现无锁 O(1) 的 `exists()` / `has_all()` 查询；读取条目时仅在解压单条目字节期间持有归档互斥锁，UTF-8 转换与 JSON / 投影 / 冻结反序列化均在锁外并发执行；
   - `DirectoryStore` 增加只读 `Zip` 后端（支持按前缀映射 `zh_CN/gamedata/excel/`、`zh_CN/gamedata/levels/` 及空/自定义前缀），完整覆盖 `exists`、`read_json`、`read_json_as`、`read_json_projected` 与 `read_json_frozen` 五个接口；
   - `DataView` 在代际生命周期内持有 `Arc<ZipDirectoryBackend>`，每次工具调用通过 `excel_store()` / `levels_store()` 仅克隆 `Arc`，严禁重复打开或重扫 3,946 条目的中央目录；
   - `BundleRoots` 与 `app::json::resolve_view` 优先识别内置 ZIP 形态，同时 100% 向后兼容旧的解压目录布局（包括既有测试夹具与用户目录），并严格保持“完整用户目录优先于内置备用数据”与“拒绝伪装为 ZIP 的 SQLite 文件”的既有规则。
3. **管理 CLI 与校验闭环**：
   - `prtsctl data status` 在只读内置归档场景下继续报告 `available_backend: "json"`，`json_paths.{excel,levels,story}` 指向实际生效的 `.zip` 或目录路径；
   - `prtsctl data verify` 在检测到 `excel` 或 `levels` 为 `.zip` 文件时走 `storage::inspection::json_archive`，执行必需条目检查、全量流式 JSON + CRC32 校验与 TOCTOU 文件身份复核，不产生任何写入。

## 后果

正面：

- `@3akhp/prts-mcp-data` 文件数由 **4,011 降至 8**（`data/` 目录 6 个文件），解压体积由 **522.25 MB 降至 60.64 MB（-88.39%）**，`.tgz` 体积基本持平（约 `58.5 MB`）；
- 五平台原生归档解压体积各减少约 `461.6 MB`，双架构 Docker 镜像 `/app/data` 层由 `522.3 MB` 降至 `60.6 MB`，并彻底消除 macOS APFS、Windows Defender 与 CI 重复安装中的数千小文件元数据瓶颈；
- 数据准备无需写盘解压 4,005 个文件或重读 485 MB 散落 JSON 计算摘要，`SHA256SUMS` 由 4,008 行缩减为 5 行，五平台构建产出保持 100% 字节确定性；
- 外部 MCP 工具契约、环境变量语义、用户数据卷布局及 `PRTS_DATA_BACKEND=json` 兼容行为零破坏。

负面与代价：

- 运行时在无已验收 SQLite 的冷回退期读取未缓存的关卡 JSON 时，需按需 DEFLATE 解压对应单个 ZIP 条目（相比已解压散落文件增加亚毫秒级 CPU 解压开销，但避免了 4,005 个文件的冷文件系统元数据寻道，且高频核心表与敌人出没汇总均在 `DataView.datasets` 内按代际缓存）；
- `prts-mcp-bundle/v2` 的打包校验工具链与旧版 `v1` 校验脚本不互相兼容，发行流水线内所有校验入口已同步升级至 `v2`（运行时 Rust 二进制则同时兼容 `v2` ZIP 与旧解压目录）。

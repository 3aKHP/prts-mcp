# 运行时环境变量完整参考

本文面向服务端管理员与高级用户，列出 PRTS-MCP 3.x 运行时支持的全部环境变量、默认值与解析规则。

- 容器、systemd 与 npm 服务部署示例见[服务端部署与容器运维指南](deployment.md)。
- 数据同步、离线挂载与立绘存储规划见[数据同步、离线包与立绘存储管理](data-and-sync.md)。
- TOML 配置文件格式与配置来源解释见[管理 CLI](cli.md#32-配置文件结构与编写规范)；原有服务器入口仅在显式传入 `--config` 时读取配置文件。
- 1.7 / 2.8 旧版配置请参阅对应 LTS 分支文档。

### 通用解析规则

- **命令入口一致性**：下表中的所有变量对 `prts-mcp` 主命令、`prtsctl`、`prts-mcp-ts*` 兼容命令，以及 Docker / `3.2.2+` PyPI Wheel 入口 `prts-mcp-ghcr` 背后的 Rust 核心统一生效；仅 `PRTS_TRANSPORT` 与 `PORT` 按入口 profile 存在既定兼容差异。
- **TOML 配置协同**：应用级运行参数（含网络代理、Wiki 附加 CA 与本机管理端点）均可写入 TOML `[runtime]` 表，并由环境变量（含代理小写别名）按更高优先级覆盖；`systemd` 部署可直接通过 `--config` 集中加载，避免重复维护业务环境变量。
- **布尔值解析规则**：去除首尾空白并转为小写后，仅 `1`、`true`、`yes`、`on` 视为真（`true`），其余任何非空值均视为假（`false`）；变量未设置时取默认值。（唯一例外：`PRTS_METRICS_ENABLED` 要求严格匹配小写字符串 `true`。）
- **不自动读取 `.env` 文件**：服务端直接读取进程环境变量，不会自动加载工作目录下的 `.env` 文件。请通过 shell、systemd `Environment=`、Docker `-e` / `--env-file` 或 MCP 客户端配置的 `env` 字段传入所需变量（根目录 `.env.example` 可作为模板参考）。

---

## 1. 数据目录与自定义路径

| 变量 | 默认值 | 说明 |
|------|--------|------|
| `PRTS_DATA_BACKEND` | `sqlite` | 选择 `json` 或 `sqlite`（去除首尾空白；空值视为未设置，非法值将导致启动失败）。未显式指定且无自定义 JSON 路径时，服务会在 SQLite 数据库就绪前自动使用 JSON 备用数据，就绪后切换新请求；显式指定 `sqlite` 时不会回落 JSON。后台仅同步当前生效的后端。 |
| `PRTS_VALIDATION_MODE` | `normal` | 选择 `normal` 或 `strict`（去除首尾空白；空值视为未设置，非法值将导致启动失败）。`normal` 模式下，受管 SQLite 数据库重启时会重新比对整文件 SHA-256 并复用已验证的结构记录，自定义只读 DB 则执行快速检查；`strict` 模式下每次进程启动都会重新执行完整的结构与外键校验。新同步产物始终执行完整验收。 |
| `PRTS_DATA_DIR` | 数据根下的 `database/` | SQLite 的可写同步目录（Docker 下默认为 `/data/database`；设置 `GAMEDATA_PATH` 时默认推导为其下的 `database/`）。单独设置不会改变后端选择或关闭同步，空值将被忽略。 |
| `PRTS_DATA_DB` | 未设置 | 指定单个只读预编译 SQLite 文件路径（空值将被忽略）。未设置 `PRTS_DATA_BACKEND` 时自动选择 SQLite 并关闭游戏数据同步，与显式 `PRTS_DATA_BACKEND=json` 冲突；若文件缺失或无效则直接报错，不会回落读取 JSON。 |
| `GAMEDATA_PATH` | 未设置 | JSON 后端的自定义游戏数据目录路径。**只要该环境变量存在（哪怕赋值为空字符串 `GAMEDATA_PATH=`），即会禁用游戏表与关卡战斗数据的后台自动同步。** 若指向含 `zh_CN/gamedata/levels/enemydata/enemy_database.json` 的完整 `ArknightsGameData` 根目录，关卡数据直接从该目录读取；否则使用相邻的 `gamedata-levels` 目录。 |
| `STORYJSON_PATH` | 未设置 | JSON 后端的自定义本地剧情数据压缩包（`zh_CN.zip`）路径。**设为非空值时会禁用剧情后台自动同步**；切勿将其设为空字符串占位。 |
| `XDG_DATA_HOME` | `~/.local/share` | Linux 与 macOS 下的默认数据根目录（仅在变量未设置时回退默认值，请勿设为空字符串）。非 Docker 运行时，`database`、`gamedata`、`gamedata-levels`、`storyjson` 与 `images` 默认存放在 `$XDG_DATA_HOME/prts-mcp/` 下。 |
| `LOCALAPPDATA` | `~/AppData/Local` | Windows 下的默认数据根目录（仅在变量未设置时回退默认值，请勿设为空字符串），数据默认存放在 `%LOCALAPPDATA%\prts-mcp` 下。 |
| `PRTS_MCP_ROOT` | 容器内预设为 `/app` | 用于标识官方 Docker 容器环境，将默认可写数据根目录切换至 `/data`（如 `/data/gamedata`）。**非容器环境下请勿设置此变量。** |
| `PRTS_IMAGE_DIR` | Docker 下为 `/data/images`；本地为数据根下的 `images/` | `LOCAL_IMAGE=true` 时，AKDP 本地立绘资产的同步存储目录。 |

> **后端联动与路径推导注意事项**：
> 1. **SQLite 与 JSON 优先级**：未显式设置 `PRTS_DATA_BACKEND` 时，若设置了非空 `PRTS_DATA_DB` 则选择只读 SQLite；否则若设置了自定义 JSON 路径（`GAMEDATA_PATH` 或非空 `STORYJSON_PATH`）则保持 JSON 后端；均未设置时默认使用可写 SQLite 后端（在首次数据库校验就绪前自动读取只读 JSON 备用数据，但后台仅同步 SQLite）。显式设置 `PRTS_DATA_BACKEND=sqlite` 时不读取或同步 JSON/ZIP，离线环境须预先准备有效数据库。
> 2. **相邻路径推导**：当设置了 `GAMEDATA_PATH` 但未显式设置 `STORYJSON_PATH`、`PRTS_IMAGE_DIR` 或 `PRTS_DATA_DIR` 时，默认剧情与立绘路径会从 `GAMEDATA_PATH` 的父目录相邻推导，而 `PRTS_DATA_DIR` 默认为其下的 `GAMEDATA_PATH/database`。因此，使用自定义 `GAMEDATA_PATH` 时，建议将其他相关路径变量也显式配齐。
> 3. **切勿导出空值占位**：请勿将 `.env.example` 中注释掉的 `GAMEDATA_PATH=`、`STORYJSON_PATH=`、`XDG_DATA_HOME=` 或 `LOCALAPPDATA=` 取消注释后以空值导出——要使用默认路径与自动同步，请直接保持变量**未设置（unset）**。

---

## 2. 数据同步与网络代理

| 变量 | 默认值 | 说明 |
|------|--------|------|
| `PRTS_DATA_SOURCE_REPO` | `3aKHP/arknights-data-pipeline` | 数据与图片自动同步的 GitHub 源仓库，格式为 `owner/repo`。去除首尾空白，空值按默认源处理；非法格式启动失败。仓库身份不区分大小写。自定义源使用独立数据目录，已有显式同步目录须为空或已绑定同一源；详见[自定义数据源](data-and-sync.md#发布签名与自定义-github-数据源)。 |
| `PRTS_DATA_SOURCE_PUBKEY` | 未设置 | 自定义数据源的发布签名公钥，仅配合非默认 `PRTS_DATA_SOURCE_REPO` 使用（支持裸 Minisign 公钥 `RW...`、`minisign-ed25519:RW...` 前缀或标准两行 `.pub` 文本）。默认源始终强制使用内置官方钥匙串验签，为默认源设置非空值会在启动与配置校验阶段直接拒绝；自定义源未设置时维持既有 TLS 与 SHA-256 校验，设置后启用同等级 fail-closed 验签。修改后需重启生效。 |
| `GITHUB_TOKEN` | 空 | GitHub Personal Access Token，用于提升 Release 列表查询限额。每页仅在首次请求 `https://api.github.com` 时发送，重定向、镜像及资产下载均不携带。值须为不含空白的可打印 ASCII 字符串。 |
| `GITHUB_MIRRORS` | 空 | 逗号分隔的 GitHub 下载镜像前缀列表（例如 `https://ghproxy.net`）。直连原地址失败后会按顺序尝试 `<mirror>/<original_url>`（首尾空白与末尾斜杠会自动归一化）。自 `3.3.3` 起仅接受显式带 `://` 权威段、不含内嵌凭据、反斜杠、查询参数或片段的 `https://<域名>[:端口][/<前缀>]` 镜像（不含 IP 字面量与 `localhost`），以及本机回环调试地址（`http://127.0.0.1`、`http://localhost`、`http://[::1]`）；不符合格式或含凭据的条目会被忽略并在 `stderr` 记录仅含序号与固定原因的脱敏告警（不回显输入内容）。 |
| `PRTS_AUTO_SYNC_INTERVAL_SECONDS` | `3600` | 后台轮询检查 GitHub Release 更新的间隔秒数。有效范围为 `60..604800`（1 分钟至 7 天）；设为 `0` 时仅在服务启动时执行一次同步检查，关闭后续周期轮询；超出范围或非法值回退为默认值 `3600`。 |
| `HTTP_PROXY` / `HTTPS_PROXY` | 未设置 | 数据同步与 PRTS Wiki 请求使用的 HTTP(S) 代理（同时支持小写 `http_proxy` / `https_proxy`）。 |
| `ALL_PROXY` / `NO_PROXY` | 未设置 | 通用回退代理与免代理主机列表（同时支持小写形式）。注意：环境变量代理设置不会改变操作系统内核级路由或 TUN 虚拟网卡行为。 |
| `NODE_EXTRA_CA_CERTS` | 未设置 | 指向自定义根证书 PEM 文件的路径；配置后 Wiki HTTP 客户端会尝试加载该证书，以便在企业内网或自定义 CA 环境下访问 Wiki。 |

---

## 3. 立绘工具（`operator_artwork`）

| 变量 | 默认值 | 说明 |
|------|--------|------|
| `IMAGES_ENABLED` | `true` | 立绘工具总开关。设为 `false` 时隐藏 `operator_artwork`（注册工具数从 26 变为 25）。 |
| `LOCAL_IMAGE` | `false` | 数据源模式开关：`false`（默认）按需从 PRTS MediaWiki 实时获取立绘（不预先同步全量包，但调用工具取图时仍会产生网络下载）；`true` 在后台同步 AKDP 全量本地 PNG 资产包（GB 量级，请预留充足磁盘空间）。 |
| `ORIGINAL_IMAGE` | `false` | 设为 `true` 时额外同步未缩放的原图分辨率分片（进一步增加磁盘与流量消耗）；仅在 `LOCAL_IMAGE=true` 时生效。 |
| `PRTS_MAX_IMAGE_BYTES` | `8388608`（8 MiB） | Wiki 图片下载的响应体上限，按 HTTP 解压后的正整数字节数计数（非法值将导致启动失败），仅在 `LOCAL_IMAGE=false` 时生效。同时支持 TOML 同名字段，修改后需重启服务生效；调大该值会相应增加图片缓存与 Base64 响应的内存及传输开销。 |
| `PRTS_IMAGE_CACHE` | `true` | 为 MediaWiki 模式（`LOCAL_IMAGE=false`）开启上限 256 MiB 的内存 LRU 图片缓存。 |

---

## 4. 输出通道与传输协议

| 变量 | 默认值 | 说明 |
|------|--------|------|
| `PRTS_OUTPUT_CHANNEL` | `content` | MCP 工具默认输出通道：`content`（默认，输出 Markdown 文本）、`structured`（输出 `structuredContent`，`content` 保留简短摘要）或 `both`（结构化数据与完整文本）；非法值回退为 `content`。没有结构化结果时仍返回完整文本，各通道均保留图片内容。HTTP 模式下还可通过 `?output_channel=` 查询参数或 `x-prts-output-channel` 请求头覆盖。 |
| `PRTS_TRANSPORT` | 原生/Cargo/npm 主命令与 `prtsctl serve` 为 `http`；Docker 与 `3.2.2+` PyPI Wheel 为 `stdio` | 选择 MCP 传输模式。对 `prts-mcp` 主命令与 `prtsctl serve`，设为 `stdio`（大小写不敏感）切换到 stdio，其余值保持 HTTP；对 Docker 入口（`prts-mcp-ghcr`）与 `3.2.2+` PyPI Wheel（`prts-mcp` / `python -m prts_mcp.server`），设为 `http` 切换到 HTTP，其余值保持 stdio。`prts-mcp-ts` / `prts-mcp-ts-bun` / `prts-mcp-ts-stdio` 三个兼容命令忽略此变量，始终保持各自固定的传输模式。 |
| `HOST` | `0.0.0.0` | HTTP 模式的监听地址。 |
| `PORT` | `3000` | HTTP 模式的监听端口（MCP 端点为 `/mcp`，健康检查为 `/health`；stdio 模式下不解析此变量）。`prts-mcp` 与 `prts-mcp-ts*` 沿用 TypeScript `Number()` 解析语义，Docker 入口 `prts-mcp-ghcr` 沿用 Python `int()` 解析语义。 |

---

## 5. 会话管理与诊断端点

| 变量 | 默认值 | 说明 |
|------|--------|------|
| `SESSION_IDLE_TIMEOUT_MS` | `86400000`（24 小时） | HTTP 有状态会话（legacy 模式）的最大空闲超时毫秒数；设为 `<= 0` 或非法值时禁用空闲会话自动清理（1,024 并发会话的 LRU 容量上限仍生效）。 |
| `PRTS_DEBUG_TOKEN` | 未设置 | 访问 `/debug/cache` 与 `/debug/metrics` 诊断端点的必需 Bearer Token。未设置或请求头令牌不匹配时直接返回 `404 Not Found`（即默认关闭）。请勿将诊断端点暴露至公网，也不要将 Token 写入共享日志或客户端配置。 |
| `PRTS_METRICS_ENABLED` | `false` | 必须设为精确的小写字符串 `true`（且已配置 `PRTS_DEBUG_TOKEN`）才会开启 `/debug/metrics`。返回的 JSON 遵循 Rust 指标结构（批准差异 `D-002`），仅包含聚合计数与内存指标，不记录用户查询参数、响应正文或会话 ID。 |

---

## 6. 本机管理端点（3.2.2+）

| 变量 | 默认值 | 说明 |
| --- | --- | --- |
| `PRTS_CONTROL_ENDPOINT` | 未设置（管理通道关闭） | 显式启用本机管理通道。Unix 使用服务用户独占（`0700`）目录中的绝对 socket 路径；Windows 使用 `\\.\pipe\prts-mcp-<名称>` 本机命名管道。 |
| `PRTS_INSTANCE_NAME` | `main` | 与 CLI 实例映射（`instances.toml`）一致的实例名称，限 1–64 个 ASCII 字母、数字、连字符（`-`）或下划线（`_`）。 |

本机管理端点独立于 MCP 传输模式与 `PRTS_DEBUG_TOKEN`，在 `stdio` 与 HTTP 模式下均可启用。连接权限校验、实例映射配置及在线命令详见[管理 CLI 使用指南](cli.md)。

---

## 附录：开发与测试专用变量

仓库 `tools/` 下的基准测试、契约采集与发行打包脚本所使用的内部环境变量不属于用户运行时配置，详见 [`ENVIRONMENT.md`](../dev/ENVIRONMENT.md) 与 [`NPM-DISTRIBUTION.md`](../dev/NPM-DISTRIBUTION.md)。

# ADR-0031：跨仓数据与图片发布签名与算法敏捷钥匙串

- 状态：Accepted
- 决策日期：2027-01-02
- 关联：[#287](https://github.com/3aKHP/prts-mcp/issues/287)、[arknights-data-pipeline#31](https://github.com/3aKHP/arknights-data-pipeline/issues/31)、[ADR-0004](ADR-0004-emudhra-trust-roots.md)、[ADR-0016](ADR-0016-self-hosted-object-storage-data-source.md)、[ADR-0017](ADR-0017-custom-github-data-source.md)、[ADR-0025](ADR-0025-issue-seal-encrypted-diagnostics.md)、`contracts/trusted-keys.json`（待随实现 PR 落地）

## 背景与问题

PRTS-MCP 的游戏数据（JSON/ZIP 与 SQLite）和本地立绘同步均依赖上游 `3aKHP/arknights-data-pipeline`（AKDP）发布的 GitHub Release 资产。在既有机制下，客户端通过 TLS 下载 `manifest.json` 或 `index.json`，再依据清单中的 SHA-256 与字节长度校验大载荷文件。该设计仅能防御传输层偶发损坏，存在四类结构性缺口：

1. **清单与载荷同通道传输**：当流量经由第三方加速镜像（`GITHUB_MIRRORS`）、HTTP/TLS 代理或存在信任链异常的 CA（例如 [ADR-0004](ADR-0004-emudhra-trust-roots.md) 记录的根证书事件）时，攻击者可同时替换 `manifest.json` / `index.json` 与对应的载荷资产，绕过既有 SHA-256 校验。
2. **遗留的 404 放行后门**：既有 `src/sync/release.rs` 为兼容极早期无清单发布，允许非 `datarev-*` Release 在请求 `manifest.json` 收到直接 HTTP `404` 时跳过清单校验继续下载 ZIP；在不可信镜像或中间人场景下，这构成可被主动利用的降级绕过面。
3. **未来算法演进与多源并存**：[ADR-0025](ADR-0025-issue-seal-encrypted-diagnostics.md) 已在 `issue-seal` 诊断块引入后量子混合加密，但跨平台轻量的后量子代码/发布签名工具链与 Rust 原生验证生态仍在成熟过程中；签名契约必须在当前稳定可用的同时，避免将文件名或消费端架构锁死在单一古典算法上。
4. **自定义数据源与默认源信任边界不同**：[ADR-0017](ADR-0017-custom-github-data-source.md) 引入了 `PRTS_DATA_SOURCE_REPO` 自定义仓库并预留了 `PRTS_DATA_SOURCE_PUBKEY`。自定义源由部署者自行运营或显式信任，不能因默认源启用强制验签而破坏现有自定义源的零额外密钥可用性。

## 备选方案

1. **维持既有“TLS + 清单 SHA-256”不做发布签名**
   - 否决：无法抵御恶意镜像、代理或中间人对清单与载荷的同步篡改，也无法兑现 [ADR-0017](ADR-0017-custom-github-data-source.md) 与公开路线图对发布签名的安全承诺。
2. **采用与具体算法绑定的签名后缀（如 `.minisig`），或在首期直接强制采用后量子签名算法**
   - 否决：将算法名称写进公开 Release 资产后缀会在未来过渡到后量子签名时破坏既有下载契约与历史一致性；而当前阶段主流离线发布签名工具链对后量子标准算法（如 SLH-DSA / ML-DSA）的跨平台原生支持尚未普及，强推实验性签名格式会抬高维护与独立核验成本。
3. **采用依赖在线透明日志的签名方案（如 Sigstore / Cosign Rekor）或为签名设置硬过期 TTL**
   - 否决：在线日志验证会引入外部第三方服务可用性依赖，违背 PRTS-MCP 轻量、可离线运行的边界；签名硬过期 TTL 会导致离线部署、固定快照挂载或长时间未联网更新的实例在重启或校验时意外自锁。
4. **仅使用单把 CI 在线密钥，或全部改由维护者手工冷签**
   - 否决：单把在线密钥一旦在 CI 环境失陷，缺少独立于同一泄露面的可信根来发布修复与推进密钥轮换；纯人工冷签则无法支撑 AKDP 的日常自动化数据产出。
5. **对所有源一刀切强制配置公钥，或为默认源提供跳过验签的环境变量开关**
   - 否决：强制所有自定义源配置公钥会破坏 [ADR-0017](ADR-0017-custom-github-data-source.md) 下既有自建源部署的兼容性；为默认源提供关闭验签的开关则会削弱安全基线并扩大误配风险。

## 决定

### 1. 中性签名资产命名

所有经签名的清单与索引资产统一采用算法中性的 detached 签名后缀 `<asset>.sig`，即：

- 数据发布（`data-*`、`datarev-*`）：`manifest.json.sig`
- 图片发布（`images-*` 及后续新通道索引）：`index.json.sig`

不在资产文件名中绑定具体签名算法后缀，确保未来后量子（PQ）安全签名算法生态成熟时（例如 Minisign 2.x 的 SLH-DSA / ML-DSA 或混合签名），可在保持公开资产命名契约稳定的前提下完成平滑演进。

### 2. 首期签名算法、格式与绑定语义

- **算法与封装**：首期采用标准 Minisign 预哈希格式（`ED`，即 BLAKE2b-512 预哈希配合 Ed25519 签名），detached 签名直接覆盖 `manifest.json` 或 `index.json` 的原始字节，不引入额外自定义 canonicalization。
- **独立工具链兼容**：签名产物与原生 `minisign` 工具链完全兼容，任何用户或审计方均可通过 `minisign -V -x <file>.sig -m <file> -P <pubkey>` 对单次发布做离线独立核验。
- **上下文防平移绑定**：`trusted comment` 必须绑定发布标签与目标文件名，格式为 `tag=<release_tag>\tfile=<asset_name>`。消费端验签通过后必须逐项核对 `tag` 与 `file` 是否匹配当前请求的 Release 与资产名，阻断将其他 Release 或其他文件的合法签名平移复用的攻击。
- **无硬过期 TTL**：签名本身不嵌入硬过期时间；防回放与防降级由同步层既有的单调版本检查与防降级机制保障，避免离线环境或历史快照归档部署因时间推移而自锁。

### 3. 算法敏捷钥匙串（`contracts/trusted-keys.json`）

在仓内新增单源公钥契约文件 `contracts/trusted-keys.json`（随实现 PR 落地），并纳入 `Cargo.toml` 的 `include` 白名单，确保源码包、`crates.io`、五平台原生归档、npm、PyPI 与 Docker 镜像均内嵌同一份可信钥匙串：

- 顶层声明 `schemaVersion: "prts-mcp-trusted-keys/v1"`。
- 每条密钥记录显式声明以下字段：
  - `keyId`：密钥唯一标识（十六进制 Key ID）；
  - `algorithm`：显式算法标识（首期为 `"minisign-ed25519"`）；
  - `publicKey`：对应的编码公钥；
  - `role`：密钥角色，取值为 `ci-auto` 或 `maintainer-cold`；
  - `status`：密钥生命周期状态，取值为 `active` 或 `revoked`。
- **强绑定分派与防降级**：消费端依据签名信封格式分派对应验证器，并强制要求验证器算法与钥匙串中对应 `keyId` 记录的 `algorithm` 精确一致；严禁跨算法降级或算法混淆，遇到未知 `keyId` 或 `status: "revoked"` 的密钥一律 fail-closed 拒绝。

### 4. 双钥托管与诚实威胁边界

官方钥匙串同时钉扎两把角色分离的公钥：

| 标签 | `keyId` | `role` | 职责 |
| --- | --- | --- | --- |
| `ci-auto-1` | `7C905642A49B87FC` | `ci-auto` | AKDP 自动化流水线在线签名常规数据与图片发布 |
| `maintainer-cold-1` | `877ADD77570E638F` | `maintainer-cold` | 维护者离线冷备，用于手工修复发布及 `ci-auto-1` 失陷或轮换时的应急签名与吊销过渡 |

威胁模型遵循诚实披露原则：

- **防护目标**：防范第三方镜像（`GITHUB_MIRRORS`）、HTTP/TLS 代理、受污染 CA 或外部网络路径对 Release 资产的篡改、替换与伪造 404 降级，将上述攻击全部降级为 fail-closed 拒绝（保留本地已激活代际或进入离线回退，不污染磁盘状态）。
- **明确不防护范围**：不防范签名私钥本身泄露或生产者构建/发布环境被完全控制的情形；发布签名证明“该字节序列由持有对应私钥的发布主体签发且未被传输路径篡改”，不对上游游戏数据自身的业务语义正确性作背书。

### 5. 单一咽喉点与源范围矩阵

- **单一验签咽喉点**：验签逻辑统一收口在 `src/sync/` 中“获取 `manifest.json` / `index.json` 原始字节之后、下载或解压大载荷之前”的共享路径，不放入只读启动与本地数据接纳模块 `admission.rs`。进程重启读取磁盘上已激活的本地代际时不触发网络重验，保证离线与冷启动性能不受影响。
- **源范围与失败语义**：

| 数据源形态 | 验签策略 | 未配置公钥时的行为 |
| --- | --- | --- |
| 默认源（`3aKHP/arknights-data-pipeline`，含任意代理与 `GITHUB_MIRRORS`） | 强制使用内嵌官方钥匙串验签，fail-closed，不可配置降级或跳过 | 不适用（内置双钥始终生效） |
| 自定义源（`PRTS_DATA_SOURCE_REPO` != 默认源），未配置 `PRTS_DATA_SOURCE_PUBKEY` | 不强制要求配置签名公钥 | 维持既有 TLS + SHA-256 校验，由部署者对自有源供应链负责 |
| 自定义源（`PRTS_DATA_SOURCE_REPO` != 默认源），显式配置 `PRTS_DATA_SOURCE_PUBKEY` | 启用与默认源同等级的 fail-closed 验签（含 `tag` / `file` 绑定核验） | 签名缺失、格式非法或验签失败一律拒绝 |

- **关闭遗留 404 放行后门**：在默认源及启用公钥验签的自定义源上，同步关闭 `src/sync/release.rs` 中“非 `datarev-*` 遇 `manifest.json` 直接 HTTP `404` 时跳过清单校验继续拉取 ZIP”的旧兼容分支，杜绝恶意镜像伪造 404 绕过验签。

### 6. 硬性上线次序

跨仓落地必须严格遵守以下不可逆次序：

1. **生产端先行签名**：AKDP 先行完成签名集成，并确保公开最新的 `data-*` 与 `images-*` Release 均已附带合法的 `manifest.json.sig` / `index.json.sig` 资产。既有旧版客户端（`2.5–3.3.3`、`lts/2.8`、`lts/1.7`）及兼容投影仓均按固定资产名拉取文件，天然忽略新增的 `.sig` 资产，此步骤对存量生态零破坏。
2. **消费端随后发版**：在确认上游最新公开数据与图片 Release 均已携带合法 `.sig` 并通过独立核验后，再发布启用强制验签的 `prts-mcp 3.4.0`。

## 后果

### 正面

- **阻断镜像与传输链伪造**：默认部署经由 `GITHUB_MIRRORS`、企业代理或公共网络同步数据时，不再单点信任传输通道与第三方镜像诚实性，恶意篡改在下载大载荷前即被 fail-closed 拦截。
- **算法演进与应急恢复就绪**：中性 `.sig` 命名配合显式 `algorithm` 钥匙串为未来后量子签名迁移预留了清晰落点；双钥角色分离使自动化流水线与维护者冷备根互不掣肘。
- **兼容存量与自定义部署**：生产先签、消费后验保证全系旧版与 LTS 线无感兼容；未配置公钥的自定义 GitHub 源保持既有体验不变，同时为有强校验需求的自建源提供开箱即用的 `PRTS_DATA_SOURCE_PUBKEY` 选项。

### 负面与代价

- **上线时序耦合**：若 AKDP 尚未为最新公开 `data-*` 与 `images-*` Release 补齐 `.sig` 即提前发布 `3.4.0`，新客户端默认源同步将全部 fail-closed 拒绝，因此发布门禁必须将上游已签 Release 作为硬前置条件。
- **密钥轮换依赖客户端更新**：离线内嵌钥匙串意味着吊销或新增官方公钥需通过发布新版本客户端（或维护补丁）分发；日常应急可由预置的 `maintainer-cold-1` 立即接管签名，为舰队升级争取窗口期。
- **极早期无清单发布不再受默认源兼容**：关闭非 `datarev-*` 的 `manifest.json` 404 放行后门后，默认源不再兼容早于 `prts-mcp-data/v1` 的无清单历史 Release；鉴于生产仓库早已全面切至清单模式，此收口为预期且必要的安全边界收紧。

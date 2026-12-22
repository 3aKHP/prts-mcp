# PRTS-MCP 受托推进与并发执行规范

本文档定义 PRTS-MCP 在任务边界清晰时的**受托连续推进（SLD 体系）**、**部署前 CR（Pre-Deploy CR）**、**SubAgent 并行开发**、**多 PR 连续推进**与 **CI 依赖审计飘红处置（Audit Drift）**规则，面向负责执行、编排或审查任务的人类贡献者与 AI 协作者。

分支模型、变更分级、代码评审与最小验证矩阵见 [`WORKFLOW.md`](WORKFLOW.md)；版本号与向后兼容承诺见 [`VERSIONING.md`](VERSIONING.md)；五渠道候选汇总、发布门禁与异常恢复见 [`RELEASE-CANDIDATES.md`](RELEASE-CANDIDATES.md) 与 [`RELEASE-CD-RECOVERY.md`](RELEASE-CD-RECOVERY.md)。

---

## 1. 正交模型

PRTS-MCP 将“**质量门禁**”与“**操作授权**”拆分为两条完全正交的轴：

- **质量门禁轴（[`WORKFLOW.md`](WORKFLOW.md) 变更分级）**：决定一次变更必须通过哪些验证、CI 级别与独立评审（Quick PR、Standard PR、Huge PR、Hot-Fix、3.x 预发布、Release）。
- **操作授权轴（本文 SLD 体系）**：决定在对应质量门禁全部通过的前提下，协作者是否有权连续执行提交、推送、开 PR、合并、打 tag 与生产部署。

任意变更分级（含 Huge PR、Hot-Fix、3.x 预发布与 Release）均可与 SLD 权限组合使用。授予 SLD 权限**仅放开操作推进权，绝不降低或跳过对应分级的任何质量门禁**。

---

## 2. SLD 受托推进体系

未获得显式 SLD 授权时，维持默认交互模式：每次 `git commit`、`git push`、开 PR、合并、打 tag 或生产部署均须等待维护者明确指令。当任务目标、范围与验收标准已明确冻结时，维护者可一次性授予以下权限或其组合：

| 权限 | 含义 | 覆盖动作 | 依赖关系 |
| --- | --- | --- | --- |
| **`SHIP`** | 交付与开单 | 在目标工作分支完成实现或发布准备 → 运行本级本地验证与前置独立评审 → `commit`、`push` 并打开 PR，停在 PR Ready。 | 基础权限 |
| **`LAND`** | 门禁收口与落地 | 在全部必需门禁（CI 与对应级独立 CR）通过后，自主执行 `--merge` 合并、打 tag、渠道核验、回灌 `develop` 与分支清扫等落地动作。 | 隐含 `SHIP` |
| **`DEPLOY`** | 生产部署 | 执行**部署前 CR（Pre-Deploy CR）** → 按目标形态部署或升级生产服务 → 完成线上健康、配置与运行时版本核验。 | **与 `LAND` 正交**，可单独授予或与 `SHIP`／`LAND` 叠加 |

> PRTS-MCP 明确不采用免 PR 直推集成分支（`Develop direct`，见 [`VERSIONING.md`](VERSIONING.md#4-明确不引入的机制)），常规改动均须经由短分支与 PR 落地。

### 变更分级 × SLD 落地对照

| 变更分级 | `SHIP` | `LAND`（隐含 `SHIP`） | `DEPLOY`（独立正交） |
| --- | --- | --- | --- |
| **Quick PR** | 从目标集成分支（3.x 为 `develop`，LTS 为对应维护分支）建短分支 → 实现与本地验证 → `commit`、`push`、开 PR | CI 全绿且无未闭环的已核实实质 finding（免强制独立 CR，不等待 Bot）→ `--merge` 合入目标分支 → 清理短分支、拉齐基线 | Pre-Deploy CR（含未审代码高风险快检）→ 试运行或上线并核验 |
| **Standard PR** | 从目标集成分支（3.x 为 `develop`，LTS 为对应维护分支）建短分支 → 实现、验证与本地 Tier 1 独立 CR → `commit`、`push`、开 PR | 本地 Tier 1 CR 按 [`WORKFLOW.md`](WORKFLOW.md#变更分级表) 闭环（全部 `Blocking` 修复，全部 `Should-fix` 修复或书面记录延后理由与后续跟踪方式；实质修复须增量复核）且 CI 全绿 → `--merge` 合入目标分支 → 清理短分支 | Pre-Deploy CR → 试运行或上线并核验 |
| **Huge PR** | 本地专题计划 → 拆分多个 Standard PR 实现 → 整体五透镜深度审查 → 开 PR | 五透镜审查与各拆分 PR 门禁全部闭环且 CI 全绿 → 顺序 `--merge` 合入 `develop` → 清理短分支 | Pre-Deploy CR → 试运行或上线并核验 |
| **Hot-Fix** | 从 `main` 建 `fix/vX.Y.Z-*` → 最小修复、同步推进新补丁版本（`Cargo.toml`、`Cargo.lock`、`versions.json`、锚点文档与双语 `CHANGELOG`）、验证与非平凡变更的 Tier 1 CR → 开 PR 至 `main` | 门禁（`Full CI gate` + 非平凡变更 Tier 1 CR）全绿 → 合并至 `main` → 核对精确合并提交 SHA 上的 `main` post-merge CI、版本号与 [§6 依赖审计红线](#6-ci-依赖审计飘红处置audit-drift) → 在该合并提交上打 `vX.Y.Z` patch tag → 核验发布渠道 → 同步/移植至维护线与 `develop` | Pre-Deploy CR → 生产紧急升级并核验健康、版本与日志 |
| **3.x 预发布** | 从已审 `develop` 快照拉出 `release/v3.x.y-*` 冻结预发布版本，并基于同一快照建立临时审查基线分支 → 独立发布 CR → 开面向该临时基线的只审查 PR（加 `ci:full` 标签，避开 `main`/`develop` 版本锚点校验冲突） | 独立发布 CR 与 `Full CI gate` 全绿 → 在远端发布分支提交上打 `v3.x.y-*` tag → 核验 `next` / Prerelease 五渠道 → 关闭只审查 PR 并清理临时基线与发布分支（不合入 `main`/`develop`） | Pre-Deploy CR → 生产灰度或 RC 试运行并核验（保留回滚副本） |
| **Release** | 从 `develop` 拉出 `release/vX.Y.Z` → 冻结版本、`versions.json`、锚点文档与双语 `CHANGELOG` → 独立发布专项 CR → 开 `release/vX.Y.Z → main` PR | 独立发布 CR 与 `Full CI gate` 全绿 → 合并至 `main` → 核对 `main` post-merge CI → 打正式 `vX.Y.Z` tag → 核验五条公开渠道就位 → 追加 Reopen（`-dev.0`）提交并经 PR 回灌 `develop`、清理分支 | Pre-Deploy CR → 生产正式版升级并核验健康、工具面、同步状态与回滚清理 |

常见授权组合示例：

- **仅 `SHIP`**：自动完成实现、本地验证、对应级独立 CR 与开 PR，停在 PR Ready 等待人工合入。
- **仅 `LAND`**：自动跑完指定 `develop` PR 队列并按序合入 `develop`，不触碰 `main`、LTS 分支或生产环境。
- **`SHIP + DEPLOY`**：先将候选或预发布版本部署到生产试运行并验收，再交由人工或后续 `LAND` 推进正式合入。
- **`LAND + DEPLOY`**：完成合入与发布落地（含 `Release`／`Hot-Fix` 的 tag 与回灌）后，统一执行部署前 CR 与生产升级。
- **仅 `DEPLOY`**：对已发布版本或指定已核验基线执行部署前 CR 与生产部署。

### 作用域隔离与不可绕过红线

**作用域隔离**：每次 SLD 授权严格限定于当次明确指定的任务范围、目标分支与变更分级。

- 面向日常 `develop` 任务的 `LAND` 授权，**绝不自动外溢**到 `main`、`lts/2.8`、`lts/1.7`、`Hot-Fix`、`3.x 预发布`、`Release` 或创建任何 Git tag。
- 面向 `Hot-Fix`、`3.x 预发布` 或 `Release` 的 SLD 授权，须在维护者指令中**显式指定目标级别、目标版本（或发布队列）与起始基线**。授权生效后，协作者按完整对应门禁执行全链路，并在交付汇总中记录冻结 SHA、合并提交 SHA、tag SHA、各公开渠道核验结果及未验证边界。

**硬红线（任何 SLD 授权均不可绕过）**：

- **质量门禁不可降级**：不得跳过或削弱本级必需的 CI、`Full CI gate`、Tier 1 独立 CR、五透镜深度审查、发布专项 CR 或 `DEPLOY` 必做的部署前 CR。
- **Git 历史与合入防线不可破坏**：禁止 `git push --force`、禁止 `--no-verify`、禁止 `--amend` 已推送提交、禁止 squash merge，也严禁直接向 `develop`、`main`、`lts/2.8` 或 `lts/1.7` 推送提交（[`WORKFLOW.md`](WORKFLOW.md#1-核心硬规则) 中 `develop` 分支保护为人类维护者保留的应急直推豁免严格位于 SLD 授权范围之外）。
- **隐私、凭据与加密诊断边界不可越过**：禁止将 `CLAUDE.local.md`、`.env`、`.mcp.json`、`docker-compose.override.yml`、Token、私钥、私有代理/镜像地址、本地工作目录或未脱敏的 `issue-seal` 解密内容（见 [`ADR-0025`](adr/ADR-0025-issue-seal-encrypted-diagnostics.md)）写入受追踪路径、commit message、PR、Issue 或公开文档。
- **发布异常不重打 tag**：多渠道发布流水线（`release-rust.yml`）中如遇单渠道网络抖动或注册表传播失败，必须遵循 [`RELEASE-CD-RECOVERY.md`](RELEASE-CD-RECOVERY.md) 在原 workflow run 幂等恢复，严禁删除重打 tag 或重新打包覆盖。
- **未决高危风险必须熔断停步**：遇到未预批准的不可逆数据卷或 SQLite Schema 变更、部署后健康／版本核验失败（严禁盲目覆盖损坏现有数据卷）、评审出现未决架构或安全 Blocking 分歧、意外触发 Huge PR 门槛，或出现未决依赖审计飘红时，立即停步、保留现场并汇报。

---

## 3. 部署前 CR（Pre-Deploy CR）

执行 `DEPLOY` 前，必须由**未参与当次实现的独立只读审查者**完成一轮部署前 CR。部署前 CR 聚焦生产运行态、数据卷兼容与可回滚性，与代码 CR 互补。

### 必查四项

1. **构建与版本干净度**：核对目标版本、Git tag 或精确 SHA 与预期一致；确认目标二进制来自已核验的发行渠道或与 `Cargo.lock` 校验一致的源码包，全部公开命令入口（`prts-mcp`、`prts-mcp-ts*`、`prts-mcp-ghcr`、`prtsctl`）版本一致，部署工作目录不含脏改动。
2. **数据卷、配置与可回退性**：核查是否涉及 SQLite `user_version` 变更、JSON/SQLite 切换行为、TOML 配置键与热重载兼容，以及 `GITHUB_TOKEN` 等凭据作用域变化；确认停服升级前已保留可校验的回滚副本，并明确回退步骤（特别是降级回旧版本前须先核对并剥离旧版本不兼容的新增配置或凭据）。存在不可逆数据变更且缺少备份窗口时，直接判为 `Blocking`。
3. **环境、依赖与传输契约**：核查目标主机的 Rust／glibc ABI、容器挂载、`systemd` unit、反向代理入口、本机控制通道（Unix socket／named pipe）、代理与镜像配置与当前代码契约一致。
4. **部署后可观测验收点**：列出升级完成后必须现场核验的指标，包括 `/health` 探活、`prtsctl runtime status`、`prtsctl doctor`、实际暴露的 MCP 工具数与协议时代初始化、核心数据域（干员、关卡、剧情、子玩法、立绘）抽样查询、上游客户端工具发现状态以及启动与同步日志无异常报错或限流。

### 与代码 CR 的衔接

- 目标提交**已通过本轮 Tier 1 独立 CR、五透镜审查或发布专项 CR，且无新增未审提交**：Pre-Deploy CR 聚焦上述四项运维与回滚边界即可。
- 目标提交**未经代码 CR**（例如 Quick PR 直接试运行，或未合入的特性分支灰度）：Pre-Deploy CR 同时覆盖高风险域代码快检（`sync/`、`protocol/`、工具契约、`operator_artwork`、配置与鉴权端点）。

评审输出统一包含 `Blocking`、`Should-fix`、`Nits`、`Verified claims` 和 `Not verified`，**0 未解 Blocking 方可执行部署**。若试运行发现回归，立即留存日志证据并在可逆前提下切回上一发行版，严禁带着已知回归继续 `LAND`。

---

## 4. SubAgent 并行开发规范

当单个任务或批次拆分为多个相对独立的编码子任务时，可并行派发多个编码 SubAgent，但必须遵守以下写集与集成纪律：

1. **写集互不相交**：开工前由主协调 Agent 明确每个 SubAgent 的目标文件集合与接口契约。共享热点文件（如 `Cargo.toml`、`Cargo.lock`、`src/tools/mod.rs`、`src/config/mod.rs`、`versions.json`、`CHANGELOG.md`、`CHANGELOG.zh-CN.md`）禁止多路并发修改，统一改走串行或由主协调 Agent 收口。
2. **独立工作区隔离**：每个编码 SubAgent 必须独占独立工作区（如 `git worktree` 或隔离分支工作区），禁止多个写 Agent 共用同一工作目录。
3. **权责收口**：编码 SubAgent 仅负责在约定范围内实现代码与定向测试，**禁止擅自执行 `git push`、开 PR、合并或修改目标写集之外的文件**。分支集成、冲突消解、全量验证、提交推送与 PR 操作由主协调 Agent 统一执行。
4. **派生与汇总产物单点生成**：`Cargo.lock`、`contracts/dependency-licenses.json`、`versions.json` 登记锚点、`.github/pages/seal/` 重建产物与双语 `CHANGELOG` 汇总等易冲突产物，由主协调 Agent 在集成阶段单点生成并校验，不交由多个编码 SubAgent 并发覆盖。
5. **独立评审铁律**：参与编码的 SubAgent 不得审查自身或同批次的集成结果；所有独立 CR 统一交由未参与实现的干净上下文只读审查者执行。

---

## 5. 多 PR 连续推进规范

当一次迭代包含多个边界清晰的 PR（例如发布前的规范同步、依赖安全清零与正式发布）时，按书面队列连续推进：

### 1. 书面队列前置

开工前在本地私有工作笔记目录中建立本次队列计划，逐项写明：主要意图、目标分支名、依赖关系（无依赖或依赖的前置 PR）、预估变更分级与验收命令。

### 2. DAG 编排与合入秩序

- **依赖链严格串行**：共享热点文件或存在代码依赖的 PR 必须等待前置 PR 合入 `develop` 后，再从最新 `origin/develop` 创建分支。
- **独立 PR 并行开发、顺序合入**：写集零交集的独立 PR 可并行编码、验证与开 PR；在 `LAND` 授权下合入目标分支时仍逐个按序 `--merge` 并拉齐远端，避免并发合并引发锁文件或派生清单冲突。
- **授权与队列联动**：仅获 `SHIP` 时，可将无前置依赖的 PR 推进至 PR Ready 后停步；获 `LAND` 后，可跨过依赖节点连续推完整个授权队列。
- **`DEPLOY` 批尾聚合**：多 PR 连续推进叠加 `DEPLOY` 时，在整批（或指定发布里程碑）全部合入且 post-merge CI 通过后，统一执行一次 Pre-Deploy CR、生产升级与现场验收（维护者明确要求单 PR 试运行的除外）。

### 3. 进度账本与故障隔离

- 每完成一个 PR，在本地队列计划中回写状态、PR 编号、合并 SHA、CR 结论与验证摘要；整批收尾后汇总输出总账。
- **熔断条件**：任一 PR 出现以下情形即触发该 PR 熔断——计划外意外触发 Huge PR 门槛、独立 CR 出现需人类裁决的架构／安全分歧、CI 或测试连续两轮修复后仍失败、命中需要维护者决策的依赖审计飘红（见下方 [CI 依赖审计飘红处置](#6-ci-依赖审计飘红处置audit-drift)）、出现不可自动消解的 Git 冲突，或远端网络操作连续失败超过 3 次。
- **默认隔离策略（只冻结失败链）**：某 PR 触发熔断时，**立即冻结该 PR 及其全部下游依赖 PR**，完整保留工作分支、日志与阻塞摘要供人工接管；队列中与失败链**完全无依赖且文件写集无交集**的其余独立 PR，继续按既定 SLD 授权推进至完成（若维护者显式要求整批连坐停步，则全队列暂停）。

---

## 6. CI 依赖审计飘红处置（Audit Drift）

PRTS-MCP 的依赖安全与合规校验覆盖 Rust 依赖锁文件（`Cargo.lock` 与 `contracts/dependency-licenses.json`）、PyPI 打包工具环境锁文件（`tools/pypi/uv.lock`）、Dependabot 安全告警与自动化安全更新 PR，以及后续可能接入的在线漏洞扫描门禁。随着上游安全公告或 crate 撤回（yank）状态持续增长，未改动任何依赖的 PR 也可能遇到外部审计飘红或撤回告警。

### 1. 三类飘红分流

遇到依赖安全、许可清单或撤回告警阻断时，先按以下三类判定成因，禁止盲目重跑 CI 或把无关依赖升级塞进业务 PR：

| 类型 | 判定条件 | 处理路径 |
| --- | --- | --- |
| **扫描服务／网络异常** | 公告源、crates.io／PyPI 索引或工具返回网络／服务端错误，无有效审计结论 | 仅此类允许重试；严禁将空报告或跳过结果视作审计通过 |
| **本 PR 引入的依赖问题** | PR 差异实际新增或变更了受影响依赖的声明或解析锁定状态（仅因发版修改本仓自身版本号而同步刷新 `Cargo.toml`／`Cargo.lock`、未改动第三方依赖声明与锁定集合的不属此类） | 归属本 PR 自身责任，在当前 PR 内直接修复并同步 `contracts/dependency-licenses.json` |
| **审计库漂移（Audit Drift）** | PR 差异既未新增或变更受影响依赖的声明，也未变更其解析锁定状态（含仅变更本仓自身版本号的发布／预发布 PR）、同一依赖锁定集合此前通过校验、命中的 GHSA／CVE 或 crate 撤回晚于锁文件依赖解析时间 | 外部状态单调演进，重跑 CI 不会恢复；按下方独立 Fix Forward 或有界豁免流程处理，并将独立修复或已批豁免合入候选基线后重跑全新 CI |

### 2. 标准处置：独立 PR Fix Forward

保持审计与许可门禁阻塞，采用独立的定向修复 PR 先合入 `develop`（紧急生产漏洞走 `Hot-Fix` 至 `main`）以解阻流水线：

1. **分诊评估**：核实 GHSA／CVE／RUSTSEC 编号或撤回原因、严重度、直接或传递依赖链，以及受影响代码是否进入运行时二进制（运行时依赖 vs 仅构建／打包工具依赖），核对 MSRV（`rust-version`）与许可证兼容性。
2. **独立修复分支与 PR**：新建 `chore/v<version>-deps-patch-<package>`（或按 [`WORKFLOW.md`](WORKFLOW.md#依赖安全更新) 将 Dependabot 安全 PR 改 base 为 `develop`），严禁将无关依赖修补混入在途业务 PR。
   - **Rust 依赖（`Cargo.lock`）**：优先使用 `cargo update -p <crate>` 做最小定向更新，同步运行 `node tools/ci/dependency-licenses.mjs --write` 核对第三方许可清单变化，并验证 MSRV、`clippy` 与完整测试。
   - **PyPI 打包工具依赖（`tools/pypi/uv.lock`）**：定向更新锁文件并运行 `uv run --locked --project tools/pypi python -m unittest discover -s tools/pypi/tests`，确认生成的 Wheel 元数据与依赖声明不受影响。
3. **提交信息与解阻**：Commit 与 PR 正文写明公告 ID／撤回版本、依赖链、可达性判断与验证命令。修复 PR 合入目标基线后，在途业务 PR 必须先合并或 rebase 最新基线，让新一轮 CI 在包含该修复或豁免的候选提交上运行并通过，不能仅对仍携带旧锁文件的提交盲目重跑 CI。

### 3. 例外豁免路径（Waiver）

仅当上游尚无补丁版本，或补丁包含破坏性大版本变更无法快速采纳时，才允许采用临时豁免：

1. **禁止弱化整条门禁**：不得将 CI 安全／许可步骤改为 `continue-on-error`，也不得跳过未改动锁文件的校验。
2. **按精确公告 ID 豁免**：仅对单条已分诊的公告 ID 启用精确忽略，并核实受影响路径在当前构建目标中不可达或无运行时暴露。
3. **强制留痕与到期复核**：在 commit、PR 说明与维护记录中明确登记公告 ID、适用性／不可达证据、影响范围、负责人及**明确的复核到期日**。到期前必须重新分诊——补丁可用即采纳并移除豁免，禁止静默续期。

### 4. 与 SLD 及 Release 门禁的联动

- **SLD 无人值守边界**：在 SLD 模式下识别到 Audit Drift 时，严禁将依赖改动混入在途业务 PR。任何**例外豁免（Waiver）**或**破坏性大版本升级**属于安全边界决策，必须立即熔断停步交由维护者拍板；无破坏性的单包补丁 Fix Forward 默认同样先停步汇报分诊结论，仅当维护者显式授予依赖修补授权时，才可自主切出独立修复 PR 先合入 `develop` 并继续队列。
- **Release 硬红线**：任一阻断性依赖审计门禁为红、存在已过复核到期日的豁免，或 `Cargo.lock` 仍残留未经复核处置的已撤回（yanked）依赖时，禁止创建 Release tag；发布准备期遇到上述情况须先通过独立修复 PR 合入候选范围。

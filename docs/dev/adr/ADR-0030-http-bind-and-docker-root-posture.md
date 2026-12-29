# ADR-0030：3.x HTTP 默认绑定、可选鉴权与 Docker 非 root 姿态的维持与搁置

- 状态：Accepted（3.x 兼容姿态生效；增量安全增强与默认值切换均无限期 `Deferred`，按需重启）
- 决策日期：2026-12-30
- 关联：[VERSIONING.md](../VERSIONING.md)、[DOCKER-DISTRIBUTION.md](../DOCKER-DISTRIBUTION.md)、[deployment.md](../../admin/deployment.md)

## 背景与问题

在 `v3.3.3` 完成跨站浏览器 `Origin` 校验（RFC 6454）及多项边界安全加固后，全仓安全与架构审查提出了两项涉及默认部署契约的后续议题：

1. **非容器默认 `HOST` 绑定与 `/mcp` 鉴权（`SEC-02` 后续）**：
   - 所有 HTTP 入口默认监听 `0.0.0.0`（`src/config.rs`、`src/app.rs`）；`/mcp` 的 `Origin` 校验按设计放行无 `Origin` 的非浏览器客户端，`PRTS_DEBUG_TOKEN` 仅保护诊断端点。
   - 议题：是否在 3.4.x 切换非容器默认 `HOST` 为 `127.0.0.1`，或先保留 `0.0.0.0` 并增加非回环无鉴权启动告警与可选静态令牌（`PRTS_MCP_TOKEN`）。
2. **Docker 镜像运行身份（`CI-03`）**：
   - 发布镜像 `Dockerfile` 显式声明 `USER 0:0`，`packaging/docker/Dockerfile.source` 亦默认以 root 运行；历史 `2.8.1` 至 `3.3.3` 镜像均以 root 在 `/data` 下创建子目录、代际与持久锁。
   - 议题：是否在 3.4.x 将默认镜像切换为固定非 root 用户，还是保持 `USER 0:0` 默认并在 3.x 支持显式 `docker run --user <uid>:<gid>`。

同时，项目目前尚未规划 `4.0.0` 大版本排期，下一阶段开发重心聚焦于 3.4.0 内部架构解耦与非干员美术资产体系。

## 备选方案

### 议题 1：HTTP 默认绑定与鉴权

1. **在 `3.4.0` 将非容器默认 `HOST` 改为 `127.0.0.1`，并在 `Dockerfile` 中设 `ENV HOST=0.0.0.0`**
   - 否决：
     - 违背 [VERSIONING.md](../VERSIONING.md) 对 Minor 版本的零配置无感升级承诺，会静默打断依赖默认通配符监听的原生归档、npm、crates.io、局域网/NAS 与未显式配置 `HOST` 的 systemd/跨主机反代部署；3.4.0 核心主题亦不构成打破网络契约的技术必要条件。
     - PyPI 启动桥（`packaging/pypi/prts_mcp/server.py`）复用 `prts-mcp-ghcr` 二进制，按 `HttpProfile::Ghcr` 分流无法区分 PyPI 与容器。
     - 配置优先级为 `命令行参数 > 环境变量 > TOML > 默认值`（`src/cli/settings.rs`），镜像内写死 `ENV HOST=0.0.0.0` 会静默覆盖管理员在 TOML 中显式设置的 `HOST = "127.0.0.1"`，反而扩大暴露面。未来若切换默认值，必须以最低优先级（如通过容器布局标记 `PRTS_MCP_ROOT=/app`）推导，而非注入 `ENV HOST`。
2. **在 `3.4.0` 立即实现“保留 `0.0.0.0` + 非回环启动告警 + 可选 `PRTS_MCP_TOKEN`”（方案 1A）**
   - 暂缓：技术上完全向后兼容且方向正确，但 `/mcp` 静态令牌涉及全方法认证顺序、常量时间比对、诊断脱敏与独立评审工作量；当前尚无紧迫的直连公网无反代部署需求（远程部署文档已明确推荐 HTTPS 反向代理与 `HOST=127.0.0.1`），暂不占用 3.4.0 排期。

### 议题 2：Docker 非 root 运行

1. **在 `3.4.0` 将默认 `Dockerfile` 直接切换为固定非 root `USER`**
   - 否决：既有 2.x–3.3.x 容器的命名卷与宿主机挂载 `/data` 目录、代际与持久锁文件可能归属 `root:root`。强切固定非 root UID 会引发隐蔽的**“假健康停更”**故障——旧数据仍可读、`/health` 继续返回 `200`，但后台 SQLite/JSON/立绘同步因 `Permission denied` 持续重试而长期停留在过期快照；自定义数据源校验在部分场景下更会直接阻断启动。
2. **采用 root 启动脚本在入口执行递归 `chown` 后降权（方案 2C）**
   - 否决：面对大体积本地立绘数据卷时递归修改属主耗时不可控，且会在管理员共享的宿主机 bind mount 上产生非预期的文件属主变更，同时对只读挂载不友好并引入额外的特权入口与信号处理复杂度。
3. **在 `3.4.0` 立即扩充任意非零 UID / 非 root `prtsctl` / 非 root 立绘同步探针（方案 2B 增强部分）**
   - 暂缓：现有 [tools/docker/probe.mjs](../../../tools/docker/probe.mjs) 已覆盖只读 rootfs + 非 root UID 下的 stdio、HTTP、JSON 与 SQLite 同步（详见 [DOCKER-DISTRIBUTION.md](../DOCKER-DISTRIBUTION.md)），扩充探针并同步调整 [tools/release/common.mjs](../../../tools/release/common.mjs) 的 12 项发布门禁校验可在真正启动非 root 专项或未来大版本迁移时一并推进。

## 决定

1. **3.x 默认兼容姿态保持不变**：继续保持 `HOST=0.0.0.0` 与 Docker `USER 0:0` 默认值，维护同一 Major 线内的零配置无感升级承诺；部署文档继续推荐本机/反代场景显式设置 `HOST=127.0.0.1`，容器场景按需使用 `-p 127.0.0.1:3000:3000` 与显式 `--user <uid>:<gid>`。
2. **无限期挂起增量增强与默认值切换**：不预设 `4.0.0` 排期；将上述两项的渐进增强（方案 1A：非回环无鉴权一次性告警、可选 `PRTS_MCP_TOKEN`；方案 2B：补齐显式非零任意 UID、非 root `prtsctl`、非 root 立绘同步与老卷迁移探针）以及未来大版本的默认值切换（非容器默认 `127.0.0.1`、固定非 root 容器身份与显式管理员迁移手册）统一设为**无限期挂起，仅在出现明确使用需求或规划下一 Major 版本时重新激活**。
3. **明确否决路线**：未来即便重启非 root 默认镜像工作，也不采用入口脚本自动递归 `chown` 方案，且不在 `Dockerfile` 中通过 `ENV HOST=0.0.0.0` 覆盖 TOML 配置优先级。

## 后果

### 正面

- 3.x 现有五渠道与容器用户继续享有零配置无感升级，不会出现静默断联或 `/data` 权限假健康停更。
- 避免后续代码审查与规划反复重提同一争议，且保留了经实证核验的技术避坑清单（PyPI 二进制复用、`ENV` 与 TOML 优先级、`tools/release/common.mjs` 12 项门禁联动），未来需要恢复实施时可直接按此落盘。

### 负面与权衡

- 在重启实施前，未配置反代且省略 `HOST` 的非容器 HTTP 实例仍默认监听通配符地址（虽已受 `v3.3.3` `Origin` 校验保护免受浏览器跨站调用，但对同一网络内的非浏览器客户端仍无内置鉴权）。
- 默认 Docker 镜像在未显式传入 `--user` 时仍以 root 身份运行。

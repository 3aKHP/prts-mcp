# ADR-0020：PyPI 原生 Wheel 与兼容启动桥

- 状态：Accepted
- 决策日期：2026-11-02
- 关联：[Issue #292](https://github.com/3aKHP/prts-mcp/issues/292)、[Issue #314](https://github.com/3aKHP/prts-mcp/issues/314)、[候选发行流程](../RELEASE-CANDIDATES.md)

## 背景与问题

3.x 已统一为 Rust 实现，PyPI 仍提供旧 Python LTS 包。恢复渠道需要保留历史启动方式，并复用既有五平台构建和 ABI 审计。本次维护者批准先实现候选构建与验证，等待最小 CLI 后统一发布。

## 备选方案

- 五个平台 Wheel 各内置备用数据或依赖共享数据包：未采用。沿用历史 PyPI 轻量策略，由运行时同步或用户提供数据。
- 纯二进制命令：可减少启动代码，但无法保留 Python 模块入口；维护者选择标准库薄桥。
- Maturin 重新编译、PyO3 绑定或安装时下载程序：未采用。现有原生候选已经持有所需程序，使用 Hatchling 封装即可。

## 决定

- **包形态与薄桥边界**：五个平台 Wheel 使用产品版本号，要求 `Python >= 3.11`，不发布 sdist，也不包含数据包依赖。Python 薄桥仅负责定位包内原生程序、透传参数与标准流并管理退出，所有业务与同步逻辑完全由 Rust 承担（属于分发层允许的薄启动桥例外，不恢复 Python 业务实现）。
- **入口与传输语义**：公开入口为 `prts-mcp`、`prts_mcp.server:main` 与 `python -m prts_mcp.server`，底层调用 `prts-mcp-ghcr` 以保留默认 `stdio` 与显式 HTTP 的历史语义（POSIX 使用 `exec`，Windows 复用父进程监测）。原生二进制与 npm 主入口继续默认 HTTP。
- **候选复用与发布门禁**：打包仅消费同一提交、同一版本的已验证原生二进制，五平台安装证据与实际 Wheel 一同进入候选快照。发布采用 `release-rust.yml` 与 `rust-release` 环境的 OIDC 身份（保留旧 LTS 身份），公开发布开关默认关闭，待后续正式发布时启用并验收真实 OIDC 上传。

## 后果

- Python 生态可直接安装与原生渠道一致的 Rust 服务，同时保留原有的命令与模块启动方式；首次缺少本地数据时需联网同步，完全离线环境须预先准备数据。
- 在不受支持的平台上，安装器仍可能回退选中旧通用 Wheel，因此新版安装说明需引导使用 `prts-mcp>=3,<4` 或精确版本号。
- 五平台运行验收与真实 OIDC 发布回执须分别记录；管理 CLI 合入后须重新验证最终安装包的版本与帮助入口。

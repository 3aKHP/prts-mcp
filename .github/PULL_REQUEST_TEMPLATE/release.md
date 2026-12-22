<!--
  正式版发布 PR：release/vX.Y.Z → main（流程见 CLAUDE.md 路径 D 与 docs/dev/RELEASE-CANDIDATES.md）。
  GitHub 不会因目标分支为 main 而自动切换模板，创建发布 PR 时请显式指定本模板：
    gh pr create --base main --head release/vX.Y.Z \
      --title "release: vX.Y.Z — <摘要>" \
      --template release.md
  或在浏览器 compare URL 追加 `?template=release.md`（若 `main` 尚未包含本模板，可直接使用本地文件 `--body-file .github/PULL_REQUEST_TEMPLATE/release.md`）。
-->

Grade: Release

## Summary

- 目标版本与发布类型（Patch / Minor / Milestone）：`vX.Y.Z`
- 自上一稳定 tag 以来的主要用户可见变更摘要：
- 基线分支、冻结 SHA 与最终候选 SHA：
- 合并与打 tag 批准方式（默认维护者专门人工批准；经显式 Release `LAND` 授权时按 `docs/dev/SLD.md` 执行）：

## Release checklist

- [ ] `Cargo.toml` 与 `Cargo.lock` 去掉 `-dev.0`，设为正式版本号
- [ ] `versions.json` 及登记的全部锚点文档已同步，且 `node tools/ci/versions.mjs` 通过
- [ ] `CHANGELOG.md` 与 `CHANGELOG.zh-CN.md` 的 `Unreleased` 已收口为带日期的正式版本段
- [ ] `STATUS.md` / `STATUS.zh-CN.md`、`ROADMAP.md` / `ROADMAP.zh-CN.md`、`README.md` 与受影响的用户/运维文档已核对同步
- [ ] `node tools/ci/dependency-licenses.mjs` 与 `node tools/ci/issue-seal.mjs` 通过，且无未决阻断性依赖审计飘红、过期豁免或未复核的 yanked 依赖（见 `docs/dev/SLD.md`）
- [ ] 首次发布 `issue-seal` 前：已在仓库 Settings → Pages 将部署源设为 **GitHub Actions**（确保合并至 `main` 触发 `pages.yml` 时可正常部署）
- [ ] 面向 `main` 的 `Full CI gate`（五平台原生归档、npm/PyPI 探测、Docker 构建与候选聚合）全绿
- [ ] 独立发布专项 CR（交付证据、发布一致性、跨 PR 集成风险）完成：全部 Blocking 已修复，Should-fix 已修复或书面记录延后理由与跟踪方式
- [ ] 候选合并与 tag 批准已记录（维护者人工批准或显式 Release `LAND` 授权）：

## Release CR

- 累计交付范围与已有 PR 证据：
- 发布准备新增差异：
- 重点检查的集成边界：
- Blocking / Should-fix / Nits：
- Verified claims / Not verified：

## Test plan

- [ ] `./scripts/check-runtime.sh --full`
- [ ] `node --test tools/ci/*.test.mjs`
- [ ] 候选产物清单与校验和核对（五平台原生归档 / npm / PyPI / crates.io / GHCR）
- 未验证项 / Not verified：

## Post-merge steps（合并至 main 后）

- [ ] 核对 `main` 合并提交与 CI 后，按维护者批准或显式 Release `LAND` 授权在合并提交上打 `vX.Y.Z` tag 触发 `release-rust.yml`
- [ ] 核验五条公开渠道（GitHub Releases、npm `latest`、PyPI、`crates.io`、GHCR `:latest` / `:3`）就位
- [ ] 首次发布 `issue-seal` 时：核验 `https://3akhp.github.io/prts-mcp/seal/`、两份 JS、许可证与页面指纹已上线（若部署源在合并后才启用，从当前 `main` 手动触发 `Deploy Pages` workflow）
- [ ] 在同一 `release/vX.Y.Z` 分支追加 Reopen 提交（推进至下一目标 `-dev.0` 并重开中英 `CHANGELOG` 的 `Unreleased`），打开 PR 回灌至 `develop`（保留 merge commit，不 squash）

## Open items

- 无 / None

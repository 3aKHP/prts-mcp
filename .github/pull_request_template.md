<!--
  每个 PR 只承载一个主要意图（docs/dev/WORKFLOW.md「核心硬规则」）。

  分级——保留适用的一项（docs/dev/WORKFLOW.md「变更分级与高风险域」）：
    Quick PR        小/中型低风险改动，未触及高风险域；CI 全绿且无未闭环的已核实实质 finding 即可合并（免强制独立 CR）
    Standard PR     中型改动或触及高风险域；本地 Tier 1 独立 CR + CI 全绿
    Huge PR         跨模块大型改动；事前专题计划 + 拆分多个 Standard PR + 五透镜深度审查 + CI 全绿
    Hot-Fix         main 稳定版阻断回归或紧急安全修复（目标 main；PR 内推进补丁版本号与文档，Full CI gate + 非平凡变更 Tier 1 CR，合并核对精确 SHA 的 main CI/版本/审计条件后打 tag 并回灌 develop）
    3.x 预发布      面向同快照临时审查基线的只审查 PR（加 ci:full 标签 + 独立发布专项 CR；打 tag 后关闭，不合入 main/develop）
    Release         正式发布（目标 main；请显式选用 .github/PULL_REQUEST_TEMPLATE/release.md）
  （外部 KHPilot Bot Review 为非阻塞补充信号，0 分钟额外等待；受托推进授权见 docs/dev/SLD.md。）

  Issue 关联：完整解决时单独成行写 `Closes #<issue>`；部分关联或铺垫写 `Refs #<issue>`；无关联时删除。
  文档同改：用户可见变更须同步更新权威文档与中英文 CHANGELOG 的 Unreleased 段落。
-->

Grade: Quick PR

Closes #<issue>

## Summary

- ...

## Test plan

- [ ] `cargo fmt --all -- --check`
- [ ] `cargo clippy --locked --all-targets -- -D warnings`
- [ ] `cargo test --locked`
- [ ] `./scripts/check-runtime.sh`（或触及契约/同步/传输/高风险域时运行 `./scripts/check-runtime.sh --full`）
- [ ] `node tools/ci/versions.mjs` / `node tools/ci/issue-seal.mjs` / `node --test tools/ci/*.test.mjs`（如适用）
- [ ] 公开文档技术事实、相对链接与双语同步核对（如适用）
- 未验证项 / Not verified：无（如有受限未验证项，请在此如实说明）

## Open items

- 无 / None

# 技术决策记录（ADR）

完整流程见 [核心技术决策规范](../../collaboration/core-technical-decisions.md)。每项核心决定从需求与研究开始，保留 2～4 个实质不同的可行方案、对比和推荐；与用户讨论确定后再记录最终选择和实施计划。

复制 [TEMPLATE.md](TEMPLATE.md)，使用下一可用编号 `NNN-topic.md`。状态：`Proposed`（待讨论）、`Accepted`（用户确认）、`Rejected`（未采用）、`Superseded`（已被新记录替代）。保留历史理由，修改重要选择时用新记录替代。实施/验证状态独立于决策状态。

目前尚无新增的已接受 ADR。已有基线决定记录在 [baseline.md](../../design/baseline.md)，后续需要追溯建档时注明原确认时间及证据，不重新编造讨论。调度算法示例不构成决定。

## 执行区域

环境：Linux / WSL Bash；前置：在项目根目录，Python 3 可用；无需内核构建资源。

```bash
cd /home/yihan/workspace/kernel-contest/ours/alphaos
make check
```

预期：`PASS: AlphaOS structure, identity, JSON and local document links`，退出 0。文档产物在 `docs/decisions/`；可用 `ls docs/decisions` 查看。其他电脑替换 cd 路径。该命令仅验证文档结构，不能证明方案效果。

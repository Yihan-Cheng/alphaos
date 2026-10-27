# AlphaOS

基于固定 Chronix 版本的 Rust 内核，目标 RISC-V64 / LoongArch64。当前能力、证据及下一任务以 [STATUS](collaboration/STATUS.md) 为准。

| 我想做什么 | 入口 |
|---|---|
| 配环境、编译、运行、查看日志 | [开发与验证](docs/development.md) |
| 看未解决问题 | [已知问题](docs/known-issues.md) |
| 看任务进度与日期 | [执行日程](collaboration/schedules/2026-10-26-baseline-takeover.md) |
| 理解设计与目标 | [基线决策](design/baseline.md) · [能力指标](design/system-capabilities.md) |
| 核对来源与许可 | [THIRD_PARTY](THIRD_PARTY.md) |
| 协作或接手 | [协作入口](collaboration/README.md) |
| 查看旧方案 | [历史归档](docs/archive/README.md) |

## 执行区域

Linux / WSL Bash；已准备固定工具链、vendor 与锁定运行资源后：

```bash
cd /home/yihan/workspace/kernel-contest/ours/alphaos
make accept-boot
make check
```

预期均退出 0：宿主测试与双架构构建通过、`PASS: dual-architecture boot acceptance (3/3 each)`、项目检查 `PASS`。首次准备步骤与日志位置见开发文档；其他克隆替换 `cd` 路径。

源码位于 `os/`、`hal/`、`utils/`；根 `src/` 保留宿主算法，`user/` 等为镜像输入，`automation/` 提供执行入口。vendor、镜像、target 和原始日志不提交。正式评测尚未接入，参见 [参赛说明](docs/contest.md)。

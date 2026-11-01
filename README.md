# AlphaOS

基于固定 Chronix 版本的 Rust 内核，目标 RISC-V64 / LoongArch64。

**当前：S3-R05 研究/设计交付完成，下一项 S4-01 接口/原型评审（未开工）。已决定先按原日期检查原型，再定完整交付日期；实际原型与三门槛尚未完成。**

新对话接手请从 [前三阶段总结与第四阶段交接](docs/stage-records/README.md#第四阶段新对话交接) 开始；其中包含已确认决定、证据边界、工作要求和可直接使用的接手说明。

## 日常只看两个入口

1. [01 · 当前进度与下一步](docs/01-progress-and-plan.md#当前进度与下一步)：做到哪里、你现在需要做什么、下一步是什么。
2. [04 · 技术决策](docs/04-technical-decisions.md)：每项列出决策名、待定事项、备选与最终决定。D03-01 受控 B、D03-03 O2 已确认；**R05 后端会话固定＋延迟回收**也已确认；先检查原型后定完整交付日期也已确认，当前无待用户选择事项。

## 其他资料按需查阅

| 需要时再看 | 入口 |
|---|---|
| 编译、运行、测试 | [02 · 操作指南](docs/02-build-and-test.md) |
| 源码分析、候选结构图、参考依据 | [03 · 技术资料](docs/03-architecture-and-research.md) |
| 报名、正式平台、提交要求 | [05 · 比赛与提交](docs/05-contest-and-submission.md) |
| 回看阶段成果与复现 | [阶段记录](docs/stage-records/README.md) |
| 来源/许可、旧资料 | [THIRD_PARTY](THIRD_PARTY.md) · [归档](docs/archive/README.md) |

## 执行区域

Linux / WSL Bash；已按 02 准备工具链、依赖和运行资源后：

```bash
cd /home/yihan/workspace/kernel-contest/ours/alphaos
make accept-boot
make check
```

成功预期均退出 0：双架构各连续 3 次启动验收通过、项目结构检查 PASS。首次配置和完整命令见 02；其他克隆替换工作目录。

源码：`os/` 内核、`hal/` 双架构适配、`utils/` 工具、`user/` 用户程序、`automation/` 构建与验证。第三方归属保留；正式评测尚未接入。

# AlphaOS

基于固定 Chronix 版本的 Rust 内核，目标 RISC-V64 / LoongArch64。

**当前：S4-02后端整体PARTIAL，空inode真实同次挂载恢复出口已获接受。11/06新增G-B1单页硬件子验证双架构各6轮PASS；共同页接线未验，正式G-B1未闭合，G-B2/3仍NOT_RUN，生产原同步缺陷未修。普通inode同步未提交SB、RV三设备MMIO发现重置已定位（原驱动也失败），未修复；已停定位检查点，下一修复/验证范围待共同确认，完整FileState与整合未准入。**

新对话接手请从 [前三阶段总结与第四阶段交接](docs/stage-records/README.md#第四阶段新对话交接) 开始；其中包含已确认决定、证据边界、工作要求和可直接使用的接手说明。

## 日常入口

1. [00 · 傻瓜文档：开发过程说明](docs/00-傻瓜文档.md)：先看整体位置、为什么走到当前步骤、实际证据和下一判断点；伴随开发持续更新。
2. [01 · 当前进度与下一步](docs/01-progress-and-plan.md#当前进度与下一步)：做到哪里、你现在需要做什么、下一步是什么。
3. [04 · 技术决策](docs/04-technical-decisions.md)：每项列出决策名、待定事项、备选与最终决定。D03-01 受控 B、D03-03 O2 已确认；**R05 后端会话固定＋延迟回收**也已确认；先检查原型后定完整交付日期也已确认；**恢复方案1与十项原型合同已确认，见04原后端卡补充**。

看板数据入口：[status.json](docs/dashboard/status.json)。工程运行 `make dashboard` 生成，看板仅展示；当前约40%为工程粗估，严格验收率尚未计算。11/20只保留为原计划日期，非当前交付承诺。维护/发布规则见AGENTS及[02](docs/02-build-and-test.md)。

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

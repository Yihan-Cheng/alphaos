# AlphaOS

基于固定 Chronix 版本的 Rust 内核，目标 RISC-V64 / LoongArch64。

**当前：S4-02 后端真实镜像原型 PARTIAL；正常会话、inode 复用及写错误传播已验证，恢复方案1及有界原型范围已于11/02确认，空 inode 有界恢复最小原型30个宿主场景通过（11/04含缩短入口拒绝回归），同块组直接尾块另26项、真实C/Rust固定任务槽桥10项宿主场景通过，已完成首轮完整实现准入复核，完整整合未准入。协调库31项回归、双架构私有内核执行器/时钟模拟后端探针通过；11/05真实设备错误/读回及短计数隔离验证通过，发现DMA/描述符临时分配，11/06已确认并完成A有界设备请求池原型，双架构6次运行/46个零动态申请窗口通过，后续接线待检查决定；真实ext4内核恢复未接线，三门槛全部 NOT_RUN，生产原缺陷仍在。**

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

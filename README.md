# AlphaOS

基于固定 Chronix 版本的 Rust 内核，支持 RISC-V64 与 LoongArch64。

当前联合开发分支为 [`perf-joint`](https://github.com/Yihan-Cheng/alphaos/tree/perf-joint)。请先读 [联合性能优化协作规范与任务表](docs/01-progress-and-plan.md#联合性能优化协作规范)，再按 [共享分支操作](docs/02-build-and-test.md#共享分支操作) 接入。

## 队友从这里开始

| 需要了解什么 | 入口 |
|---|---|
| 项目做到哪里、这版改了什么 | [00 · 傻瓜文档](docs/00-傻瓜文档.md) |
| 最新通过数、剩余问题、接手任务 | [01 · 进度与计划](docs/01-progress-and-plan.md#当前进度与下一步) |
| 更新代码、编译和 QEMU 试机 | [02 · 队友接手检查](docs/02-build-and-test.md#队友接手检查) |
| 内核结构与既有设计决定 | [03 · 架构资料](docs/03-architecture-and-research.md) · [04 · 技术决策](docs/04-technical-decisions.md) |
| 希冀平台及提交要求 | [05 · 比赛与提交](docs/05-contest-and-submission.md) |

在已经按 02 准备好工具链的 Linux / WSL 中，从仓库根目录运行。

~~~bash
make test
make check
~~~

`make test` 执行 3 个宿主算法测试并编译两个内核，`make check` 校验项目结构与看板。QEMU 冒烟需要额外准备测试盘和固件，完整步骤在 02。程序与平台得分按 01 中的版本和测试范围查看。

源码目录为 `os/` 内核、`hal/` 架构适配、`user/` 用户程序、`automation/` 构建与验证、`tests/guest/` 客态回归。

历史资料见 [阶段记录](docs/stage-records/README.md)，来源与许可见 [THIRD_PARTY](THIRD_PARTY.md)，协作规则见 [AGENTS](AGENTS.md)。原始日志与镜像保存在各开发机，Git 仅维护代码、文档和结构化索引。

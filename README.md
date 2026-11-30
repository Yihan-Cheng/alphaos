# AlphaOS

基于固定 Chronix 版本的 Rust 内核，支持 RISC-V64 与 LoongArch64。

当前以 `main@257a481` 的5.4为基础交付首轮希冀候选：原官方盘、指定20260510容器、串行脚本顺序和真实逐项判分。本轮360秒/架构的部分回放参考值1661.5681，平台成绩尚未取得，详见01及[结构化摘要](docs/baseline/first-submission-results.json)。半个月高分计划见01；完整LTP和希冀平台成绩继续推进。开发远端为GitHub，提交远端为[希冀队伍仓库](https://gitlab.eduxiji.net/T2026106999913040/oskernel2026-alphaos)。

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

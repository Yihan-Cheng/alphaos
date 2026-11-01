# 05 · 比赛与提交

更新：2026-10-26。作品 AlphaOS，仓库 alphaos；参加 2026 中西部与华南区域赛 OS 内核实现赛道。

## 官方资料与提交流程

[内核赛报名及提交指南](sources/kernel-submission-guide.pdf) 由本届区域赛赛事方发放，用户已确认原文件名中的 2024 是命名意外，按本届官方操作指南使用。[来源及 SHA256](sources/manifest.json) 保留原链接和取得时间。

按指南：完成报名、邀请队友；通过希冀平台开通队伍 GitLab；其他成员可取得个人 GitLab 账号并由队伍加入项目；上传代码后，将项目 HTTPS 地址填入赛题提交栏。指南说明该 GitLab 不支持 SSH Key，clone/push 使用 HTTPS。不要把官方资料仓库地址填作作品地址。

当前另建 `Yihan-Cheng/alphaos` 私有 GitHub 仓库用于合作；它不代替区域赛指定平台的代码托管与赛题提交。队伍尚未注册，平台地址与队伍编号暂留空，登记在 config/project.json。

[区域赛公开说明](sources/region-introduction-20261019.md) 要求提交源代码和设计实现文档，列出的提交日期为 2026-12-27；最终时刻及更新以对应赛题平台为准。

## 项目接口与待补项

| 内容 | 当前状态 |
|---|---|
| 完整源码、注释、构建辅助文件 | 已纳入提交目录 |
| `make all` | 生成双架构内核；RV 为 raw、LA 为 ELF；首次准备 vendor 需网络 |
| LoongArch `kernel-la` | release 和用户态工作流通过；双架构各连续 3 次 |
| 开发 Dockerfile | 已提供；未完成容器构建验证，不称作官方评测镜像 |
| 设计实现文档 | [架构与研究](03-architecture-and-research.md) 记录当前设计分析；最终报告尚未完成 |
| 平台仓库、提交回执、成绩 | 注册后完成；当前 NOT_RUN |
| 演示材料、最终开源许可证 | 后续按团队决定和平台要求完善 |

`make all`、`kernel-rv`/`kernel-la` 接口同时参考了全国赛官方 runner 的 `kernel/prework.py` 和 `kernel/run.py`；区域赛完整评测环境尚待登录平台后核对，不能由报名提交操作指南推断工具链版本。

## 测试资源

`make prepare-tests` 下载 [资源锁文件](../tests/resources.lock.json) 中的精确提交，并核验归档 SHA256，放在 `tests/external/upstream/runner` 与 `suite`。这些外部源码不进入作品 Git 历史，新机器可按锁文件恢复。

- runner：oscomp/autotest-for-oskernel，main，`d1bb3a3c4b27274e196a2648518525c1a304e339`。
- suite：oscomp/testsuits-for-oskernel，pre-2025，`8b58dd16d26d30f7c74d48d5832d870d3051b703`。
- runner 当前 README 的参考容器为 `zhouzhouyi/os-contest:20260510`，测试盘 release 为 `pre-20250615`。本轮只准备源码，未下载大型测试盘、未拉取容器，也未运行该 runner。

以上是全国赛/历史兼容参考，不标记为已经确认的区域赛测试版本。此套件包含 Basic、BusyBox、libc、LTP 等工作负载；AlphaOS 已通过双架构各 3 次 BusyBox 最小工作流，但尚未运行上述完整测例套件。`make test` 验证宿主算法和双架构编译，`make smoke ARCH=riscv64` 执行真实用户态冒烟；`make official` 明确返回 NOT_RUN、退出码 2。

正式接入时应固定区域赛 runner、镜像、容器 digest、架构、启动参数、超时和判分方法，再更新 tests/official/status.json。不得以参考 OS 的结果、预制输出或测试组标志代替 AlphaOS 的实际执行。

## 原创与参考记录

已迁入固定 Chronix 基线，来源、精确提交、许可证及修改统一登记在 [THIRD_PARTY](../THIRD_PARTY.md)，不依赖外层参考目录；新引用继续保留原声明。

| 来源 | 版本 | 使用范围 | 修改与许可说明 |
|---|---|---|---|
| oscomp 官方 runner / 测例源码 | 见资源锁文件 | 独立评测参考，未链接进内核 | 外部下载目录保留原内容，未作为自有源码提交 |

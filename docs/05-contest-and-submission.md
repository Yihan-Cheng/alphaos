# 05 · 比赛与提交

更新于 2026-11-28。作品 AlphaOS，目标为 2026 中西部与华南区域赛 OS 内核实现赛道。本次已按负责人决定将 5.4 合入主线，完整测试和正式平台验收继续推进。

## 开发、评测与提交仓库

- **开发主仓库**：[GitHub Yihan-Cheng/alphaos](https://github.com/Yihan-Cheng/alphaos)。所有开发、代码评审和版本管理在此进行；本机 `ours/alphaos`。
- **希冀提交仓库**：[oskernel2026-alphaos](https://gitlab.eduxiji.net/T2026106999913040/oskernel2026-alphaos)。用户于 11/29 确认已创建；命名空间为 `T2026106999913040`。本次公开访问重定向登录页，尚未验证访问权限、默认分支、已有文件和平台测试结果，不再表述为“队伍仓库尚未建立”。
- `config/project.json` 登记上述来源；报名表完成状态、正式队伍编号字段和赛题提交状态仍需平台回执确认，不能仅由 URL 推断全部手续完成。
- 后续交付为开发仓库的明确候选提交同步到希冀，并记录 GitHub SHA、希冀 SHA/源树对应、产物 SHA、平台作业号与报告。先读取已有分支再制定同步方式，不覆盖平台仓库的独立内容；本机已添加contest远端并提供受控同步命令；11/30用户重新认证后已核实读取成功，首次候选将同步main。每次推送与平台评测以回执为准。操作见 [02 同步流程](02-build-and-test.md#希冀仓库同步2026-11-29)。

[官方报名及提交指南](sources/kernel-submission-guide.pdf) 与 [来源记录](sources/manifest.json) 保留。指南要求通过平台开通 GitLab，作品 HTTPS 地址填写到赛题提交栏；历史指南不替代最新平台要求。

## 官方测试来源与当前边界

**11/29 用户已提供本届评测说明，确认采用 pre-2025 和 zhouzhouyi/os-contest:20260510。** 本次 `git ls-remote` 核对远端分支仍为本地锁定提交，测试来源疑问已解除。

| 来源 | 已确认内容 | 仍需核实 |
|---|---|---|
| [官方测例](https://github.com/oscomp/testsuits-for-oskernel/tree/pre-2025) | `pre-2025@8b58dd16d26d30f7c74d48d5832d870d3051b703`，与本地一致 | 平台实际测试盘SHA及可能的子集/配置 |
| [工具链和Dockerfile](https://github.com/zhouzhouyi-hub/os-contest-image/) | 用户指定来源；当前Dockerfile使用带LA补丁的QEMU 10.0.2，并安装nightly-2025-01-18 | 源码master与指定容器的精确构建对应 |
| 官方容器 | `docker pull zhouzhouyi/os-contest:20260510` | digest和实际工具版本；本次本机Docker daemon未运行，inspect失败，未执行pull或新测试 |
| 本地 runner/judge | `oscomp/autotest-for-oskernel@d1bb3a3c4b27274e196a2648518525c1a304e339` | 用户提供的说明未指定runner提交；平台聚合与权重仍需报告/配置验证 |
| 全国赛 final-2026 | 本轮不作为目标 | 不引入CAgent/BuildStorm作为新增必做题 |

提交入口为[用户提供的赛题页面](https://course.educg.net//pages/contest/contest_submit.jsp?contestID=z0ZUSt-KKQQ&my=false&contestCID=0#contestSubAn)。用户说明在此填写希冀仓库地址后应送测；自动触发的具体行为尚未以平台回执验证。本次网页工具无法读取该页面，未登录、未填表、未触发评测。

`tests/resources.lock.json` 已确认suite分支与容器的区域赛采用关系，同时单列runner/测试盘/截止日的未知项，保留原始源码与压缩包哈希，不将部分确认扩大为完整合同验收。


## 官方资料与提交流程

[内核赛报名及提交指南](sources/kernel-submission-guide.pdf) 由本届区域赛赛事方发放，用户已确认原文件名中的 2024 是命名意外，按本届官方操作指南使用。[来源及 SHA256](sources/manifest.json) 保留原链接和取得时间。

按指南：完成报名、邀请队友；通过希冀平台开通队伍 GitLab；其他成员可取得个人 GitLab 账号并由队伍加入项目；上传代码后，将项目 HTTPS 地址填入赛题提交栏。指南说明该 GitLab 不支持 SSH Key，clone/push 使用 HTTPS。不要把官方资料仓库地址填作作品地址。

`Yihan-Cheng/alphaos` GitHub 仓库用于团队合作，区域赛代码托管与赛题提交使用队伍的希冀 GitLab 项目。本机分支的 origin 指向 GitHub。队伍希冀GitLab地址已登记在config/project.json；正式队伍编号字段仍以平台回执为准。截图右侧选择 GITLAB，输入框只填队伍项目的 HTTPS 仓库地址。

[区域赛公开说明](sources/region-introduction-20261019.md) 要求提交源代码和设计实现文档。11 月 30 日是既有冲刺目标，当前验收状态和剩余工作见 01。

## 11/30 用户补充的完整提交说明

已明确：根目录make all生成ELF格式kernel-rv/kernel-la；只提交第三方依赖源码并同内核编译；平台过滤全部隐藏文件/目录，构建必须从非隐藏路径恢复必要配置；单EXT4原盘无分区表，自动扫描并串行执行*_testcode.sh，保留原组标记，结束后关机。HTTPS仓库URL直接填提交框，不支持SSH，阶段截止前公开项目。仓库公开状态和平台评测触发由团队按官方要求操作，不根据本地push推断已公开或已评分。

说明中9.2.1为示例版本，指定20260510镜像实际QEMU10.0.2；本轮以指定镜像为准。题面LA示例的virtio-blk-pci不能接virtio-mmio总线，本地按该设备默认PCI总线启动，明确记录实际命令，等待平台回执核对实际参数。本轮仅运行普通公开测例及读取公开judge，不对评测机做逆向分析。

## 项目接口与赛题规范

下表结合用户提供的希冀题面和公开初赛资料。题面指定 `zhouzhouyi/os-contest:20260510`，链接用例分支 `pre-2025`，示例 QEMU 版本为 9.2.1。本机该镜像的两套 QEMU 实际均为 10.0.2。照抄题面的 LoongArch PCI 设备与 MMIO 总线组合会在启动前报错，本机用默认 PCI 总线。线上实际超时、参数取值、用例盘哈希及权重未取得。[公开初赛指南](https://github.com/oscomp/testsuits-for-oskernel/blob/pre-2025/README.md) · 本机复评（开发机历史记录：`tests/results/20261124-stage54-contest-replay/README.md`）

| 规范项 | 官方要求 | AlphaOS 适配实现与状态 |
|---|---|---|
| 构建命令 | 根目录 `make all` | 从过滤隐藏项的源码离线构建了 RV64、LA64 两个 ELF。默认关闭 SMP，多核对照显式设置 `ALPHAOS_SMP=1`。 |
| 内核文件名 | `kernel-rv` 与 `kernel-la` | 根目录构建输出直接生成 `kernel-rv` 与 `kernel-la`；已支持 |
| 辅助镜像 | 可从编译结果提供 `disk.img` | 备用比赛 init 嵌入两个内核，公开盘单盘启动已经验证。 |
| 评测磁盘挂载 | ext4 块设备 | 5.4 双架构均挂载了 `pre-20250615` 的原始发布盘。QEMU 10.0.2 的 LA64 设备使用 PCI 总线。 |
| 测例自动运行 | 主动查找并串行执行测试脚本 | 公开盘根目录提供 `/musl` 与 `/glibc`。11 月 24 日旧构建启动 0 组。11 月 25 日工作树在无磁盘 init 时启用内置 PID 1，双架构已从原公开盘自动启动多个测例组。 |
| 屏幕输出规范 | 生成测试组起止标记 | 公开盘脚本负责打印组标记，按原始串口输出回放公开评分器。各组分数及中途停止的位置见本机验收报告。 |
| 自动退出关机 | 跑完测例后主动关机 | 旧版 `f5d2b14` 的 44 个非 LTP 独立组合自然关机；原盘各完成前 8 组，在 LTP 开头停止采集。最新版 `95de0e8` 已完成 12 组受影响回归；完整 LTP 仍待验收。[当前实测](01-progress-and-plan.md#当前进度与下一步) |

## 12 组官方评测套件与高分攻坚矩阵

下表是基于 `pre-2025` 的 12 组历史程序的攻坚目标。每项最新实测见 [进度与计划](01-progress-and-plan.md#当前进度与下一步)。

| 梯队 / 分类 | 测例套件名称 | 考查重点与系统要求 | 目标得分策略（11/11—11/30 冲刺） |
|---|---|---|---|
| **第一梯队：基础必得满分项** | `basic` | 基础系统调用（fork, wait, execve, brk, pipe, read, write 等） | **100% 满分必拿**（11/11—11/15 第一阶段完成） |
| | `busybox` | 基础 Shell 脚本解析与标准命令执行（ls, cat, echo, sh 等） | **100% 满分必拿**（打通自动扫描与串行执行） |
| **第二梯队：语言与标准库高分项** | `libc-test` | musl-libc 综合 API、数学、字符串、线程、errno 边界与动态内存 | **冲刺 85%+ 通过率**（11/16—11/20 第二阶段完成） |
| | `lua` | Lua 5.3 动态语言解释器、动态堆分配与递归调用 | **完全跑通官方动态脚本** |
| **第三梯队：综合性能与吞吐拔高项** | `iozone` | 文件读/写/重写/随机读写吞吐（Throughput） | **调优 Ext4 读写缓存批处理，提升吞吐 30%+**（第三阶段） |
| | `UnixBench` | 综合算力、上下文切换、进程创建、管道吞吐 | **核心跑分项无死锁、稳定高分** |
| | `libc-bench` | 基础 C 库函数执行耗时与微基准性能 | **优化内存与字符串操作效率** |
| | `lmbench` | 微基准：系统调用开销、上下文切换延迟、内存拷贝延迟 | **深度优化 Trap Entry 与寄存器恢复路径** |
| **第四梯队：网络、实时与综合压力** | `iperf` / `netperf` | VirtIO-Net 网络协议栈吞吐与网络延迟 | **打通基础 Socket API 并跑出有效带宽**（第四阶段） |
| | `cyclictest` | 实时调度延迟（rt-tests）与中断响应抖动 | **优化时钟中断与内核抢占** |
| | `LTP` | Linux Test Project 大型系统调用与并发边界压力 | **精选高分项重点突破，确保高压无 Panic/泄漏** |

## 测试资源与一键评测

从仓库根目录使用实际 Makefile 入口，前置环境和命令见 [02](02-build-and-test.md#队友接手检查)。

| 目的 | 命令 |
|---|---|
| 双架构构建 | `make all` |
| 算法测试与双架构构建 | `make test` |
| QEMU 启动与基本文件操作 | `make smoke ARCH=riscv64`，另一架构使用 `loongarch64` |
| 查看正式评测适配状态 | `make official-check` |
| 已配置的正式评测入口 | `make official` |

比赛容器的启动示例见 02。正式评测入口需要队伍配置与对应测试资源。所有结果保留真实串口、内核版本与运行参数，按实际执行到的位置报告。

## 原创与参考记录

已迁入固定 Chronix 基线，来源、精确提交、许可证及修改统一登记在 [THIRD_PARTY](../THIRD_PARTY.md)，不依赖外层参考目录；新引用继续保留原声明。

| 来源 | 版本 | 使用范围 | 修改与许可说明 |
|---|---|---|---|
| oscomp 官方 runner / 测例源码 | 见资源锁文件与 pre-2025 | 独立评测参考，未链接进内核 | 外部下载目录保留原内容，未作为自有源码提交 |

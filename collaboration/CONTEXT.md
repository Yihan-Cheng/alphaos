# 共享上下文

更新：2026-10-26。当前能力以 [STATUS](STATUS.md) 为准，日程以 [执行表](schedules/2026-10-26-baseline-takeover.md) 为准；过程和原始证据见 [交接](handoffs/)，不在本页重复日志。

- 作品 AlphaOS，Cargo/仓库名 alphaos，参加 2026 中西部与华南区域赛 OS 内核实现；身份来源 config/project.json。
- 固定 Chronix `413b2c0f774c3e88f426ae7a1024cabcdc1a821c` 为代码基线，StarryX 为架构参考，目标 RV64 / LA64。来源与归属见 THIRD_PARTY.md，不继承上游成绩。
- 固定 nightly-2025-01-18。根 alphaos 包保留宿主算法；主内核在 os/，HAL 在 hal/。旧启动骨架可从基础 HEAD 与 TAKE-01 快照恢复。
- 工程在本 Git 仓库独立开发；禁止父目录同步覆盖，不引入外层 Cargo path。临时导出、空 Cargo 缓存的双架构构建已通过；现已改为 third_party/lwext4_rust C 源码构建，使用固定来源/哈希的双架构 musl 工具链；不链接 vendor 内预编译库。
- 运行资源按 tests/runtime.lock.json 固定。历史镜像只作本地兼容验证，权威 URL 未知；RV 固件显式指定 OpenSBI，LA 省略 -bios，ELF 链接到 QEMU 高端 RAM（物理 0x90000000）。测试盘由历史父盘加源码构建的双架构 initproc 派生，固定时间制盘并核验哈希。snapshot 保护原盘，日志结果与退出码都需检查。
- 用户态冒烟验证实际命令、文件内容、子 shell 退出状态和父 shell 存活，不以 QEMU 返回 0 单独判断成功；QMP 只在全部检查完成后退出宿主 QEMU。
- 用户要求简洁清晰：当前操作只维护 docs/development.md，当前缺口只维护 docs/known-issues.md；旧方案在 docs/archive/，机器来源锁/阶段 JSON 在 docs/baseline/。不重复粘贴完整操作手册到每份交接。
- 每份新日志/交接仍须有短“执行区域”：终端、cd 路径、命令、预期输出/退出码及证据位置；预期与实测分开，原始输出不改写。
- 队伍未注册，team_id/平台地址未补；全国赛与历史资源不能当作区域赛正式配置。用户确认官方操作指南文件名的 2024 是命名意外，按本届指南使用。
- 根 GPL v3 与第三方原声明保留；C extent/xattr 明确 v2-or-later；Rust wrapper 的 GPL-2.0 后续版本授权及 musl 片段归属仍待确认，见 docs/license-review.md，不擅自统一许可。
- Git 中提交并被另一端取得才算同步。快照、镜像与 tests/results 被忽略，跨端要另传并核验；聊天和账户订阅不提供共享状态。

- 2026-10-26 提前完成阶段 2：RV/LA 各连续 3 次真实工作流通过，make accept-boot 统一构建/执行/汇总；派生盘两次生成一致，异目录复现和最终证据见阶段交接。11/01 机动项完成复核，当时遗留的 C 工具链已在后续补强；镜像上游/正式平台等继续按已知问题跟进，不混同于已通过的本地验收。

- 补强：增加分组 ABI、有限压力、独立盘跨启动 fsync 持久化与双核重复实验；正式配置/实板由用户后补，保持 NOT_RUN。最终实测见 docs/baseline/closeout-results.json，旧失败原样保留。

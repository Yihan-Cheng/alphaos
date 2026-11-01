# 架构与实现状态

目标：RISC-V64 / LoongArch64。2026-10-26 已迁入固定 Chronix 主基线（提前完成 10/27 TAKE-02）；双架构 release 编译通过。两架构最小用户态工作流均已连续 3 次通过，更完整 syscall 语义仍待实测。参见 [基线决策](baseline.md) 与 [开发与验证](../../../02-build-and-test.md)。

调用方向：HAL 启动 → 内核初始化 → 内存/设备/文件系统 → 初始任务与异步执行器 → 用户程序与 syscall。

- `hal/`：两架构入口、地址/页表、异常、指令、板级/串口组件。
- `os/src/mm/`、`task/`、`executor/`、`processor/`：虚拟内存、进程及异步任务运行。
- `os/src/fs/`、`devices/`、`drivers/`、`net/`：文件对象、设备与网络。
- `os/src/syscall/`、`signal/`、`ipc/`、`sync/`：系统调用、信号和同步。
- `utils/`：range-map 与 segment-tree；`user/`、`attach/`、`etc/`：用户程序与制盘输入。
- 根 `src/` 只保留原 AlphaOS 的宿主页对齐算法及测试。旧 RV64 自检启动骨架已移出活动构建，可由历史 HEAD 恢复。

主内核是 Chronix 派生实现，来源与修改见 [THIRD_PARTY](../../../../THIRD_PARTY.md)。构建不引用外层 references/shared Cargo path。当前已验证双架构编译、宿主算法和两架构各 3 次 BusyBox 最小工作流；新内核完整串口与逐项结果见 STATUS，原骨架日志仅作历史证据。

LA64 QEMU 高端 RAM 从物理 0x90000000 开始，链接虚拟基址为 0x9000000090000000。测试盘由历史父镜像加源码构建的双架构 initproc 派生；资源与配方按运行锁核验。

阶段 3 详细现状：见 [模块、状态所有权与关键调用链](../../../03-architecture-and-research.md)；该分析不代表新核心方案已接受。

# AlphaOS

## 文件结构

| 路径 | 内容 |
|---|---|
| `src/` | 内核源码；`arch/` 为架构代码，`mm/` 为内存算法 |
| `design/` | 架构、接口、算法与数据结构设计 |
| `tests/` | 单元测试、启动冒烟、正式适配状态、外部测试资源锁文件 |
| `automation/` | 构建、运行、测试、结构检查与交接工具 |
| `docs/` | 参赛提交说明、设计报告与官方资料来源 |
| `collaboration/` | 共享进度、任务认领、日程、上下文、提示词与交接记录 |
| `config/project.json` | 项目身份及参赛信息 |
| `AGENTS.md` | 协作者和 AI 助手的工作约定 |
| `Dockerfile` | 开发环境配方，尚未验证容器构建 |

## 运行说明

需要 Linux / WSL、Rust 1.98.1、`riscv64gc-unknown-none-elf` target、Make、Python 3、QEMU RISC-V 和 OpenSBI。在仓库根目录执行：

```bash
make all            # 编译，生成 kernel-rv（RISC-V ELF）
make test           # 宿主单元测试 + QEMU 启动、自检、关机测试
make run            # 启动；当前自检后自动关机，无交互 Shell
make check          # 检查项目结构、命名和文档链接
make prepare-tests  # 按锁文件获取外部参考测例源码，不执行评测
make official       # 正式评测尚未接入，返回 NOT_RUN（退出码 2）
make handoff        # 生成协作快照，不执行测试
```

脚本默认使用 stable 工具链并检查确切版本；若安装了版本工具链，可设置 `RUSTUP_TOOLCHAIN=1.98.1`。必要时用 `KERNEL_QEMU_RV` 指定 QEMU 路径。

正常冒烟输出 `AlphaOS`、`KERNEL_BOOT_OK`、`KERNEL_SELFTEST_OK`、`KERNEL_SHUTDOWN_OK`，QEMU 退出码为 0；记录在 `tests/results/<时间戳>/`。卡住时按 Ctrl+A，松开，再按 X 退出。

当前仅实现 RISC-V64 启动骨架，尚无用户态、调度、文件系统、系统调用和 LoongArch。外部测例仅作兼容参考；详情见 [提交与测试说明](docs/contest.md)。合作前阅读 [协作入口](collaboration/README.md)。

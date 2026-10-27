# 开发与验证

## 执行区域

Linux / WSL，Bash；本机工作目录如下，其他克隆请替换路径。

```bash
cd /home/yihan/workspace/kernel-contest/ours/alphaos
```

预期退出 0。所有下列命令均从此目录执行，实际日志保存于 `tests/results/`，不提交 Git。

## 1. 环境与依赖（首次）

需要 Make、Python 3.12+、Rustup、curl、tar/xz、CMake、Make 和两架构 QEMU（本机 x86_64 Linux）。固定 Rust 工具链：

```bash
rustup toolchain install nightly-2025-01-18 --profile minimal
rustup target add --toolchain nightly-2025-01-18 riscv64gc-unknown-none-elf loongarch64-unknown-none
rustup component add --toolchain nightly-2025-01-18 rust-src llvm-tools
cargo +nightly-2025-01-18 install --version 0.2.0 --locked cargo-binutils
make prepare-baseline
make prepare-native
```

预期退出 0；最后出现 `PASS: verified and prepared vendor` 或 `PASS: vendor already prepared from`。脚本检验 rustc `1.86.0-nightly (6067b3631 2025-01-17)`。若外部设置了 stable 的 `RUSTUP_TOOLCHAIN`，先取消该变量。

首次从固定 Chronix commit 下载 vendor，SHA-256 为 `86e0824c2275927f287747299f723283dad4a67e50742da67b4fd591c60a68ed`。之后编译 `--locked --offline`；下载失败时可用同哈希包：`python3 automation/prepare_baseline.py --archive /实际路径/vendor.tar.xz`。

## 2. 构建与日常检查

```bash
make test
make check
```

预期均退出 0：`3 passed; 0 failed`、`PASS: riscv64 kernel-rv`、`PASS: loongarch64 kernel-la`，以及结构检查 `PASS`。warning 保留在输出中。`make test` 包含宿主算法测试与双架构编译，用户态冒烟另行运行。

| 单独操作 | 命令 / 产物 |
|---|---|
| RV64 release | `make kernel-rv` → 根目录 `kernel-rv`，raw binary |
| LA64 release | `make kernel-la` → 根目录 `kernel-la`，ELF |
| 干净离线重建 | `python3 automation/verify_clean.py --archive .cache/chronix-vendor.tar.xz` |

上述成功退出码为 0；干净重建输出 `PASS: clean dual-architecture build`。调试 ELF 在 `target/baseline/<target>/release/alphaos-kernel`。默认 `net` 开、autotest/SMP 关；C 库由 third_party/lwext4_rust 的 C 源码构建；两架构 musl GCC 包的版本、来源与哈希固定在 config/native-toolchains.lock.json，缓存位于 .cache/native。首次下载需联网；ALPHAOS_OFFLINE=1 只用已核验缓存。

干净重建导出当前源码到临时目录，使用空 Cargo 缓存/target 和核验过的 archive；完成后删除临时目录，证据留在本仓库。离线模式仅传入已锁定 vendor/native archives，不带旧 C 库和 target；允许复用 Rust 工具链，不代表容器或逐字节重现。

## 3. 运行资源（首次）

QEMU 二进制、RV OpenSBI、父镜像及派生测试盘的版本/哈希固定在 [运行锁](../tests/runtime.lock.json)。当前电脑按以下命令导入已有镜像；其他电脑先取得相同文件并替换 `IMAGE` 路径。

```bash
make prepare-runtime IMAGE=/home/yihan/workspace/kernel-contest/shared/images/chronix-historical.img
make check-runtime
```

预期退出 0，先出现 `PASS: derived runtime image`，再出现 `PASS: runtime image, firmware and both QEMU binaries match lock`。另需 e2fsprogs/debugfs；脚本从源码构建两架构 initproc 和静态 ABI probe，用固定 UTC 时间写入父盘副本并读回核验。父盘不变；派生盘 `.cache/runtime/alphaos-smoke.img` 的 SHA-256 为 `52fab879a1fdd79081fcd6952f571843098d510b42e402e2ffe230ef183f4a79`。已持有相同派生盘时也可直接传入 IMAGE 导入。

镜像/固件均在仓库 `.cache/runtime/`；原历史父盘 SHA-256 为 `f9a17b7a166b51f19e750a69b399fe96c2e38db518b4ce232163fbf5b624dde3`，缺 LA initproc，不直接用于当前验收。父盘或已锁定派生盘跨端需另传，均不是区域赛正式镜像。

## 4. 用户态冒烟

```bash
make smoke ARCH=riscv64
make smoke ARCH=loongarch64
```

预期均退出 0：`PASS: user-mode smoke riscv64` / `loongarch64`。命令先构建本架构，再实际启动 QEMU，验证：

- 进入 BusyBox，`echo`、`pwd`、`ls` 输出正确。
- 在 guest `/home` 的 ext4 目录创建文件，写入、读取、追加、再读并删除。
- 子 shell 输出正确且返回 7；父 shell 能继续运行。

默认启动超时 30 秒、每步 15 秒；检测 panic、提前退出和输出错误。所有步骤通过后用 QMP 请求 QEMU 退出；不会只依据 QEMU 退出码判 PASS。两个磁盘设备使用各自 snapshot 层，运行后校验锁定原盘未改变。

完整阶段验收：

```bash
make accept-boot
```

预期退出 0：`PASS: dual-architecture boot acceptance (3/3 each)`。它先运行 make test，再从零开始为每架构连续执行 3 次，任一次失败即整体失败，不复用旧日志；检查源码/内核/运行配置一致、每次独立 snapshot 和原盘不变。当前两架构各 3 次已通过；更完整 syscall、持久化、SMP 或正式测例不在覆盖范围。

其他诊断：`make run-plan ARCH=riscv64` 只打印运行命令；`python3 automation/runtime_preflight.py` 只暂停 CPU 检查资源加载；`make run ARCH=riscv64` 用于手动交互，均不能代替自动冒烟结果。

## 5. 查看结果

```bash
ls -dt tests/results/*-smoke-riscv64 | head -n 1
```

预期打印最新记录目录。每次自动检查目录均附执行说明，主要文件如下：

| 文件 | 内容 |
|---|---|
| `serial.log` | 完整真实串口输出 |
| `commands.json` | 实际发送命令、预期输出和逐项结果 |
| `result.json` | 状态、哈希、超时/失败原因和 QEMU 退出方式 |

阶段汇总位于 `tests/results/<UTC>-boot-accept/result.json`，列出六次实际目录；最新已验收摘要见 [阶段结果](baseline/stage2-results.json)。

构建、干净重建和暂停加载记录分别使用 `*-build-<arch>`、`*-clean`、`*-runtime-preflight` 后缀；完整终端输出需要时用 `set -o pipefail` 后配合 `tee` 保存。

当前任务看 [STATUS](../collaboration/STATUS.md)，后续安排看 [日程](../collaboration/schedules/2026-10-26-baseline-takeover.md)，未解决项看 [已知问题](known-issues.md)。来源与许可看 [THIRD_PARTY](../THIRD_PARTY.md)；早期操作说明仅在 [历史归档](archive/README.md) 保留。

## 6. 扩展验证与待接入项

从本页执行区域运行：

```bash
make check-native
make validate-runtime MODE=all
make official-check
make license-check
```

`check-native` 删除生成的 C 库后重建两架构并检查目标 ELF，成功退出 0。`validate-runtime` 分别执行单核 ABI/有限压力、独立测试盘的跨启动写入+fsync/读回，以及每架构 3 次双核测试；成功退出 0，失败汇总 PARTIAL（make 退出 2），最后恢复默认单核内核。可将 MODE 改为 extended、persistence 或 smp。结果在 `tests/results/<UTC>-validation/`；这些测试不证明完整 syscall、长时压力、掉电恢复或实板正确性。

正式配置可后补：复制 `config/regional-evaluation.example.json` 为被忽略的 `config/regional-evaluation.local.json`，取得平台资料后填写，不放密码。`official-check` 当前应报告 NOT_READY、退出 2，仅检查准备程度，正式结果仍 NOT_RUN。完整配置也须实现平台适配后才算正式评测。

`license-check` 当前应报告 NEEDS_REVIEW、退出 2；详见 [许可核对](license-review.md)。最新结论与原始证据索引见 [补强结果](baseline/closeout-results.json)。

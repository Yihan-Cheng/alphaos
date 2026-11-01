# TAKE-02：双架构开发工程与构建入口

## 执行区域

终端：本机 Linux / WSL 的 Bash。前置条件：已安装本文的 nightly 工具链、两个 target 和 cargo-binutils；首次准备依赖需要网络。其他克隆将下面的路径替换为实际仓库根目录。

```bash
cd /home/yihan/workspace/kernel-contest/ours/alphaos
make prepare-baseline
make test
make check
ls -lh kernel-rv kernel-la
```

预期结果（以下是判定标记，时间戳、耗时和产物大小可变化）：

| 命令 | 预期关键输出 | 退出码 |
|---|---|---|
| `make prepare-baseline` | `PASS: verified and prepared vendor` 或 `PASS: vendor already prepared from` | 0 |
| `make test` | `3 passed; 0 failed`；`PASS: riscv64 kernel-rv`；`PASS: loongarch64 kernel-la` | 0 |
| `make check` | `PASS: AlphaOS structure, identity, JSON and local document links` | 0 |
| `ls -lh kernel-rv kernel-la` | 两个非空文件 | 0 |

上游编译 warning 可以出现，需同时确认命令成功退出和关键标记齐全。`make test` 检查宿主算法和内核构建，用户态运行尚未验证。

产物位于工作目录下 `kernel-rv`、`kernel-la`；每次构建结果位于 `tests/results/<UTC>-build-riscv64/result.json` 与 `tests/results/<UTC>-build-loongarch64/result.json`。查看最新一次各架构记录：

```bash
ls -dt tests/results/*-build-riscv64 tests/results/*-build-loongarch64 | head -n 2
```

此前 TAKE-02 的原始命令日志在 `/home/yihan/workspace/kernel-contest/ours/alphaos/tests/results/20261026T031911Z-take02/`，可以运行：

```bash
cat tests/results/20261026T031911Z-take02/test-final.log
```

重新运行不会自动写入上述历史日志；如需保存本次完整终端输出，可在同一 Bash 终端执行：

```bash
mkdir -p tests/results/manual
set -o pipefail
make test 2>&1 | tee "tests/results/manual/test-$(date +%Y%m%dT%H%M%S).log"
```

预期退出码 0；完整输出保存在 `tests/results/manual/`，文件名按本机时间生成。构建结果 JSON 仍使用 UTC 时间戳。


计划日期 2026-10-27；实际执行 2026-10-26（Asia/Shanghai，按用户要求提前执行）。源码基础 HEAD `d2f262b1610b0f77df785b8f3b8f23b562912049`，本轮工作树未提交。来源为 Chronix `413b2c0f774c3e88f426ae7a1024cabcdc1a821c`；[修改归属](../../../THIRD_PARTY.md)、[原骨架恢复](takeover-2026-10-26.md)、[来源锁](../../baseline/chronix-source-lock.json)。

## 环境准备

Linux/WSL x86_64，Python 3.12+（tar 安全解压 filter）、Make、Rustup；内核依赖准备需要 HTTPS 证书。使用固定工具链：

```bash
rustup toolchain install nightly-2025-01-18 --profile minimal
rustup target add --toolchain nightly-2025-01-18 riscv64gc-unknown-none-elf loongarch64-unknown-none
rustup component add --toolchain nightly-2025-01-18 rust-src llvm-tools
cargo +nightly-2025-01-18 install --version 0.2.0 --locked cargo-binutils
make prepare-baseline
make all
make test
make check
```

脚本检验 rustc `1.86.0-nightly (6067b3631 2025-01-17)`，Cargo 为 `1.86.0-nightly (088d49608 2025-01-10)`。若进程设置了 stable 的 `RUSTUP_TOOLCHAIN`，先 `unset RUSTUP_TOOLCHAIN`。rustfmt/clippy 按需安装，不是编译所需组件。开发 Dockerfile 已更新 nightly 与目标，容器构建本轮未验证。

`make prepare-baseline` 从固定 SHA 的 raw.githubusercontent.com 地址下载 `vendor.tar.xz` 到 `.cache/chronix-vendor.tar.xz`，核对 SHA-256 后安全解压到仓库内 vendor。也可 `python3 automation/prepare_baseline.py --archive /path/to/vendor.tar.xz` 使用经相同哈希核验的本地包；不是必需的外层路径。准备成功后不重复删除 vendor；已有不匹配目录会拒绝覆盖。

依赖不通过外层 references/shared Cargo path 或个人 Git 缓存取得。Cargo.lock 的全部 114 个外部包 source/version/checksum 与上游一致；变化仅为本地包改名和新增宿主 alphaos 包。网络用于准备工具链/依赖，内核编译固定 `--locked --offline`。

## 编译与产物

| 命令 | target | 根目录交付物 | 保留调试产物 |
|---|---|---|---|
| `make kernel-rv` | riscv64gc-unknown-none-elf | `kernel-rv`：raw binary | `target/baseline/riscv64gc-unknown-none-elf/release/alphaos-kernel`：ELF |
| `make kernel-la` | loongarch64-unknown-none | `kernel-la`：ELF | `target/baseline/loongarch64-unknown-none/release/alphaos-kernel`：同一 ELF |
| `make all` | 两者 | 两个产物 | 按 target 分离 |

默认 release、`net` 开启、`autotest`/SMP/VF2 关闭。内核包名 alphaos-kernel，根 alphaos 包只用于宿主算法库。`make test` 在显式 host target 上运行 3 项 memory_contract 测试，再构建两架构并校验 ELF64/机器号。它不表示用户态已通过。构建记录自动落入 `tests/results/<UTC>-build-<arch>/result.json`，含源码摘要、工具版本、flags、ELF/交付物与原生库哈希及虚拟入口。

每个内核由 build.rs 选择原始 `os/src/linker-<arch>-qemu.ld`，不再覆盖公共 linker.ld。RV64 原链接基址 `0xffffffc080200000`，raw 交给 QEMU/OpenSBI 加载；LA64 原链接基址 `0x9000000080000000`，交付 ELF 由 QEMU 解析。TAKE-01 原方案沿用 mk/kernel.mk 的 LA `0x1c000000` 变量，该变量未用于实际链接，不能据此设置新加载地址；以保留的 linker 和实际 ELF 为准。固件/加载运行验收留 TAKE-03/BOOT-LA。

`RUSTFLAGS` 由构建脚本固定 frame pointers，LA 额外禁用 lsx/lasx。IP/GATEWAY 默认沿用基线，构建记录保存实际值。用户程序使用独立按架构链接脚本；可在准备后 `make -C user ARCH=riscv64` / `loongarch64`，本轮只要求内核编译，用户程序未编译/运行。

## 验证边界

vendor 自带 `liblwext4-riscv64.a` 和 `liblwext4-loongarch64.a`；本轮使用这些固定原生库构建，未从 C 源码重建。C 源码重建需要对应 musl GCC/sysroot、CMake、Clang/libclang，准备与重建检查仍属 TAKE-03。依赖声明与版权记录按原文保留，不把所有依赖许可证改成根 GPL v3。

`make run ARCH=...` 使用两个显式传入的 raw 镜像（`ALPHAOS_TEST_DISK` / `ALPHAOS_DATA_DISK`）、单核、QEMU snapshot，不制盘或 sudo mount。镜像来源/哈希、LA 固件及运行参数尚需 TAKE-03 固定；本轮未启动新内核。`make smoke` 返回 NOT_RUN/2，防止误用原骨架自检标记；正式评测入口也仍为 NOT_RUN/2。

本轮真实构建及验收结果见 [TAKE-02 交接](../process/collaboration/handoffs/2026-10-26-Codex-TAKE-02.md)。干净目录重建与启动验收按后续日程执行，不能继承参考仓库的历史构建或 BusyBox 结果。

## 本轮验收结果

状态 PASS：两架构 release、make test（3 项宿主测试 + 双架构构建）、make check 通过。实际产物大小、哈希与源码摘要见 [机器结果](../../baseline/take02-results.json)；原始命令日志保存在 `tests/results/20261026T031911Z-take02/`。当前不是用户态运行验收。

## TAKE-03 后续更新

干净目录重建与运行资源已检查，见 [10/28 重现说明](reproducibility.md)。运行入口现使用 tests/runtime.lock.json，先准备仓库 .cache/runtime/ 的锁定镜像和固件；未设置磁盘变量时使用该默认镜像的两个独立 snapshot 设备。本文 TAKE-02 时点的“资源尚需固定”已由 TAKE-03 更新；C 库源码重建仍为 GAP，内核/用户态运行仍待 BOOT 验收。

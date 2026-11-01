# TAKE-03：干净重建、离线依赖与运行资源

## 执行区域

终端：本机 Linux / WSL，Bash。前置条件：按 [构建说明](build.md) 安装固定 nightly、两个 target、cargo-binutils 0.2.0；Make、Python 3.12+、两架构 QEMU 8.2.2 可用。首次 vendor 下载需网络；已下载的包可离线复用。

```bash
cd /home/yihan/workspace/kernel-contest/ours/alphaos
make prepare-baseline
python3 automation/verify_clean.py --archive .cache/chronix-vendor.tar.xz
make test
make check
```

| 命令 | 预期输出 | 退出码 |
|---|---|---|
| `make prepare-baseline` | `PASS: verified and prepared vendor` 或 `PASS: vendor already prepared from` | 0 |
| `python3 automation/verify_clean.py --archive .cache/chronix-vendor.tar.xz` | `PASS: clean dual-architecture build` | 0 |
| `make test` | `3 passed; 0 failed`，以及两个架构的 `PASS` | 0 |
| `make check` | `PASS: AlphaOS structure, identity, JSON and local document links` | 0 |

干净构建实际目录为脚本创建的 `/tmp/alphaos-clean-*/alphaos`，完成后删除；结果保存在本机仓库 `tests/results/<UTC>-clean/`。查看最新记录：

```bash
ls -dt tests/results/*-clean | head -n 1
```

该目录的 `README.md` 提供执行区域，`result.json` 记录命令/退出码，`source-files.json` 保存导出源码哈希，`prepare.log` / `test.log` 是原始输出，`riscv64.json` / `loongarch64.json` 保存两架构产物证据。临时目录产物不覆盖工作仓库内核；本机 `make test` 更新根目录 `kernel-rv` 和 `kernel-la`。

不使用已有压缩包、直接测试全新下载的入口是 `make verify-clean`。若 HTTPS 失败，查看该次 `prepare.log`，解决网络后重跑；也可按上面的离线命令执行。不要把下载失败算作编译失败或编译通过。

### 准备本机运行资源

当前本机已有历史镜像，以下命令导入仓库忽略目录并核验。其他电脑需提供相同 SHA-256 的镜像文件，将 `IMAGE=` 替换为实际路径；本仓库不假设外层 shared 存在。

```bash
cd /home/yihan/workspace/kernel-contest/ours/alphaos
make prepare-runtime IMAGE=/home/yihan/workspace/kernel-contest/shared/images/chronix-historical.img
make check-runtime
make run-plan ARCH=riscv64
make run-plan ARCH=loongarch64
python3 automation/runtime_preflight.py
```

预期：准备/检查显示 `PASS: runtime image, firmware and both QEMU binaries match lock`、退出 0；run-plan 输出完整 QEMU 命令与 `NOT_RUN` 说明、退出 0，且不启动 QEMU。最后一条显示 `PASS: paused QEMU resource preflight`、退出 0，结果在 `tests/results/<UTC>-runtime-preflight/`。该检查添加 `-S`，CPU 暂停两秒后由脚本终止 QEMU，不执行任何 guest 指令。

导入后的镜像为 `.cache/runtime/chronix-historical.img`，固件为 `.cache/runtime/fw_dynamic.bin`，均只读。prepare-runtime 支持重复执行，但拒绝哈希不同的输入或已有文件。QEMU 版本或二进制哈希不同会拒绝运行，需先核对环境并显式更新锁记录，不能静默换版本。

后续手动启动命令（不是本任务已验收的用户态功能）：

```bash
make run ARCH=riscv64
# 退出 QEMU：按 Ctrl+A，松开，再按 X；结束后再运行另一架构。
make run ARCH=loongarch64
```

预期启动行为在 BOOT-RV/BOOT-LA 验收，不在这里承诺 BusyBox。不要仅凭 QEMU 退出码 0 判断启动通过。每个磁盘设备均使用独立 snapshot 层，同一个只读历史镜像可以分别作为两个设备的 backing；不写回原盘。

### 检查 C 库源码重建

```bash
cd /home/yihan/workspace/kernel-contest/ours/alphaos
make check-native
```

当前默认 PATH 的预期是 `GAP: lwext4 native source rebuild`，make 退出 2；日志 `tests/results/<UTC>-native/` 指出缺少 `riscv64-linux-musl-cc` / `loongarch64-linux-musl-cc` 等完整工具。脚本在独立副本删除所有 `.a` 后实际调用 Make/CMake，正式 vendor 不修改。配置完整且固定的双架构 musl 工具链后，该命令应从源码生成两个库并退出 0。本次 GAP 不表示该源码永远不能编译。

## 实际执行与边界

计划 2026-10-28；实际提前于 2026-10-26（Asia/Shanghai），Codex / main。基础 HEAD `d2f262b1610b0f77df785b8f3b8f23b562912049`，使用当前未提交工作树导出，未伪造新 commit。实际结果见 [交接](../process/collaboration/handoffs/2026-10-26-Codex-TAKE-03.md) 与 [阶段 1 缺口](stage1-gaps.md)。

干净重建仅复制 Git 跟踪文件及非忽略未跟踪文件，不复制 `.git`、vendor、target、Cargo 缓存、旧内核或历史日志。离线模式单独将已核验 archive 放进新目录；新 CARGO_HOME 为空。允许复用安装好的固定 Rustup 工具链和 PATH 工具，不宣称从全新操作系统或容器安装成功。Cargo 编译使用 `--locked --offline`，默认仍链接锁定 vendor 中的预编译 lwext4 库。

“可重现构建”在此指从无构建缓存目录成功产生两架构内核，不是逐字节相同。ELF debug 信息含临时绝对路径，导致大小与哈希可能不同；没有以哈希相等作为通过条件，也没有复用工作目录旧产物。

首次全新下载检查因 HTTPS `UNEXPECTED_EOF_WHILE_READING` 失败，真实日志保留；随后离线 archive 校验、依赖准备和编译通过。锁包 hash 为 `86e0824c2275927f287747299f723283dad4a67e50742da67b4fd591c60a68ed`，固定下载 URL 在 prepare_baseline.py 和 TAKE-01 来源锁中。

## 资源锁与运行配置

[运行资源锁](../../../tests/runtime.lock.json) 记录完整 QEMU 参数模板和资源哈希。

| 资源 | 固定值 / 来源 |
|---|---|
| 本地兼容镜像 | 1 GiB，SHA-256 `f9a17b7a166b51f19e750a69b399fe96c2e38db518b4ce232163fbf5b624dde3` |
| 镜像来源 | 当前工作区已提供的历史 Chronix 镜像；权威上游下载 URL/提交未知，禁止称为区域赛正式镜像 |
| 镜像内容 | debugfs 只读检查包含 `/riscv`、`/loongarch`，不据此声明 ELF ABI 或用户态已验证 |
| 两架构 QEMU | Ubuntu qemu-system-misc `1:8.2.2+ds-0ubuntu1.18`，QEMU 8.2.2；各自 ELF 可执行文件 SHA-256 见锁 |
| RV 固件 | QEMU 发行包自带的 OpenSBI fw_dynamic.bin；SHA-256 `171a91cceeb419d5cf238008c77641a13c4783d2540fec9294b1ba969bfa095d`，显式 `-bios`，不再随默认固件搜索漂移 |
| LA 加载 | 直接加载 kernel-la ELF，省略 `-bios`；当前 QEMU 的 `-bios none` 会查找名为 none 的 ROM 并失败，已修正并保留失败预检查日志 |
| 公共配置 | virt、1 GiB、1 核、nographic、no-reboot、snapshot；两个 virtio 块设备、用户模式网络，不映射宿主端口 |

QEMU 可执行文件哈希并不等于整个宿主动态库/操作系统都冻结；目前不是容器镜像 digest 锁。用户态、SMP、正式评测和实板均保持未验收。

机器汇总及确切证据目录见 [take03-results.json](../../baseline/take03-results.json)。此记录分别保留重建 PASS、C 源码 GAP 和暂停加载检查 PASS，未执行用户态。

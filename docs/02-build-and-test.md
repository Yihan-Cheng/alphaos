# 02 · 编译、运行与测试

需要按阶段执行验收而非查完整手册时，直接进入 [阶段时间线与复现记录](stage-records/README.md)。

## B 线联合候选与抢占复现

WSL 执行目录为 `/home/gbg61/alphaos-b-storage-net/tests/results/b-wave17`，原始输出、版本指纹及命令见本机 README.md。先核对 src 的父链和 combined.bundle，再用 bash new-run 在相邻新目录重建。容器不联网，挂载只读公开盘。原入口跑专项，六组入口只替换临时启动列表。分别核验两套 ELF、脚本状态、关机和判分器条目数。用不同目录保留失败、诊断和重试，禁止拿旧二进制或中断样本补齐新一轮。

按 compare6.py 和 paired.py 复查两轮逐项分数，另查 quality-status.py 的实际接收和测试时长。真实计时和两档固定指令计时分别比较。LA64 首写前停滞可用 watchm 采集同一指令反复被时钟中断的证据，firstwrite 只检查启动进展。切勿将限时采样记作完成。切换 GitHub 单独 B 线时使用 replay-vfour，保留各自的缓冲上限和关闭语义。

## B 线平台对照与整合验证

WSL 执行区为 `/home/gbg61/alphaos-b-storage-net/tests/results/b-platform-1216`，镜像、命令、校验和与原始日志位置见该目录 README.md。先比较 79e69c4 与只改内存操作的 wide，再比较用户提供的 2692708 与基于该提交的独立整合版 join。两个基线分别标记为 map、ahead。编译时核对 os/build.rs 时间戳和实际链接符号，切换分支后若复用 target 必须确认链接参数没有沿用上次构建。核对各自生产入口和六组入口的 SHA256，禁止两类入口混用。

原入口做 guest、原程序固定指令计时和全盘回归。六组入口只改变启动列表，按相同处理器分配交替跑两轮。计时模式分别统计，不跨环境相减。检查每项接收时间、报文数、失败标记、IOzone 父进程统计和最少传输量。平台同步前再次核对 contest/main、工作树、拉取版本和作业历史，按下文希冀同步步骤只做快进。

12/16 独立候选使用原仓库的 automation/submission.py。默认路径 TLS 失败时，仅在该进程内选取可用网卡，保持证书和主机名校验。先读远端并确认目标 SHA，再做 dry-run 和快进。独立副本及具体环境见本机实验目录 README.md。同步回执不提供网页作业状态，不能重复使用已执行过的推送命令代替核对作业。

同步后的对照位于上述目录的 `retry-1797425451`。按 README 中的步骤重建，先核对 safe、ahead 与原指纹。B 线另用 bbase 和 bnew 做双架构回归，按 netstats.py、compare6.py 和 quality-status.py 区分完整脚本、判分、持续时间与接收端统计。不要混用整合版和 B 线的内核。

## B 线系统调用与信号回归

本机执行区为 `/home/gbg61/alphaos-b-storage-net/tests/results/b-syscall-1215/README.md`，环境及原版盘依赖见下节。以 13994ba 为 map，entry 为本批候选。先在独立副本核查 map.sources，再做原入口 make test，检查两架构内核与 entry.sources，六组回放另核对 entry.six。关键验证为同一组参数的文件定位、六参数系统调用和信号中断，包含实时信号排队、临时屏蔽恢复、被打断的绝对与相对睡眠。LTP 专项使用私有盘的原程序和原脚本，在各自 libc 的 PATH 中放入公开盘的六个 exec 辅助程序，确认实际进入子程序后才对照逐项输出。该抽样没有覆盖整盘。双架构信号专项另用下节的私有盘步骤编译 tests/guest/signal_suspend.c，要求在 30 秒内看到 MASK PASS、运行器退出 0 与正常关机，核查实时信号队列与临时掩码。

## B 线存储与网络联合回归

本机 b-path-1215 的第二批按 honor.sources 和 map.sources 逐文件验证构建源，生产入口指纹见对应 .build，限制为六组的测试入口另见 .six。fixed 为暴露 select 回归的中间版。原入口使用只读公开盘、独立辅助盘和 -snapshot。按完整的组起止标记分段调用 d1bb3a3c 判分器，另查 QEMU、runner 和每个网络脚本的退出状态。固定量的 rr.c、rxsig.c、rxign.c 用独立私有盘。IOzone 校准由 clockdisk 提取原脚本、程序和依赖，脚本与程序逐字节比较，使用 -icount 改变客体计时。不同计时条件的分数分别记录。

本机原始日志、内核指纹、分段计时插件、运行脚本及完整复现命令在 `/home/gbg61/alphaos-b-storage-net/tests/results/b-path-1215/README.md`。该目录不入库。在独立副本中用 20260510 离线镜像执行 `make test`，按下文分别编译两架构的私有盘程序。

```bash
set -eu
for arch in riscv64 loongarch64; do
    for test in storage_writeback page_index loopback_progress socket_poll; do
        "$arch-linux-musl-gcc" -static -fno-pie -no-pie -Wall -Wextra -Werror -O2 \
            "tests/guest/$test.c" -o "/tmp/$test-$arch"
    done
done
```

每个测试使用单独的可写 ext4 副本，根目录装对应架构的程序，命名为 /probe，提供 /musl/busybox 和仅含 /probe 的 /musl/local_testcode.sh。存储盘还要预置 /scatter，内容为 24 × 4096 个 0xa5。按生产入口启动且保留写入，要求运行器和 QEMU 退出 0。存储应有 WRITEBACK PASS，关机后用 debugfs 导出 /merged、/scatter、/gap-data，按本机 storage 脚本逐字节比较，长度依次为 73982、98304、49157。页索引应有 INDEX PASS，关机后导出 /cross，按本机 pagetest 对照 393216 字节。网络应有 UDP parallel PASS、recv signal PASS、listener signals PASS、SOCKET_POLL PASS 及原队列和背压成功标记。要求新接收者在没有报文时能被未屏蔽信号唤醒，屏蔽、忽略和默认 SIGCHLD 时仍收到预期字节，监听者还应能接受下一个连接。固定量计时与公开盘的参数区别见下节。

公开盘只读并加 -snapshot，六组回放仅在隔离构建中把入口循环限定为 basic、busybox、lua、iozone、netperf、iperf。整盘使用 make test 产出的原入口内核。逐架构核对内核哈希、组起止、脚本状态和原判分器 JSON，另看接收端时长、报文计数及 IOzone 的 Parent、Max 和 Min xfer。

## B 线回环 TCP 回归

沿用下文的 20260510 离线镜像与只读公开盘。本机执行目录为 `/home/gbg61/alphaos-b-storage-net/tests/results/b-local-stream`。该目录 README.md 记录基线、各版补丁、命令、退出码和证据文件。先在独立仓库根目录运行 `make test`。备好两个架构的 musl 工具链后编译新探针。

```bash
set -e
for arch in riscv64 loongarch64; do
    "$arch-linux-musl-gcc" -static -fno-pie -no-pie -Wall -Werror -O2 \
        tests/guest/tcp_local_stream.c -o "/tmp/tcp_local_stream-$arch"
done
```

分别将对应的静态程序装入带 musl BusyBox 的独立可写测试盘根目录，命名为 `/tcp_local_stream`，在盘内 `/musl/local_testcode.sh` 写入一行 `/tcp_local_stream`。用正常入口单核启动，预期两种接受时机都显示 `bytes=900000 short=0`，还有 `LOCAL interrupt PASS`、`LOCAL receive range PASS`、`LOCAL_STREAM PASS`，运行器和 QEMU 都退出 0。信号用例按本版 256 KiB 窗口验证，若改窗口需同步检查填充量。

另跑下文的慢读、文件和连接用例。固定指令计时用 `-icount shift=3,sleep=off,align=off`，统计 path_cost 第 1—5 轮的各操作耗时中位数再求和。公开盘关闭该选项，限制入口为 basic、BusyBox、Lua、netperf、iperf，保持原脚本和判分器。除核对脚本结果，还要从 TCP_STREAM 输出的 Elapsed Time 列核对实际时长，检查 iperf 的接收端记录及 UDP 丢包。

## B 线整块复制回归

沿用下节环境和私有盘。执行目录为 `/home/gbg61/alphaos-b-storage-net/tests/results/b-tcp-stream`。构建、公开盘顺序、判分、指令计时及证据入口见该目录 README.md。在已安装两架构 musl 工具链的容器仓库根目录，可用以下命令额外生成两份独立探针。

```bash
set -e
for arch in riscv64 loongarch64; do
    "$arch-linux-musl-gcc" -static -fno-pie -no-pie -O2 -Wall -Werror -fno-builtin \
        -Wl,--wrap=memcpy,--wrap=memset tests/guest/copy_blocks.c -x assembler \
        "os/src/copy-$arch.S" -o "/tmp/copy_blocks-$arch"
    "$arch-linux-musl-objdump" -d --disassemble=__wrap_memcpy "/tmp/copy_blocks-$arch"
done
```

把对应探针装入各自私有盘的 `/copy_blocks`，在下节命令末尾追加 `&& /copy_blocks`。要求打印 `COPY PASS cases=18683`、`FILL PASS cases=23402` 且运行器退出 0。独立探针链接相同汇编和 musl 的后备函数。另查生产内核的反汇编，确认有调用点、回退分支确实指向原 memcpy 和 memset，再检查内核收发和文件读写结果。把两类检查分开记录。

## B 线慢读与文件吞吐回归

WSL、Docker Desktop、离线 20260510 构建镜像、只读 oscomp-pre-20250615-v1 卷和 d1bb3a3c 判分器。本机执行目录为 `/home/gbg61/alphaos-b-storage-net/tests/results/b-throughput`，完整的构建、镜像生成、QEMU 参数、补丁对应关系、日志与退出码见该目录 README.md。原始证据不入库。生产入口用静态 musl 私有盘验证，公开盘只改测试组顺序及范围，两架构单核各 1 GiB，musl、glibc 各一轮。先查串口脚本成功条数、运行器状态和关机，再对判分器输出，保留失败分项。

在已准备好交叉工具链和 vendor 的独立副本内运行 `make test`。在可写 ext4 测试盘根目录装入 tests/guest 下同名静态程序，按以下顺序运行。程序会在根目录创建、覆盖和删除测试文件，勿在宿主根目录运行。

```sh
cd /
/loopback_progress && /tcp_listener_close && /tcp_stream_end &&
/path_cost && /tcp_close_drain && /fd_access_mode && /file_io && /socket_poll
```

预期每项退出 0。检查 16 次断流、四次关闭前后有效字节数和 EOF、88 项权限、通知、文件替换、管道和套接字混合等待。path_cost 每轮每种大小传 256 KiB，另测 262 个 1000 字节报文。核对内容后对第 1—5 轮取中位数。固定指令计时只用于同架构同操作对照。公开组使用正常 QEMU 时钟，按两库合计每架构 12 组结束、iperf 12 次、netperf 10 次成功核对。

## 执行区域

Linux / WSL，Bash；本机工作目录如下，其他克隆请替换路径。

```bash
cd /home/yihan/workspace/kernel-contest/ours/alphaos
```

预期退出 0。所有下列命令均从此目录执行，实际日志保存于 `tests/results/`，不提交 Git。

## 队友接手检查

在自己的 AlphaOS 工作副本中使用 Linux / Ubuntu WSL 的 Bash。已有修改先按团队习惯提交或保存，再更新主线。

~~~bash
git switch main
git pull --ff-only
make test
make check
~~~

前置条件为下节的工具链与依赖。`make test` 成功时显示 3 个宿主测试通过并生成 `kernel-rv`、`kernel-la`；退出码应为 0。

准备好第 3 节的运行盘、固件和 QEMU 后，再检查实际启动。

~~~bash
make check-runtime
make smoke ARCH=riscv64
make smoke ARCH=loongarch64
~~~

两次冒烟应分别打印对应架构的 PASS。需要手动进入系统时使用 `make run ARCH=riscv64`，按 `Ctrl+A` 再按 `X` 退出 QEMU。上述命令使用运行锁指定的本机资源，近期公开比赛盘的测试结果见 01。

`tests/results/` 保存串口、返回码和配置，Git 默认忽略该目录。报告中的本机日志链接需要对应日志副本。独立克隆时先准备资源再重跑，测试命令与环境以本页为准。客态专项可使用 `tests/guest/fd_access_mode.c`、`tests/guest/tcp_stream_end.c` 和 `tests/guest/tcp_listener_close.c`。最后一项用目标架构 musl GCC 加 `-static -fno-pie -no-pie -O2` 编译，在独立测试盘内运行，预期打印 `listener PASS` 并退出 0。它检查关闭监听后的待接收连接重置、已接收连接继续传输及端口复用。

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

首次构建从 `third_party/rust-sources.tar.xz` 校验并展开 Rust 源码。Cargo 使用 `--locked --offline`。历史 Chronix 包也可通过 `python3 automation/prepare_baseline.py --archive /实际路径/vendor.tar.xz` 核验导入。

## 2. 构建与日常检查

```bash
make test
make check
```

预期均退出 0：`3 passed; 0 failed`、`PASS: riscv64 kernel-rv`、`PASS: loongarch64 kernel-la`，以及结构检查 `PASS`。warning 保留在输出中。`make test` 包含宿主算法测试与双架构编译，用户态冒烟另行运行。

| 单独操作 | 命令 / 产物 |
|---|---|
| RV64 release | `make kernel-rv` → 根目录 `kernel-rv`，ELF，物理入口 `0x80200000` |
| LA64 release | `make kernel-la` → 根目录 `kernel-la`，ELF |
| 干净离线重建 | `python3 automation/verify_clean.py --archive .cache/chronix-vendor.tar.xz` |

上述成功退出码为 0；干净重建输出 `PASS: clean dual-architecture build`。调试 ELF 在 `target/baseline/<target>/release/alphaos-kernel`。默认 `net` 开、autotest/SMP 关；C 库由 third_party/lwext4_rust 的 C 源码构建；两架构 musl GCC 包的版本、来源与哈希固定在 config/native-toolchains.lock.json，缓存位于 .cache/native。比赛镜像优先使用 /opt 中已安装的交叉编译器，检查目标三元组并记录工具指纹。其他环境首次安装锁定编译器需要联网。

干净重建导出当前源码到临时目录，使用空 Cargo 缓存/target 和核验过的 archive；完成后删除临时目录，证据留在本仓库。离线模式仅传入已锁定 vendor/native archives，不带旧 C 库和 target；允许复用 Rust 工具链，不代表容器或逐字节重现。

### 希冀截图对应的本地构建

在 Ubuntu WSL 的工作副本根目录运行以下命令。Docker 需要能从 WSL 访问，且本机已拉取截图中的镜像。下面会在当前目录生成两个 ELF 文件。

```bash
docker run --rm --network none -v "$PWD:/src" -w /src \
  -e ALPHAOS_OFFLINE=1 zhouzhouyi/os-contest:20260510 make all
file kernel-rv kernel-la
```

挂载工作树时容器可能写入由 root 拥有的构建产物。使用空目录导出可见源码、模拟平台过滤、运行原盘并回放串口的完整操作保存在本机验收记录（开发机历史记录：`tests/results/20261125-54-matrix/README.md`）。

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

阶段汇总位于 `tests/results/<UTC>-boot-accept/result.json`，列出六次实际目录；源码 C 库补强后的最新验收索引见 [补强结果](baseline/closeout-results.json)。

构建、干净重建和暂停加载记录分别使用 `*-build-<arch>`、`*-clean`、`*-runtime-preflight` 后缀；完整终端输出需要时用 `set -o pipefail` 后配合 `tee` 保存。

当前进度、计划与未解决问题统一看 [进度与计划](01-progress-and-plan.md)。来源与许可看 [THIRD_PARTY](../THIRD_PARTY.md)。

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

`license-check` 当前应报告 NEEDS_REVIEW、退出 2；详见 [许可核对](../THIRD_PARTY.md#许可核对)。最新结论与原始证据索引见 [补强结果](baseline/closeout-results.json)。

按需运行 `make handoff` 可生成忽略的机器快照到 `tests/results/handoff-snapshots/`，成功退出 0；它不运行测试，也不需要另写一份交接文档。

功能盘点核对：`python3 automation/check_capabilities.py` 验证 [功能矩阵](baseline/stage3-capabilities.csv) 的源码指纹、双架构证据和逐项状态，成功退出 0；缺证据/输入变化/状态不符退出 1。它不启动 QEMU，新证据需审阅后再更新 CSV；结果写 `tests/results/<UTC>-capabilities/`。

文件一致性隔离基准（S3-03）：

```bash
python3 automation/stage3_benchmark.py --runs 5
```

仍从本页执行区域运行。工具先 make test，再给两架构的三条负载各采五次独立样本，每次包含 writer/reader 两个新 QEMU；只写 tests/results 内的盘副本。当前应报告 PARTIAL、退出 1：先读后写的持久化缺陷尚未修复，其余对照通过。不要将失败路径低耗时当优化；少于 5 次只作诊断。配置和统计见 [负载计划](baseline/stage3-benchmark-plan.json) / [结果索引](baseline/stage3-results.json)。

要核对某次完整结果的实际磁盘内容，可运行 `python3 automation/stage3_offline_audit.py --run tests/results/20261027T090602.434250Z-stage3-benchmark`。预期 PASS / 0 只表示 debugfs 读盘与 guest 成败吻合，不表示内核正确性全通过。其他克隆须取得该次原始盘副本，或改成自己运行生成的目录。

S3-04 隔离实验（不合入主内核）：

```bash
python3 tests/research/writeback_model.py
python3 automation/stage3_design_experiment.py
```

在本页执行区域运行；均预期 PASS / 0。第一项为 13 项有界模型检查，反例被成功发现也记为模型检查 PASS，不是那个错误方案正确。第二项导出源码副本、复用已核验的依赖/工具链/基盘并仅在副本修改 fsync 筛选，执行内部 make test 与两架构各三场景，约束主目录源码/产物/盘哈希不变；生成物在 `tests/results/*-stage3-design/`。每配置一次，仅作因果诊断，不能证明所提 A/B/C 完整实现或性能提升。模型和原型均未替代用户对核心方案的确认。

新版 S3-R01 只复核需求输入与已有证据。在本页执行区域运行 `python3 automation/stage3_snapshot.py`、`python3 automation/check_capabilities.py`、`make check`，均预期 PASS / 0；本轮 [核验索引](baseline/stage3-requirements-results.json) 另指向历史结果哈希审计脚本、完整命令及日志。需要原始实验 JSON、研究缓存及锁定产物/盘，缺失则不能据索引宣称核验通过。这不重跑 guest、模型或原型，不增加功能/性能通过项。


10/29 决策更新：受控 B 已 Accepted，但三门槛 G-B1/2/3 仍 NOT_RUN，验证定义见 [04](04-technical-decisions.md#d03-01--文件同步与映射脏状态机制)，时间盒见 [01](01-progress-and-plan.md)。上述旧 writeback_model/stage3_design_experiment 仅验证历史模型/局部反事实，不能作为受控 B 准入证明。新门槛与回归自动化尚未实现，R05/S4-01 须给出真实可执行入口及观测方法，再运行验证；不得新增空命令或预填 PASS。

后续内核改动至少 make test，并回归原有双架构启动、extended 与 persistence；合入前另需已实现的新用例验证重叠 fsync、写回期间再次修改、已有在途时进入同步、失败后重试，以及约定范围/生命周期/错误/预算边界。性能保留原负载，加入稀疏修改与无新修改重复同步，并区分仍有在途和真正空闲。完整整合以三门槛全部通过为前提，合入再以完整回归通过为前提；当前没有这些新用例的运行结果。


S3-R02 参考架构来源核验（独立工程根目录执行）：

```bash
python3 automation/check_architecture_references.py
```

预期 `PASS: R02 architecture source traceability` / 退出 0；核验四项目固定快照的 SHA-256/Git blob、关键符号位置、8 组发现的出处以及当前 AlphaOS 源码指纹。结果保存在 `tests/results/*-stage3-architecture/`。缺文件、源码/位置变化返回 1；它不构建或运行参考系统，不验证机制推断、性能或受控 B 三门槛。

研究缓存位于被忽略的 `.cache/stage3-architecture/`；新克隆可加 `--fetch` 从 [来源锁](baseline/stage3-architecture-sources.json) 固定 raw URL 恢复缺失快照并核验，不依赖父工作区，不覆盖已有不匹配文件。本轮使用本地 Git 对象导出和本地核验，未执行联网恢复分支；新端仍须实际验证网络恢复。当前源码改变后先重新审阅研究结论/来源范围，不为获得 PASS 回退源码或自动更新哈希。汇总与证据见 [R02 索引](baseline/stage3-architecture-results.json)。


R03/R04 架构评审材料：来源与当前指纹、结构/格式检查见 [R03 结果索引](baseline/stage3-evolution-results.json)。在本页执行区域运行 make check、git diff --check、`python3 -m json.tool docs/baseline/stage3-evolution-results.json`，预期均退出 0。源码补查没有可运行架构原型；O2 已于 2026-11-01 明确选择，受控 B 与后端会话固定/延迟回收也已确认。三门槛仍未执行，不能用文档/指纹核验当作候选运行验收。材料目录 README 列完整 cd、命令、前置与产物。

## R05 协议设计核查

仅需 Python 3，在本页执行区域运行：

```bash
python3 tests/research/file_state_protocol_model.py
make check
git diff --check
```

预期均退出 0；第一条打印 `PASS: R05 bounded protocol model`，在 `tests/results/*-r05-protocol-model/` 保存 result.json 与 README。模型报告状态/转换计数、反例轨迹、假设及源码哈希；negative control 的 PASS 表示发现了错误协议反例。它没有执行 C/Rust 会话或真实 HAL/TLB、VM/uaccess/磁盘 I/O，不能算 G-B1/G-B2/G-B3 通过，也不测性能。项目结构/格式通过同样不代表内核功能通过。

本轮完整交付核查入口在 [R03/R05 当前结果索引](baseline/stage3-evolution-results.json) 的 R05 字段；其原始证据 README 提供具体命令、固定 HEAD、前置与未测项。真实三门槛的运行命令要在隔离原型实现后再补入本页，当前不提供会伪装成已存在测试的占位命令。

## S4-01 隔离准备

从本页执行区域运行（固定 Rust 工具链、宿主 `cc` 可用）：

```bash
python3 automation/prepare_stage4.py --export
make check
git diff --check
```

预期第一条 `PREPARED: S4 interface preparation` / 0，另两条退出0。准备工具编译独立 no_std Rust 接口声明与 C11 头文件（含布局断言），导出当前未忽略工作树到 `tests/results/<UTC>-s4-prepare/sandbox`，保存 source-manifest、uaccess-inventory、compile 日志和 result.json，核对主源码/已有内核产物/锁定基盘前后哈希。它不修改生产代码、不运行 QEMU、不调用历史模型。**PREPARED 不是门槛 PASS**；各架构 G-B1/2/3 与后端回归仍为 NOT_RUN。省略 `--export` 只做声明编译/清单/指纹检查。

词法清单包含注释、读入口和内核地址操作，函数名仅提示，仍须逐项审阅；真实写入口分类及迁移责任见 [03](03-architecture-and-research.md#uaccess-写入口清单与迁移核对)。新增裸地址写法可能不被词法规则捕获，因此不能拿清单代替调用链/运行审计。

后续在工具输出的 **sandbox** 中准备依赖和运行资源，下面是已存在构建工具的使用步骤，**本轮未执行这些后续步骤，不是新原型运行命令**：

```bash
# 在上面工具打印的实际 sandbox 目录打开终端，再执行；不要在生产根目录打原型补丁。
export CARGO_HOME="$PWD/.cache/s4-cargo-home"
make prepare-baseline
make prepare-native
# IMAGE 为另行取得的锁定父盘或派生盘完整路径；prepare-runtime 在副本中派生/核验。
# make prepare-runtime IMAGE=/实际路径/alphaos-smoke.img
make check
```

`prepare-baseline/native` 首次可能联网；离线准备沿用本页固定归档入口，不能直接复用未知哈希 C 库。镜像导入执行本页第3节的真实 `make prepare-runtime IMAGE=...` 命令，成功后 `make check-runtime`；源码、target、CARGO_HOME、测试盘保持副本私有，不用可写镜像符号链接指向生产盘。准备工具当前不导入依赖/镜像，也不声称副本已有可运行内核。

接口落实后在该副本执行 `make test`；相关内核修改至少该检查，再做真实双架构运行。三门槛新 runner 须随 HAL/VM/后端原型实际实现后补入本节；尚未实现时保持 NOT_RUN，不拿旧 `stage3_design_experiment.py` 运行结果补位。调度点、故障注入和事件判据见 [03 的隔离原型执行设计](03-architecture-and-research.md#隔离原型执行与证据设计)。当前执行结果入口见 [S4 准备索引](baseline/stage4-preparation.json)。


## S4-02 基础源码验证

从本页执行区域运行：

```bash
python3 automation/check_stage4_runtime.py
make check
git diff --check
```

第一条预期 `PASS: S4 executable Rust foundation` / 0。需固定 nightly-2025-01-18、两个 Rust target；无需 vendor/C/QEMU/镜像。工具编译并实际执行 `tests/prototypes/s4_runtime` 的宿主 Rust 测试（当前29项，含300次线程交错、真实分配失败、范围/截断/页世代/有限目标与完成路径分配计数），再交叉编译同一 no_std 库（含 range.rs/page.rs）到 RV64/LA64，所有步骤启用 warnings 与 must_not_suspend 检查。每步超时60秒，完整 argv、退出码、环境、源哈希、原始日志及产物保存到 `tests/results/<UTC>-s4-runtime`，任一步失败退出1；同时核对生产源码、已有内核产物和基盘前后未变。

本命令尚未接入生产 make test；它只验证隔离协调库，未运行真实后端/VM/HAL 或 QEMU，三门槛保持 NOT_RUN。生产接入前仍须遵守 make test 与对应真实运行要求。格式化使用已安装的 stable rustfmt（固定 nightly 未安装 rustfmt），实际编译和测试仍全部使用固定 nightly。


## S4-02 后端会话与故障诊断

本页执行区域、固定本地双架构 musl GCC 已准备（`make prepare-native`）；宿主另需 cc、e2fsprogs（mke2fs/debugfs/e2fsck）和 Python3：

```bash
python3 automation/check_stage4_backend.py
```

上述默认模式保留旧 quarantine-only 负对照，预期 **PARTIAL / 退出1**；它不运行已确认恢复方案1。编译或正常用例失败则 FAIL / 1，具体看 result.json；不能只看非零退出码就认为复现了预期反例。工具把固定第三方源码复制到 `tests/results/<UTC>-s4-backend/baseline` 与 `patched`，只在副本应用可审阅 patch.diff；不改生产源码。基线真实写 EIO 被覆盖的负对照、正常会话、修正后的错误传播/重试、回收部分进展反例分别记录，不汇总成全部后端通过。

工具新建32MiB ext4基盘，再对每个用例复制私有测试盘，覆盖简化特性和当前锁定基盘相同特性集合；缓存16块。构建/执行不使用旧父盘，读取锁定基盘 stats 仅核特性，测试前后哈希保持一致。正常场景完成卸载后只读 e2fsck 预期退出0；故障现场保留，**不自动修盘**。真实宿主块设备回调的错误/短计数进入 C 库；inode 位图后的调度点仅控制下一次设备写何时返回 EIO，不直接伪造上层完成状态。

命令版本/完整 argv、环境、生产/测试源哈希、镜像配置与产物位于 result.json 和日志；source-only diff 在 patch.diff，完整修改后的源在 patched。七个修改 C 单元分别交叉编译为 RV64/LA64 对象；它不链接/运行生产内核，不证明架构 guest 的错误传播。正常 C 侧场景通过也不替代 Rust FileState/VM 的12组联合回归。详细证据与已确认恢复机制见 [03](03-architecture-and-research.md#后端会话与真实镜像故障原型)、[04 原后端卡](04-technical-decisions.md#s4-02-原卡补充--回收失败后的元数据恢复机制已确认)。


恢复方案1最小原型（11/02首批，11/04补入口准入回归，沿用本节环境）：

```bash
python3 automation/check_stage4_backend.py --recovery
make check
git diff --check
```

首条成功预期 `PASS_MINIMAL_HOST_PROTOTYPE_ONLY; backend=PARTIAL`，**退出0仅表示空inode最小宿主范围通过**；result.json 的 recovery_status 与后端整体 status 分别记录。任何正常/恢复用例、只读检查、源保护或编译失败均退出1。它还先用 `git apply --check` 验证导出的完整补丁对固定源码可应用，未修改生产源码/索引。

恢复模式在两种新镜像上各执行15种场景（增加未授权缩短零写入拒绝），逐项保存STATE/FAULT/资源字节与内容/复用结果；每个镜像停写并关闭后执行 `e2fsck -fn`，再启动全新只读校验进程，检查8192/8197字节内容、长度及镜像哈希不变。fsck不写盘、不承担恢复。除旧负对照外，恢复成功镜像均应只读检查退出0。所有argv、环境/版本、源哈希、完整补丁、七个C单元的双架构对象、耗时及日志在 `tests/results/<UTC>-s4-backend`。

范围/预算和同步故障模型见 [03最小实现](03-architecture-and-research.md#恢复方案1的有界最小实现1102)。当前没有执行生产make test、架构QEMU或三门槛，C/Rust/VM尚未完整接入；不把宿主线程退出当作内核进程取消验收，也不把正常关闭后的新读进程当跨启动自动恢复。

11/04完整实现准入源码复核的执行区域见S4机器索引 `admission_review.evidence` 同目录README及review.py；源码摘录/哈希核对退出0只说明复核输入可追溯，不表示完整恢复、内核调度或三门槛通过。设计结论见[03](03-architecture-and-research.md#完整实现准入复核与下一批边界1104)。

同块组直接尾块隔离原型（11/04，沿用上述环境）：

```bash
python3 automation/check_stage4_backend.py --direct-tail
```

预期退出0并打印 `PASS_BOUNDED_DIRECT_TAIL_HOST_ONLY; backend=PARTIAL`；它先执行原空inode30项，再执行两种镜像×13直接尾块场景共26项。每例均停写关闭后只读fsck和新只读进程内容/长度检查，修改C单元双架构编译通过；失败则整体FAIL/退出1，不能因先前独立空inode套件通过而报整体通过。所有命令、源哈希、镜像/原始日志和patch在新 `tests/results/<UTC>-s4-backend`，当前证据由S4索引 `direct_tail` 引用。

镜像中用测试帮助函数在空inode上选择直接块布局，再经真实文件写接口分配数据；新文件也用直接布局以查验旧物理块实际复用，FS特性集合没有更换。具体同块组/最多12块/无洞/对齐及执行责任边界见[03](03-architecture-and-research.md#同块组直接尾块有界原型1104)。这不运行生产make test、架构QEMU或B的三门槛。

有界恢复执行核心＋真实C/Rust宿主桥（11/04）：

```bash
python3 automation/check_stage4_backend.py --owner
python3 automation/check_stage4_runtime.py
```

沿用上述依赖并需固定Rust工具链。首条包含原30项空inode和26项直接尾块回归，再运行两镜像各5项真实C/Rust场景，预期 `PASS_REAL_C_RUST_RESERVED_OWNER_HOST_ONLY; backend=PARTIAL` / 0。测试把实际C私有补丁编成宿主共享库，Rust链接同一库；线程退出后由预留槽持句柄继续恢复。每例停写关闭后只读完整fsck、新只读进程数据核验及哈希不变，原始输出含dispatch次数、Rust测量区分配次数和根大小。任一独立套件/联合场景失败，整体FAIL/1。

第二条预期PASS/0，验证含新执行核心的no_std库宿主构建、既有29项回归及双架构库编译；不代表真实C/Rust桥已双架构链接。C/Rust桥、定时驱动和分配统计范围见[03](03-architecture-and-research.md#有界恢复执行核心与真实crust桥1104)。当前证据见S4索引 `recovery_owner`，不运行生产make test、内核执行器或三门槛。

内核执行器/周期时钟隔离接线（11/04）：

```bash
python3 automation/check_stage4_runtime.py
python3 automation/check_stage4_executor.py
```

第一条预期PASS/0，31项Rust宿主回归及双架构库编译。第二条在私有源码副本执行 `make test`，再分别启动RV64/LA64单核QEMU，预期 `PASS: isolated kernel executor/timer probe` / 0。需上述固定vendor、musl、Rust、QEMU、锁定盘/OpenSBI；共享输入只读使用，所有编译输出在新证据目录，QEMU强制-snapshot。等待完整探针标记及用户shell命令成功；任一构建、panic、超时或源保护失败均FAIL/1。

完整源清单、私有补丁、make-test.log、串口日志和命令在 `tests/results/<UTC>-s4-executor`；当前入口为S4索引 `kernel_executor`。内核后端明确模拟有限错误，验证调度/IRQ存续通路，不是真实ext4恢复或真实用户取消验收，也不执行B三门槛。架构运行条件和分配计数边界见[03](03-architecture-and-research.md#内核执行器与周期时钟隔离接线1104)。

### S4-02 · 真实设备错误/flush与资源审计

Linux/WSL Bash；固定Rust/vendor/native、双架构QEMU及锁定运行盘均须就绪。

```bash
cd /home/yihan/workspace/kernel-contest/ours/alphaos
python3 automation/check_stage4_device.py
```

预期PASS/0，仅导出私有源码，应用s4_device覆盖；运行原版/补丁实际Rust C回调的各10项计数场景、make test及双架构单核QEMU，始终snapshot。验证实际设备EIO到C、flush支持设备的实际调用、后续原内容读回和shell；记录每请求堆分配和DMA申请/释放，不发起回收批次。来源清单、完整补丁、日志及result.json在tests/results/<UTC>-s4-device；首轮计数宿主验证单独写ffi-counts.json，后续脚本内置相同步骤，当前证据由S4索引device_io_audit引用。计数范围/未测边界见03；支持flush的成功不能代替flush失败或无能力配置验证，资源预留方案仍待04决策。

### S4-02 · A完整请求预留原型（11/06授权）

沿用上述Linux/WSL Bash、锁定Rust/vendor/native、QEMU及运行盘环境：

```bash
cd /home/yihan/workspace/kernel-contest/ours/alphaos
python3 automation/check_stage4_device_pool.py
```

预期PASS/0。工具导出非忽略源码，安装s4_device_pool私有覆盖；执行实际C回调计数对照、make test（原算法测试＋双架构构建），然后两架构分别运行普通、有限真实故障和无FLUSH能力三种配置。每次只写新建qcow2覆盖盘，锁定原盘作backing；显式blockdev图不受全局snapshot重定向，因此安全边界以私有覆盖盘和原盘前后哈希为准，不靠-snapshot字样保证。原参数仍保留-snapshot。

实际窗口禁止两类申请，守卫自检须拒绝一笔堆/物理页申请后清零；读写/flush必须提交并收used、计数相等且内容符合。普通占满时完整恢复槽仍独占缓冲和队列项；取消后先保留，观察完成后才能复用。普通/故障各11窗口，无FLUSH配置单独验证拒绝同步成功。故障用blkdebug，写规则显式iotype=write、flush规则iotype=flush，防止错误类型串用；详细图、规则、命令、版本、补丁、输入hash及日志保存在tests/results/<UTC>-s4-device-pool。代码边界与容量见03，当前结果入口见S4索引device_request_pool；未完成时不能因独立窗口通过而报告整套通过。

这不连接C恢复屏障、实际回收或FileState；调用者作用域取消与内核用户进程取消分别记录。仅设备原型通过后先报告证据，后续接线须另行决定。

### S4-02 · C屏障与空inode真实内核恢复（11/06有限授权）

Linux/WSL Bash，沿用锁定Rust/vendor/native/QEMU/固件及运行盘；另需mke2fs、e2fsck、debugfs、qemu-img。执行：

```bash
cd /home/yihan/workspace/kernel-contest/ours/alphaos
python3 automation/check_stage4_reclaim_kernel.py
```

预期PASS/0。导出非忽略源码，叠加已有后端/设备原型及s4_reclaim_kernel；生产os/hal/third_party/vendor与锁定镜像不改。私有make test后，RV64/LA64单核各运行正常、位图成功/GDT EIO后屏障EIO、仅屏障EIO、无FLUSH事前拒绝，共8模式。双设备配置：原1GiB backing不供夹具使用，第二设备新建32MiB/4096字节块/1024 inode ext4，均只写私有qcow2。原始数据/源码/镜像哈希前后核对。

这是VFS和用户态初始化前的终止式内核自测，夹具正常卸载后guest正常关机退出0；不要求shell，也不构成用户态回归通过。保存原始串口状态、设备请求/C分配计数、故障规则、完整覆盖patch和源码manifest。完成后QEMU已退出，再转换关闭覆盖盘、执行只读e2fsck -fn（必须0）、只读debugfs读取replacement 512字节，核对内容及镜像哈希未变；不使用修复选项。无FLUSH先核对原始位图/GDT/SB哈希不变，再单独用旧普通路径清理夹具，不计作恢复成功。

构建上限1200秒，每模式串口60秒、正常关机10秒，离线命令60秒；沿用原检查预算。11/06实际8模式PASS，证据 `tests/results/20261106T120107.070643Z-s4-reclaim-kernel/{result,acceptance-summary,final-verification}.json`，索引kernel_empty_reclaim。540设备窗口强制禁止申请；C破坏性链另行计数零申请，均仅限受测路径。早期编译、夹具SB准备及三设备启动失败尝试保留，不覆盖为PASS；诊断与范围见03。下一步不自动接FileState/用户取消或扩通用驱动。

### S4-02 · 同步责任与首失败读定位；独立G-B1（11/06授权）

Linux/WSL Bash，沿用锁定依赖、QEMU/固件和运行盘，诊断另需e2fsprogs/qemu-img：

```bash
cd /home/yihan/workspace/kernel-contest/ours/alphaos
python3 automation/check_stage4_diagnostics.py
python3 automation/check_stage4_gb1.py
```

诊断预期`PASS_DIAGNOSIS_COMPLETE`/0仅表示收集完整，**不表示发现的缺陷已修复或所有配置启动成功**。baseline/pool两个私有导出各make test；两架构各跑2设备普通同步、1/3设备首读/根盘C挂载对照，共12次。固定相同root backing/内核流程，raw→blkdebug(/dev/null)→私有qcow2；RV沿用旧布局：x0/root在bus0，x1/32MiB在bus1，x2/root在bus3，网卡bus2。块设备读请求前记录MMIO状态；池仅增错误起点/槽/环计数诊断，不改容量或重试。首读卡住最多观察30秒后终止进程，按TIMEOUT记录并继续其他配置，不用超时当PASS。QEMU trace记录notify/pop/complete及设备启停。同步对照调用真实Ext4Inode::sync，独立raw SB/GDT/位图读取后正常卸载，再关闭镜像只读e2fsck -fn，核验不改盘。不进入shell，不能当完整用户态启动回归。

G-B1预期PASS/0；私有make test后两架构无盘QEMU，真实用户态同一页先读后写、每架构6轮，核对24条有序事件及不同内容，含不重保护对照，正常guest关机。构建命令上限1200秒，分架构实际构建见日志；G-B1串口60秒。修改仅私有main/UserVmSpace测试访问入口与探针，无FileState/文件系统/设备依赖。G-B1证据`tests/results/20261106T130425.778881Z-s4-gb1`；诊断最终目录由S4索引sync_startup_diagnosis给出，失败/预备对照保留，源码指纹、完整diff、参数、日志均在各结果目录。预算/检查日期不变。

### 结构化看板更新（不运行内核测试）

Linux/WSL Bash，在项目根目录；Python3标准库即可。实际进度/执行记录先更新01、相关S4机器索引和`config/dashboard-plan.json`；估算依据变化也在计划配置记录，不能让生成时间冒充证据时间。

```bash
cd /home/yihan/workspace/kernel-contest/ours/alphaos
make dashboard
make dashboard-check
python3 automation/test_dashboard.py
make check
```

均预期0。生成器只读取既有结构化记录与源码指纹，不启动编译/QEMU或修改内核；产物为`docs/dashboard/status.json`，九权重在配置冻结。`overall.percent`按用户补充为工程粗估：分项加权、每5点取整并明确区间/低置信；`acceptancePercent`另按PASS验收计算，清单未全则null。11/20只为原计划日期，无新承诺。分项/六指标均附范围、分架构、证据日期和来源，不把历史结果算本次运行。

另一机器缺ignored原始日志时，`--check`可验证已发布快照的schema/数学与分架构一致性；重新生成则将无法核验的历史结果标UNKNOWN。已有生产输入或原型源码指纹变化也会失去旧PASS，不把不确定值写成0。六框ID/顺序固定，看板只读JSON更新原有位置。

用户输入“更新仓库”后，复核这些材料、生成/校验，再将本次已授权改动和快照一起提交push。发布前用`git diff --cached --stat`确认未混入tests/results、镜像、vendor或凭据；推送后核对origin/main回执。原始测试结果仍不随Git分发，发布JSON不会使其跨机器自动可用。

## 阶段 5 官方测例与双架构 SMP 自动化评测速查（2026-11-22 更新）

所有官方评测驱动均通过真实 QEMU 串口与 QMP 套接字运行，自动保存 `serial.log`、`result.json`、`metrics.json` 到 `tests/results/`：

```bash
cd /home/yihan/workspace/kernel-contest/ours/alphaos

# 1. 双架构基础零回归门禁（默认单核）
make basic-all                                          # 32/32 PASS (RV64 & LA64)
make busybox-all                                        # 54/55 PASS (RV64 & LA64)
python3 automation/eval_lua.py --arch riscv64           # 9/9 PASS
python3 automation/eval_lua.py --arch loongarch64       # 9/9 PASS

# 2. 语言运行时与性能基准评测（支持 riscv64 / loongarch64）
./automation/test.sh libctest riscv64                   # libc-test (RV 99.1%, LA 89.4% on QEMU 8.2.2)
./automation/test.sh iozone riscv64                     # iozone 8 阶段吞吐评测
./automation/test.sh unixbench riscv64                  # UnixBench 9 项核心综合跑分
./automation/test.sh lmbench riscv64 --case all         # LMbench 微基准时延评测
./automation/test.sh net riscv64 --suite all            # netperf (5项) + iperf3 (6项) 全量网络评测

# 3. 双架构真 SMP 多核构建与压测（-smp 2）
ALPHAOS_SMP=1 make kernel-rv && ALPHAOS_SMP=1 make kernel-la
python3 automation/smoke.py --arch riscv64 --cpus 2
python3 automation/smoke.py --arch loongarch64 --cpus 2
python3 automation/eval_basic.py --arch riscv64 --cpus 2
python3 automation/eval_basic.py --arch loongarch64 --cpus 2
python3 automation/eval_busybox.py --arch riscv64 --cpus 2
python3 automation/eval_busybox.py --arch loongarch64 --cpus 2
python3 automation/eval_lua.py --arch riscv64 --cpus 2
python3 automation/eval_lua.py --arch loongarch64 --cpus 2
```

## 5.4 实时调度与 LTP 分片

本机已把运行盘、固件、当前和对照内核、驱动保存在 `%LOCALAPPDATA%\AlphaOS\stage54-replay`，由 Windows Docker Desktop 挂载。PowerShell 的完整命令会创建独立结果目录，重新解压并校验输入。直接复跑（开发机历史记录：`tests/results/20261123-stage54-rt-ltp/README.md#本机复现`）

在已经准备好运行锁、固件、测试盘与对应 kernel-rv、kernel-la 的 Linux 环境中也可直接调用驱动。以下使用本轮诊断容器的工作目录，若在仓库运行则从仓库根目录执行。

```bash
cd /work/runner
export PATH=/opt/qemu-bin-10.0.2/bin:$PATH
python3 automation/eval_rt.py --arch riscv64 --suite cyclictest --cpus 1
python3 automation/eval_rt.py --arch loongarch64 --libc glibc --suite cyclictest --cpus 1
```

`--libc` 默认 musl。每场必须有成功结束标记、对应的 1 或 8 个线程及正采样数；查看 result.json 的 cases，逐线程读取 samples、min_us、avg_us、max_us。metrics 保留已有的线程最大值均值。LoongArch64 历史 musl 盘的四场调度参数查询都会失败，驱动应返回 1。glibc 读取盘中同目录原版程序与动态库。正式时延测量独占宿主，使用固定 QEMU 配置并重复测量。

```bash
cd /work/ltp
export PATH=/opt/qemu-bin-10.0.2/bin:$PATH
python3 automation/ltp_shards.py --arch riscv64 loongarch64 --jobs 2 --shards-per-arch 1 \
  --cases clock_nanosleep01 futex_wait01 futex_wake01 sched_getparam01 sched_getscheduler01
```

LTP 可执行文件需在客态 `/{riscv,loongarch}/musl/ltp/testcases/bin` 并配有匹配的加载器。此处运行 LTP 20240524 的具名功能用例。`--jobs` 控制同时运行的 QEMU 进程数，`--shards-per-arch` 控制每架构启动多少台客机，`--cpus-per-vm` 和 `--memory-mib` 控制每台客机的资源。每台客机独立使用 snapshot 写层和串口，架构内按用例名分组，每组的用例依次运行。

每次写 `tests/results/<UTC>-ltp-shards/`。总表记录逐项退出码、LTP 的五个计数、整个批次耗时、宿主 CPU 时间及采样到的 QEMU RSS 之和。全批退出 0 允许带 TCONF 的混合结果，具体跳过数保留在 counts.skipped。缺少汇总、超时和未执行项均使全批退出 1。用例超时会结束对应客机，同一分片后续用例记为 NOT_RUN。时延阈值、吞吐和压力用例单独跑，以免宿主争用影响判定。


## 希冀仓库同步（2026-11-29）

GitHub `origin` 为开发远端；希冀 `contest` 为提交远端。本机已配置默认push仍走origin；Git remote属于本机配置，新的克隆需要执行：

```bash
git remote add contest https://gitlab.eduxiji.net/T2026106999913040/oskernel2026-alphaos.git
git config remote.pushDefault origin
git config push.default simple
make submission-check
```

若contest已经存在，先核对地址再调整，不重复add。`submission-check`仅只读列出默认分支/分支提交，退出0表示读取成功，不表示写权限或平台测试成功。11/29首次检查因缺HTTPS凭据失败；用户认证后，读取全部引用退出0且为空，push至main的dry-run退出0。尚未实际创建分支，平台评测分支仍须核对。

本机已存在credential helper，本轮予以保留，未读取或显示凭据。请通过本机凭据管理器配置此GitLab主机后，在用户本机终端验证：

```bash
git ls-remote --symref contest HEAD
```

按Git提示输入账号及平台允许的HTTPS密码/访问令牌，不在聊天、URL、命令参数或项目文件中写凭据。如现有helper不支持此主机，可在本机配置Git内存credential cache或系统安全凭据管理器；不要使用明文凭据文件。助手调用的检查禁止交互提示，因此应先在用户终端完成认证。

候选版先完成相关测试和提交，工作树清洁，再将实际评测分支名填入BRANCH：

```bash
make submission-dry-run BRANCH=实际评测分支
make submission-sync BRANCH=实际评测分支
```

工具校验远端地址、工作树、目标历史和推送预演，仅快进推送HEAD的精确SHA，不自动commit/merge、不force、不mirror。远端有独立提交时停止，先审查再整合。初次空仓库/新分支必须确认目标后显式执行 `python3 automation/submission.py push --branch 实际评测分支 --allow-new-branch`。

推送后再次读取远端SHA，结果写入 `tests/results/*-contest-sync/result.json`，含源提交/树、目标分支、推送前后提交；失败/验证中断也保留状态。脚本不运行测试、不填赛题网页、不把push当作平台送测成功。网页提交仓库URL后，取得作业号/分数/原始日志并关联这份回执；期间远端若又变更，须以平台实际拉取的SHA核对。

本轮验证：临时本地bare仓库真实执行读检查、新分支守卫、脏树拒绝、dry-run不改变远端、快进推送/回执及远端分叉拒绝，全部通过；真实希冀读访问仍阻塞于认证，未实际推送或送测。


## S6 首轮候选的官方本地验证

本轮只以未改动的 `pre-20250615` 官方发布盘作为客态测例，来源、压缩与解压SHA见 `tests/resources.lock.json`。Docker固定为 `zhouzhouyi/os-contest@sha256:85dec949df7cef41fd03d30c6ad69f952204540e18d2c62bced9d2e262fef12d`；容器实测两架构QEMU均为10.0.2、Rust为nightly-2025-01-18。不会把旧重组盘、诊断适配、自建stress或宿主单测混入比赛成绩。

从仓库根目录准备官方盘到锁中local_path，并运行 `make prepare-tests` 取得原版judge后，在指定镜像执行：

```bash
sudo docker run --rm --network none -v "$PWD:/work" -w /work zhouzhouyi/os-contest:20260510 python3 automation/eval_official.py --arch riscv64 --timeout 360 --container-digest zhouzhouyi/os-contest@sha256:85dec949df7cef41fd03d30c6ad69f952204540e18d2c62bced9d2e262fef12d
```

LTP 近期候选仍使用同一入口。正常启动执行盘内官方清单中已验证的用例，按两种 libc 串行运行。独立诊断的启动脚本、原盘命令、短超时与用例明细随 `tests/results/proc-state-1796171667` 保存。独立诊断的结束状态用于定位，LTP 折算须取正常启动的两架构原判分结果。

LA改为 `--arch loongarch64`。360秒是本轮有限采集窗口，未自然结束即标PARTIAL_TIMEOUT；完整采集默认3600秒。脚本核对原盘SHA和原版judge内容，使用snapshot保护盘，保存原串口、每组起止状态、逐项评分、错误与缺失项。两架构合并时先按组求原始分，再按参考runner对LTP组应用映射；逐架构数值不可直接相加当作平台总分。平台权重仍以线上报告为准。

参赛init对原脚本自然串行执行，将LTP放在最后。曾试验的逐组BusyBox timeout会遗留子进程，因此已撤销，不包含在候选版；旧试验只保留诊断记录。仅将4处tmpfs/futex高频INFO改DEBUG，官方程序输出与错误日志保留。

断网、无vendor/编译缓存、过滤隐藏Cargo目录的构建已经执行；可见config/cargo-vendor.toml负责恢复配置。构建记录在不可访问的.git工作树路径下也能生成，未知Git元信息记null，不能使源码构建失败。make test的3项宿主测试只作为工程检查。


## 目录与空间维护（11/30 用户授权）

源码固定在os/hal/user/utils；automation是执行工具；tests/external及.cache/official保存锁定的官方资源；tests/results只保存原始日志、JSON和必要的小型证据。历史实验的派生img/qcow2、私有副本target编译缓存已经清理，原型源码与文本证据保留。旧结果引用的派生盘需要重新生成才能复验，不能假称磁盘证据仍在。

官方资源和已安装指定容器保留，重复下载分片、临时OCI导入包删除。旧本机未提交工作完整保存在stash 40f332e91288aed23fb908717e3259a379907661，包含VF2探索和已被5.4替代的适配草案；不要直接整包apply覆盖当前主线，需要时逐文件比较取回。后续避免在每份结果目录复制全套源码、vendor、target与完整测试盘，优先共享只读官方底盘和临时snapshot层，运行结束只保留日志/结构化结果。

## B 线回环收发回归

在 20260510 容器内用对应架构的 musl GCC 静态编译 tests/guest/loopback_progress.c，放入独立客态盘，用 local_testcode.sh 在单核 QEMU 中执行，预留 31401—31403 端口。预期 UDP burst PASS、UDP queue PASS、TCP backpressure PASS 和退出 0。混合报文共 16 轮，每轮依次发送 16383、16384 和三个 65507 字节报文再逐字节读回。另测截断、来源、非法地址、空队列唤醒、拒连和 TCP 慢读。

原始证据和复现命令在本机 /home/gbg61/alphaos-b-submit-1214/tests/results/b-opt/README.md，single.build 末四行用于比对内核源码。公开盘的 basic、BusyBox、Lua、netperf、iperf 按相同次序对照，逐项核对脚本成功标记和判分器结果。

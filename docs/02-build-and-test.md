# 02 · 编译、运行与测试

需要按阶段执行验收而非查完整手册时，直接进入 [阶段时间线与复现记录](stage-records/README.md)。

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

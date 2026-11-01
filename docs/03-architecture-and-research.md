# 03 · 架构与研究

更新：2026-11-01。本页是源码分析、参考研究和候选结构的技术资料，日常不用从这里判断进度。**当前进度只看 [01](01-progress-and-plan.md#当前进度与下一步)，已决定/待决定只看 [04 决策卡片](04-technical-decisions.md)。** 受控 B、O2 均已确认，当前进入 R05 详细协议设计；实现和三门槛尚未完成。

## 执行区域

Linux / WSL Bash；固定 Rust、vendor、musl 工具链及锁定测试盘已准备。

```bash
cd /home/yihan/workspace/kernel-contest/ours/alphaos
python3 automation/stage3_snapshot.py
make check
```

预期均退出 0，分别输出 `PASS: stage3 input snapshot` 和项目结构 `PASS`。前者仅核验输入与资源，不重跑历史用户态测试；本次索引见 [stage3-inputs.json](baseline/stage3-inputs.json)，完整清单、来源对比和检查日志在其指向的 `tests/results/*-stage3-inputs/`。原始日志不提交，跨端需另传。

## 目标与验收口径

本表保留系统能力分类；新版 S3-R01 的应用顺序、功能优先级、目标/非目标和 V0—V5 验收统一维护在 [01](01-progress-and-plan.md#s3-r01--目标优先级与验收基线)。这些是目标和衡量方式，**不是已实现能力清单或官方评分权重**。

| 核心能力 | 要验证的行为 |
|---|---|
| 双架构 / ABI | 两架构分别构建、启动、运行 ELF 与目标应用；动态链接和实板另验 |
| 进程与内存 | fork/clone/exec/wait/exit、资源共享；页权限、匿名/文件 mmap、CoW、OOM 和退出回收 |
| 文件与一致性 | FD/目录/链接/截断；read/write 与 mmap 可见性、fsync/msync、重开及跨启动内容 |
| 信号 / IPC / 网络 | 阻塞唤醒、信号中断、管道/futex/共享内存；socket 与 poll/select 等按应用需求验收 |
| 应用与稳定性 | BusyBox 工作流已验；后续按平台需求验证编辑保存、git、编译运行等；长时负载与资源残留另测 |
| 工程与设计效果 | 干净重建、来源可追溯；先保证正确性，再用同环境对照证明一个已确认机制的实际收益 |

syscall 区分完整/部分/占位/不支持，运行结果区分 PASS/FAIL/SKIP/NOT_RUN。不以入口数量、文件数或代码行数证明功能或创新。

按主问题选择指标：延迟用 µs，吞吐用 MiB/s 或 IOPS，内存用页数/字节，并可记录后端 I/O、复制次数或缺页数。基线/改进版必须同配置，先确认路径与结果正确；重复次数和噪声处理见 [01](01-progress-and-plan.md)。旧 S3-03 已有探索性计时，波动较大且无生产改进版对照，不承诺提升比例。

## S3-R01 · 需求依据与双架构约束

计划 10/29，实际 2026-10-28；这是新版目标任务的资料分析，未新增内核机制。需求/优先级只写 [01](01-progress-and-plan.md#s3-r01--目标优先级与验收基线)，本节解释依据和限制；[本次核验索引](baseline/stage3-requirements-results.json)固定核验命令、来源及历史证据哈希。当前 HEAD 为 a12c0b1，工作树含既有未提交整理，内核与锁定 guest 输入对照未变。

### 资料合并后的判断

| 输入 | 可复用的依据 | 对本轮需求的影响与边界 |
|---|---|---|
| 当前 01—05、阶段 1/2 总结、阶段 3 记录及核心决策规则 | 双架构、单主干、整体设计先比较共同确定；本地工程/用户态已过门槛，正式配置仍缺 | 继承已验能力作为回归底线；新版 R01 不重复算作旧任务，也不以用户确认日程代替机制选择 |
| 历史能力/设计指标、基线选型报告、12 项目资料盘点/构建结果 | 既有设想包括编辑/git/编译、网络/信号、缓存、调度和 SMP；原始启动骨架设计早于 Chronix 迁入 | 按当前应用依赖收敛顺序，保留广度作为后续需求池；旧“尚无用户态/LA”已过时，旧行数/作者榜单不能成为能力/性能目标 |
| closeout、旧 S3-01 输入清单、旧 S3-02 矩阵与逐项日志 | 工具链/资源锁与原始结果可追溯；60 行为审查项，30 PARTIAL、9 STUB、20 UNVERIFIED、1 UNSUPPORTED、0 COMPLETE | 用矩阵 ID 追踪覆盖与缺口，不算 syscall 通过率。静态/应用调用不等于直接 syscall trace；23/22 行 PASS 不等于完整兼容 |
| 旧 S3-03 的 30 组/60 次 QEMU、盘旁证与负载源码 | buffered/write-first 两架构各5/5，read-first 各0/5；writer 缓存读回成功，reader 新 VM 失败 | 必须分开缓存可见性与同步持久化；C013 的后续事实覆盖旧 NOT_RUN 的当前解读，但保留矩阵原始快照。失败路径无有效性能结论 |
| 旧 S3-04 的独立副本、补丁/保护哈希及13项模型 | 取消软件 clean 筛选足以恢复六场景；模型有重脏/旧 I/O 清新状态/漏别名等反例 | 证明局部因果与协议风险，未证明完整机制、真实 TLB、快照或 SMP。主内核缺陷仍在，不能由原型推出 A/B/C 已获选 |
| Chronix/StarryX、其他优秀实现与已锁定 Linux 语义资料 | Chronix 保持主干；StarryX 提供组件责任参考；RocketOS 范围遍历、MangoCore 写回/锁边界等提供后续比较线索 | 参考项目也有同步/事件占位、集成与许可成本，不能把名字或获奖成绩当作缺口解决方案。R02 才展开全路径的同目标架构对照 |

父工作区资料入口为 `references/analysis/2026-10-26/` 的选型报告、构建记录、inventory 与 PDF 文本索引；已归档能力/指标在 `docs/archive/process/design/`。本轮结合这些汇总、相关固定源码与现有证据阅读，不声称逐行审计全部参考源码/第三方依赖。父目录报告保留选型当时事实；其“尚未迁入/尚未验 LA”不覆盖当前验收结论。工程运行不依赖父目录；后续需追溯精确来源用本仓库来源锁与 [研究来源清单](baseline/stage3-references.json)。

### 公共能力、差异与必须验证的保证

以下硬件相关描述限定为**当前项目配置与 HAL 实现事实**；不是由源码阅读证明处理器行为。公共层需要的保证是候选设计的约束，接口名称、状态归属和具体算法留待 R03/R04 比较。

| 方面 | RV64 当前事实 | LA64 当前事实 | 公共层约束 / 尚待实测 |
|---|---|---|---|
| 页粒度与地址空间 | [常量](../hal/src/component/constant/riscv64.rs)：4 KiB、三级页表、配置 VA_WIDTH=39，用户地址上限 `0x4000000000` | [常量](../hal/src/component/constant/loongarch64.rs)：4 KiB、四级页表、VA_WIDTH=48，用户地址上限 `0x800000000000` | 文件偏移/页内边界按实际 4 KiB 验；用户地址与长度溢出检查使用架构范围，不能硬编码另一架构的地址上限 |
| 权限表示 | [RV PTE](../hal/src/component/pagetable/riscv64.rs) 使用 R/W/X/U、A/D | [LA PTE](../hal/src/component/pagetable/loongarch64.rs) 使用 PLV、NR/NX、软件 W 和 D | 相同 MapPerm 不保证相同写入捕获行为；权限撤销/恢复后实际访问是否故障、内核写入是否绕过捕获须分别验证 |
| 脏状态与异常 | `set_dirty(false)` 的清位语句被注释；现有接口不能直接支持周期清位采集 | `set_dirty(false)` 可改 PTE；[页修改异常](../hal/src/component/trap/loongarch64/mod.rs)在允许 W 时置 PTE/TLB D 并返回 Processed，不向文件 Page 发修改通知 | Page 软件 dirty 与 PTE dirty 不同；若采用重保护或采集，需要证明通知不丢、全部别名可覆盖、重复写可再次观察；不能假设当前接口已提供该保证 |
| TLB 与多核 | 当前映射路径调用本架构 tlb_flush_addr | LA 有独立 TLB/页修改处理路径 | 本地 flush 调用存在不证明全地址空间别名/远端核已同步；所选方案须给出单核完整性，并将远端核确认和硬件顺序另验 |
| 启动/产物/设备 | kernel-rv 为 raw，OpenSBI 显式锁定；virtio-mmio | kernel-la 为 ELF，直接加载；virtio-pci | 共用 syscall/VM/VFS 与 ext4 后端；保留各自构建、启动和 I/O 验收，不能拿一种设备/固件路径成功替代另一种 |
| 用户 ABI 与运行覆盖 | RV 静态 probe/BusyBox 有有限运行证据 | LA 对应二进制独立构建，有相同范围证据 | 语义测试共用用例，但 ELF/寄存器/结构布局/返回与 errno 按目标编译运行；动态加载、线程 TLS、完整 signal frame 仍未定向覆盖 |
| 并发与稳定性 | 历史双核3/3 | 历史双核2/3，一次串口超时 | 默认单核建立对照；单核也有任务交错与异步生命周期问题。SMP 根因未知，若成为设计前提必须先验证，不能宣称已经稳定 |

默认运行/构建锁为 QEMU 8.2.2、virt、1 GiB、单核、release/net；两架构的 QEMU、RV 固件、盘及 native 工具链各自核验。普通 write、MAP_SHARED 与 PageCache 共用帧的路径已存在，**这并不证明每次 open/别名都获得同一缓存身份**：Ext4Inode 持有自己的 PageCache，查找/新建 inode、映射引用与文件生命周期仍需核对。不能只添加一个页状态而跳过文件身份、锁与在途 I/O 所有权。

### 跨模块需求对架构研究的约束

R02 的比较必须沿应用请求走完整链：用户参数/错误 → FD/文件身份 → VMA/文件偏移/页引用 → 修改通知/同步 → 后端与设备 → 返回用户态；并补 fork/退出/解除映射、等待/唤醒/取消路径。当前 TaskControlBlock 的共享资源、Arc/Weak、自旋锁、页缓存索引锁内 I/O 和可能 panic 的错误分支都是核对点，不能由继承的 async 或 Arc 推断无死锁、无泄漏。

**事实：** 现有输入、有限功能结果和已知失败可核对；**推断：** 文件身份/状态责任、HAL 保证与锁边界是架构比较的高风险点；**待测：** 多别名、真实重保护/清位/TLB、稳定快照、错误注入、并发和资源计数。架构方案必须说明谁拥有状态、何时可释放、等待期间如何保持有效、失败怎样重试；此处不预选新的模块划分。A/B/C 的估时只涵盖各机制原先声明的范围，整体架构配套改动和新增验收应另计，不把全部旧指标叠进一个实现时间盒。

## S3-R02 · 参考架构研究

计划 10/30；实际 10/28 开始阅读，10/29 完成研究交付。**本任务完成的是参考比较和适配分析，不是 AlphaOS 整体架构/详细协议定稿或受控 B 前置验证通过。** 已选 B 保持有效，R03 在其约束内比较架构边界，R04 讨论剩余取舍，R05/S4-01 才固定接口、状态转换、锁顺序和资源预算。

### 固定来源、审阅范围与许可边界

[来源锁](baseline/stage3-architecture-sources.json)固定四项目的 64 份文件：提交、Git blob、SHA-256、关键符号/行、原始 URL 与 8 组结论 F01—F08 的出处；另固定当前 AlphaOS 的 14 份源码指纹，对照 a12c0b1。参考快照从本地固定 Git 对象导出，逐字节核对检出文件，无参考源码进入生产实现；只审阅相关结构与路径，不声称全文正确性审计。以前的 9 份文件机制研究仍保留，不以这次锁替换历史快照。

| 参考 / 精确版本 | 本次作用与源码范围 | 许可/可运行性边界 |
|---|---|---|
| Chronix `413b2c0f774c3e88f426ae7a1024cabcdc1a821c` | 主基线对照；HAL、异步执行、任务资源、文件页与 syscall；与 AlphaOS 已修的同步路径分开读 | 根 GPL v3 文本与原声明；AlphaOS 已有双架构有限证据，不把它当作原版 Chronix 本轮运行结果 |
| StarryX `3a3971c9047fbcea4ecbf75b22206e5bfbd971ec` | xapi/xcore/xmodules 与其固定 ArceOS 子树；进程/线程、用户访存、缓存/映射、等待/退出 | 所查顶层无 LICENSE，xprocess/xcache/xuspace 清单未声明 license；ArceOS 子树另有 `GPL-3.0-or-later OR Apache-2.0 OR MulanPSL-2.0` 声明，不能外推覆盖顶层模块。直接复用须先核清授权 |
| NoAxiom `77c4a15c75a7af9b31fa723b7095f3e53f9950e9` | ArchFull/ArchMemory、Runtime/Scheduler、任务/信号唤醒与全局缓存 | 根 GPL v2 文本，具体文件及后续版本授权须单查；本轮不构建/运行，不移植其调度器 |
| MangoCore `2c9691974f9cb6a7de4da46e1a37d1e64d9a98ac` | msync/fsync、反向映射、页写回、等待 token、对象生存期、观测接口与实际后端选择 | 根 GPL v3 文本，缓存注释注明参考 DragonOS，依赖/文件声明仍需核对；本轮不构建/运行，不将其指标计作 AlphaOS 收益 |

本机参考检出的 HEAD 与上述提交一致，所锁文件与 Git blob 一致。许可证一列记录看到的声明与缺口，不宣称整套代码可无条件混用。锁定内容已足以完成本轮边界研究，未新增联网检索或引用其他版本的行为。

### 六个方面的职责与所有权比较

表内均为所审源码事实；“值得借鉴”不表示已选择新的 AlphaOS 模块或算法。F 编号可在来源锁追溯到精确行。

| 方面 | Chronix / 当前 AlphaOS 对照 | StarryX | NoAxiom / MangoCore 补充 | 对 AlphaOS 的约束与适配代价 |
|---|---|---|---|---|
| 双架构 / HAL（F07） | HAL 分离 PTE/Trap/指令；公共 VM 和文件 Page 脏状态分离。RV 清 D 为空、LA PME 可内部放行 | axhal/axmm 和 page_table_multiarch 承担平台/页表，xcore 组合用户地址空间；模块化不等于具备 B 的通知协议 | NoAxiom 用 ArchFull 组合 boot/trap/memory/time 等 trait，ArchMemory 提供 activate/TLB 操作 | 可借鉴按语义组织平台契约；B 的“下一次写先通知”必须在 RV/LA 分别证明，不能用同名接口/撤 W 调用存在作证明。替换整套 HAL 成本高且无必要证据 |
| 进程与执行（F01） | TaskControlBlock 同时承载任务及共享资源引用；VM/FD 等 Arc+锁依 clone flags 共享，UserTaskFuture 负责切换上下文 | xprocess 管进程树/线程组；xcore XProcess 管 VM/namespace/信号/子退出等待，XThread 管线程局部资源；ArceOS task 承担执行 | NoAxiom 在 Task 内分 PCB/TCB/共享资源；MangoCore 将 PCB 的共享生命周期与 TCB 的运行状态区分 | 借鉴“资源归属与执行状态分别解释”，无需据此先重写全部 TCB。页/映射等待必须有有效 owner，fork/退出不能丢登记或悬挂在途状态；局部接口审查成本中等，整体进程模型替换高 |
| 内存与文件（F02/F05） | 每 Ext4Inode 持 Arc<PageCache>，缓存按文件页偏移索引；VMA 另持文件/帧引用，未有已验证的全部别名索引 | PageCacheManager 按 u64 inode 管缓存；xcache 的 InodeOps/PageOps 分开后端与页操作，xvma 管文件区间；所审填充路径通过缓冲区复制 | MangoCore 用独立 FileVmaRmap/Weak 地址空间连接页缓存和 VMA，并重验注册序号 | 可借鉴稳定文件身份与窄后端接口、独立别名登记的组织方式。裸 inode 数值的 FS 作用域、跨 open/链接身份、装页唯一性仍须核对；这不是换一个容器即可解决，适配/验证成本高 |
| 同步与并发（F03/F04/F06） | dirty 布尔与帧内容并非统一页协议；现有 sync 持缓存索引锁执行后端，任务挂起依 Waker/信号链 | 缓存有四态；ArceOS WaitQueue 提供 wait/wait_until/取消事件，xprocess 退出与 xapi 等待衔接 | NoAxiom 分 Runtime/Scheduler，用任务 Waker 与信号触发；MangoCore token 登记后复查条件、退出/超时清理 | 可借鉴显式状态和“登记—复查—等待—完成/取消”步骤；阻塞栈式等待不能直接放进 Future poll，通知和单页在途许可必须共同审查。协议适配高，沿用已有执行器可减少迁移面 |
| syscall 与后端（F05/F08） | syscall 查 FD/用户缓冲；AlphaOS 的 fsync 已检查短写、刷后端与设备，但映射写入仍漏记，msync 占位 | xapi 处理参数/errno，File::sync 先缓存后 backend；sys_msync 仍返回成功占位 | MangoCore 在 VM 锁内只提取 inode 强引用/区间，锁外写回；NoAxiom fsync/sync 空入口，msync unimplemented | 借鉴“范围提取与 I/O 分离、错误逐层传播”；补 AlphaOS 同步目标、在途等待及后端/设备错误。只修 syscall 返回值不足，后端替换成本高 |
| 可观测与验证（F08） | 已有串口 probe、输入/产物锁、独立 VM 持久化与模型，但没有 B 的通知/世代/快照预算事件证据 | 状态枚举、缓存计数与日志便于定位；存在这些接口不等于测试通过 | MangoCore 有 dirty/writeback、wait/VM 锁及写回观测入口，部分受 feature 控制 | 借鉴有限事件与分层计数，R05 设计必需观测字段；不用作者成绩或本次源码核验替代实测，插桩开销须计入。观测接口成本低到中，受控测量与错误注入成本另计 |

```mermaid
flowchart LR
    subgraph C[Chronix 主干对照]
        CH[HAL / Trap] --> CS[syscall]
        CS --> CT[TCB / 共享 VM 与 FD]
        CT --> CV[VFS / inode]
        CT --> CM[VMA / 帧]
        CV --> CP[PageCache / Page]
        CM --> CP
        CP --> CB[lwext4 / 设备]
    end
    subgraph S[StarryX 参考]
        SH[ArceOS HAL / task / mm] --> SX[xcore 资源组合]
        SA[xapi 参数与兼容] --> SX
        SX --> SP[xprocess / xsignal / xuspace]
        SX --> SV[xvma / 地址空间]
        SX --> SC[xcache / InodeOps / PageOps]
        SC --> SB[FS 后端]
    end
```

箭头是主要调用/依赖，非独占所有权；图不表示 xvma 和 xcache 已统一映射帧/修改通知，也不将 StarryX 各组件视为无依赖可替换库。

### 关键路径、错误及等待边界

**F01/F02 · 进程资源分离与唯一文件页身份是两个问题。** [StarryX Process](https://github.com/2zuqisong/StarryX/blob/3a3971c9047fbcea4ecbf75b22206e5bfbd971ec/xmodules/xprocess/src/process.rs#L35)持父子/线程组，XProcess 提供 VM/FD 所属 namespace 等 OS 资源；可借鉴其职责表达，但拆出一个 Process 类型不会自动建立唯一缓存页。Chronix 的 Ext4Inode::new 创建独立 PageCache，lookup 也构造 inode 对象；dentry 可能复用常见路径，不能由此证明跨 open/链接别名的全局唯一身份。[StarryX get_or_create](https://github.com/2zuqisong/StarryX/blob/3a3971c9047fbcea4ecbf75b22206e5bfbd971ec/xcore/src/mm/page_cache.rs#L29)提供身份集中入口，但其 u64 key 仍需检查多 FS 作用域。[xvma get_buf](https://github.com/2zuqisong/StarryX/blob/3a3971c9047fbcea4ecbf75b22206e5bfbd971ec/xmodules/xvma/src/lib.rs#L126)读取到 Vec，再由 XUserSpace 写入地址空间，不能视为 B 的共享帧/脏状态协议已经具备。**推断：** AlphaOS 的身份和装页唯一性必须成为 R03 架构比较的第一项，而非先加一个世代字段。

**F03 · 显式状态有价值，完整协议仍需逐路径证明。** [xcache write_back_page](https://github.com/2zuqisong/StarryX/blob/3a3971c9047fbcea4ecbf75b22206e5bfbd971ec/xmodules/xcache/src/lib.rs#L215)先进入 WriteBack，再读页/调用后端，成功后标 UpToDate；该层忽略 write_at 返回字节数，`?` 提前返回时未显式恢复待重试状态。write_back 在 pages 的 spin Mutex 内执行后端，初始化还使用 unbounded LRU。上述为代码事实，不是故障注入结果；借鉴枚举、范围入口和 host/page 分离时必须重新满足短写、重试、预算和锁等待契约。[StarryX msync](https://github.com/2zuqisong/StarryX/blob/3a3971c9047fbcea4ecbf75b22206e5bfbd971ec/xapi/src/mm/mmap.rs#L212)与所锁 NoAxiom 的空 fsync/未实现 msync 也说明，接口分层或函数存在不能证明同步完成。

**F04 · 等待必须沿生产者与消费者两端读。** Chronix/AlphaOS 的 SuspendFuture 只返回 Pending，不负责把任意业务条件登记成等待；现有 waitpid 要结合子退出→SIGCHLD→任务 Waker 阅读。NoAxiom 的 WaitChildFuture 同样依赖 task 保存的 Waker 和信号 should_wake，不能因 poll 未使用 cx 就断言没有唤醒。StarryX 的链为 Thread::exit→Process::exit→父 child_exit_wq.notify_all→xapi wait4 再查 zombie；其 wait4 调用普通 wait，而 [ArceOS wait_until](https://github.com/2zuqisong/StarryX/blob/3a3971c9047fbcea4ecbf75b22206e5bfbd971ec/arceos/modules/axtask/src/wait_queue.rs#L89)另有锁内条件检查。业务检查与登记之间是否封闭需要结合调度/中断条件测试，本轮不宣判已出现丢唤醒。MangoCore 的 [wait_event_impl](https://github.com/Mango-Iced-Americano/MangoCore/blob/2c9691974f9cb6a7de4da46e1a37d1e64d9a98ac/os/src/task/manager.rs#L1189)有登记后再查条件、保留早到通知 token、进入阻塞前再查及退出/超时摘除，值得借鉴步骤；它调用栈式 block_current，不能直接替换 AlphaOS 的 Future。**待测：** 写回完成早于 waiter 登记、错误/取消/退出并发时不丢通知、不残留引用和不重复运行。

**F05 · 范围与对象引用先提取，后端 I/O 留在 VM 锁外。** [MangoCore msync](https://github.com/Mango-Iced-Americano/MangoCore/blob/2c9691974f9cb6a7de4da46e1a37d1e64d9a98ac/os/src/syscall/fs/sys_msync.rs#L3)在 VM read 闭包中校验并取得 `(Arc<inode>, start_page, end_page)`，离开闭包再写回；其 msync_page_ranges 明确计算共享文件区间与偏移。FileVmaRmap 与 VMA 分离，缓存弱持登记，遍历临时升级引用、重验注册序号，AddressSpace 回调再核对归属。可借鉴这些责任与生命周期边界；**推断/待测：** AlphaOS 需适配 StrongArc 帧、现有 VMA 的 fork/split/mprotect/unmap，并证明新别名不会在复制窗口中被漏掉；存在 Weak/序号本身不是正确性证明，不能直接迁入一整套 rmap/TLB/ASID。

**F06 · 参考的“快照”和同步退出条件不等于受控 B。** [MangoCore PageBytesReadGuard](https://github.com/Mango-Iced-Americano/MangoCore/blob/2c9691974f9cb6a7de4da46e1a37d1e64d9a98ac/os/src/fs/page_cache.rs#L645)持 spin RwLockReadGuard 并借用原页；writeback_page_impl 在该守卫有效期间执行 mkclean 和 backend.write_page，没有复制为独立预算内缓冲。该层还按 Ok(_) 判断后端结果，字节数保证需继续核对具体 backend。其 [writeback_range](https://github.com/Mango-Iced-Americano/MangoCore/blob/2c9691974f9cb6a7de4da46e1a37d1e64d9a98ac/os/src/fs/page_cache.rs#L3418)循环扫描，直到范围内无 dirty/瞬态才返回，并会等待进度；不是按本次调用有限覆盖目标退出。**推断：** 持续新增修改可能延长这种等待；这不是本轮运行失败结论。B 必须自己实现逐页独立副本、复制后仍故障通知、同页单在途/世代判断，以及无新 dirty 仍等待相关在途的有限同步目标，不能照搬“drain 到空”为协议。

**F07 · HAL 结构可以借鉴，重新观察的语义需独立证明。** NoAxiom 的 ArchFull 将多个小 trait 组合，ArchMemory 提供页表/activate/TLB；这是接口分工参考，没有直接提供 B 的全部通知和别名保证。当前 RV set_dirty(false) 无清位、LA handle_page_modify_fault 可只改 PTE/TLB D 并返回 Processed，仍以现有源码为准。B 的 RV 路径不依赖精确 D 采集；G-B1 必须观察每轮撤 W 后“先通知后授权”，LA 必须验证 D/TLB/PME 的真实行为。研究没有更换 HAL 或新增硬件实测。

**F08 · 错误链和后端选择限制可移植性。** StarryX 的 fsync→File::sync→cache.sync→inner.sync 通过 LinuxResult 串联；NoAxiom 的缓存 clean 使用 block_on(base_write).unwrap，系统调用空成功不能证明持久化。AlphaOS 的 Ext4Inode::sync 已校验短写并刷 lwext4/设备，但持索引锁、脏状态通知与在途等待仍不足。[MangoCore 后端选择](https://github.com/Mango-Iced-Americano/MangoCore/blob/2c9691974f9cb6a7de4da46e1a37d1e64d9a98ac/os/src/fs/ext4_backend.rs#L18)为互斥 feature，所锁 Cargo 默认 another_ext4，不能把其默认路径当成当前 lwext4 语义已验证。perf 模块和状态计数仅为可观测接口参考；没有在 AlphaOS 执行对应性能负载，也没有参考系统本轮吞吐/尾延迟结论。

### 可借鉴机制、适配成本与后续输入

成本是由依赖范围给出的相对判断，不是新增工期/性能承诺；完整受控 B 的时间预算仍在 R05 重估。

| 借鉴点 | AlphaOS 可保留/适配的内容 | 代价、主要风险与需要验证的结果 |
|---|---|---|
| host/page/兼容入口分工（StarryX） | 保留现有 ext4/帧/执行器，比较窄的页后端与 syscall 范围入口 | 中：适配 errno、短写、EOF/flush 和 frame 生命周期；不引入第二套 VFS，也不忽略许可缺口 |
| 资源身份与状态归属（四参考） | 明确同文件页身份、共享资源与任务执行状态；比较局部职责调整是否足够 | 高：跨 open/别名/装页竞争、fork/退出、截断关联均需核对；独立核心对象还是原 inode 内统一入口须在 R03 比较 |
| 登记/复查/通知/清理（NoAxiom、ArceOS、MangoCore） | 利用现有 Waker，为页写回/预算等待定义可取消的异步协议 | 高：不能阻塞 Future poll，完成/取消顺序不能漏通知；保留执行器不表示可直接使用现有 SuspendFuture |
| 锁外 I/O 与别名生命期（MangoCore） | 比较 VM 范围快照、独立登记和回调边界 | 高：锁顺序、共享映射授权/撤权、对象强弱引用、截断/回收与快照窗口联动；原有 spin guard 借页写出不能照搬 |
| 显式状态与有限观测（StarryX、MangoCore） | 设计世代/在途/错误和 trace/计数接口，避免无边界日志 | 中：数据结构字段尚未定案；观测必须能区分缓存完成、后端完成、设备完成，且记录开销 |

**交给 R03 的未决架构问题：** 在同一受控 B 契约下，比较“保留 inode/VM 主体并调整接口”“建立统一文件页对象/登记边界”等实质不同的职责/所有权安排，说明状态单一来源、依赖方向、跨层回调和迁移代价。有限同步目标的表示、全部别名登记归属、等待取消与预算分配是重点取舍；此处只是研究输入，不提前选定结构或类型。后续讨论先在对话中展示材料与备选，再记录用户选择，不重新要求确认已选 B。

**本次验证与未知：** 新执行来源/符号位置核验、项目结构/链接和 Python 语法/格式检查，见 [结果索引](baseline/stage3-architecture-results.json)；源码检查不等于运行验证。本轮未修改内核、未 make test/QEMU、未测性能、未迁入生产参考代码，G-B1/2/3 均仍 NOT_RUN。唯一身份、真实重保护、稳定快照/预算、在途等待/错误恢复、取消/退出及锁顺序仍需后续设计与真实实验。

## S3-R03 · 架构演进备选

原计划 10/31，实际 2026-10-29 根据用户希望推进 R04 的要求提前补齐比较。**本节保留 10/29 候选研究；2026-11-01 用户已确认 O2，职责及新增约束以 04 最终记录为准。** 完整比较与推荐唯一维护在 [04 · D03-03](04-technical-decisions.md#d03-03--受控-b-的架构职责与所有权)，本节展示当前约束、候选结构、资源归属及迁移面。具体字段/签名、同步目标选取点、锁顺序和预算数值仍留 R05/S4-01 评审。

### 补查事实与共同前置

除 R02 固定参考外，本次按 a12c0b1 补查 VFS inode/superblock、ext4 File/Dentry、lwext4 wrapper/C 描述符、trap 与 uaccess。文件/符号及指纹见 [R03 结果索引](baseline/stage3-evolution-results.json)，均为静态核对，无新运行实验。

| 补查事实 | 对三个候选的共同约束 |
|---|---|
| InodeInner::new 的 ino 来自 inode_alloc 原子计数，Ext4Inode::getattr 也输出此内存编号 | 不能直接拿现有 st_ino、inode 对象地址、FD 或路径当后端文件稳定身份；必须处理 FS 实例作用域及 inode 复用，覆盖 hardlink/rename/open 别名 |
| lwext4 C ext4_file 含 mp/inode；Rust Ext4File 的 file_desc 私有，现有 API 主要按路径 open/read/write，close 后 C 描述符会清理字段 | 有后端身份信息的线索，但没有已验证的稳定身份/打开后 unlink 生命周期接口。增加最小后端身份/生存期适配是共同前置，不能直接读一个短寿命 mp 指针就宣称完成 |
| VMA split_off/clone_cow/权限和解除映射在共享 VM 结构内修改 | 别名登记须覆盖所有变更入口；仅在 mmap 时建一次表不足。登记对象的范围/偏移/代次和授权状态须与 VM 中的实际映射一致 |
| trap 的 handle_page_fault 当前只返回 Result<(),()>；错误走 SIGSEGV，UserPtrRaw::ensure_* 则用 Option 表示访问结果 | 在途写回、快照窗口或预算等待是可重试条件，不能当无效地址直接杀进程/返回 EFAULT；需有锁外等待/重试路径，不能在 VM 自旋锁内阻塞 Future |
| UserVmPagesLocker 的 Clone/Drop 目前为 TODO；已验证访问后可向调用者交付原始用户切片 | 不能宣称有现成页固定/写入租约。内核向共享文件映射缓冲区写入的相关 uaccess 路径，也须纳入写入协调；这不是只修用户 trap 即可证明的稳定窗口 |

共同保留现有 HAL、异步执行器/调度、进程共享资源框架、VFS/ext4 及已验用户态。公共 syscall 负责范围/对象/参数校验；HAL 只实现架构相关的撤权/TLB/异常保证，普通写与映射写的逻辑状态归属在公共内核。SMP、换调度器、重做整个 VFS 或所有用户指针 API 均不是本次候选差异；只对受控 B 必须经过的入口提出适配范围。

三者都要提供：稳定文件身份与唯一装页、写入/在途/错误状态、全部共享别名、逐页独立快照及预算、同页单在途、有限同步等待、截断/回收与取消/退出协调。不以缩小正确性范围制造“低成本方案”，O1/O2/O3 与旧写回 A/B/C 无对应关系。

### 当前结构与候选的演进范围

当前结构及三条既有调用链继续看本页“模块调用与所有权 / 关键调用链”；主要断点是各 Ext4Inode 自建 cache、VM/帧与 Page dirty 分离、无可验证的页等待/别名/快照协议。三个候选都改动 FS/MM/异常与同步边界，但对执行器和 HAL 采取必要的窄接口适配。

**O1 · inode 作为统一协调对象。** 先以稳定后端身份将 Ext4Inode canonicalize，所有别名持同一个 inode；PageCache/页状态、别名弱索引和同步目标由该 inode 组织。现有 Inode 的读写/同步/截断方法成为协调入口，不另建独立文件共享状态服务。

```mermaid
flowchart LR
    A1[FD / Dentry / VMA] --> I1[唯一 Ext4Inode]
    R1[FS 身份索引] -.弱查找.-> I1
    I1 --> P1[PageCache / Page 协议]
    I1 --> M1[全部别名弱索引]
    I1 --> W1[同步目标 / 等待者]
    P1 --> B1[lwext4 后端会话]
    M1 --> V1[VM 保护 / HAL]
```

inode 为协调根，页对象持帧/逐页状态，VMA/在途工作持有效 inode 引用，索引不重复拥有一套 dirty。别名登记弱引用 VM/登记令牌，避免 inode→VM→文件→inode 强环。优点是调用入口贴近现有主干；代价是先改 inode 构造/lookup/create/link 与名称生命周期，并让具体 ext4 inode 承担 VM 协调。锁外 I/O、弱登记升级与 VM 反向调用必须专门评审，不能延用现有大锁 sync。

**O2 · 独立文件共享状态对象。** 保留多个 inode/打开文件包装，按稳定文件身份共同引用一个 FileState（已确认共享状态概念名，具体 Rust 类型/字段待 R05 固定）；该对象统一管理页索引、逻辑长度、别名登记、同步目标及共享错误；页对象持世代、脏状态与单页在途记录。inode 做 VFS/元数据适配，底层 BackendOps 按统一范围协议执行实际 I/O、长度更新和 flush，VM 做映射维护，页/文件协议不分散在 syscall 和具体 ext4 包装中。

```mermaid
flowchart LR
    I2[FD / inode 包装] --> F2[唯一 FileState]
    V2[VMA 登记令牌] --> F2
    R2[FS 身份索引] -.弱查找.-> F2
    F2 --> P2[Page / 世代 / 在途]
    F2 --> A2[别名弱索引]
    F2 --> W2[有限同步目标 / 等待者]
    F2 --> B2[窄 BackendOps]
    A2 --> M2[VM 修改 / HAL]
```

普通写、共享缺页和同步均先获得该对象/页引用；它是页状态的单一来源。VMA 持登记令牌并强持文件状态，文件状态只弱持令牌/VM；在途票据强持本轮页/快照/后端生命期，完成或失败后按协议释放。BackendOps 不反向强持包含 FileState 的 inode/namespace，防止引用环。身份弱索引本身不承担脏数据保留；**脏页/未完成工作还须由缓存保留引用或在途 owner 持有，不能因最后一个 FD/VMA 消失而丢弃脏数据**。清洁回收及失败残留的预算/退出规则留详细评审。

优点是无需把 VFS inode 对象唯一化等同缓存身份唯一化，生命周期和跨层测试点较集中；成本是增加状态/后端适配边界、Arc/Weak/登记元数据，改造现有 cache()/read_page_at 等调用。它不是把原 PageCache 改名：状态、映射成员和有限同步覆盖的所有权及反向依赖必须真正收敛；不同时保留原 Page dirty 与新权威状态而靠调用者手动同步。

**O3 · 文件协调服务与有界命令队列。** 按文件身份设置协调服务，利用现有执行器运行工作任务；同步/截断/写回调度以带完成票据的命令交给服务，服务管理文件级顺序及页状态/别名协议。普通写和映射写仍须直接遵守页门禁并先发布修改通知，不能把用户每条内存写指令变成队列命令。

```mermaid
flowchart LR
    S3[syscall / 后端变更请求] --> Q3[有界命令队列]
    Q3 --> C3[文件协调服务]
    C3 --> P3[统一页状态 / 别名 / 预算]
    F3[缓存写 / 映射故障通知] --> P3
    C3 --> B3[快照写出 / 后端 flush]
    C3 --> T3[每请求完成 / 错误票据]
    T3 --> E3[现有 Future / Waker]
```

请求保留明确范围和有限目标，队列不会把所有未来修改自动并入正在等待的请求。可用文件级串行简化重叠同步/截断的控制流，但仍保留页世代与单页在途约束；普通/映射写在快照复制窗口受同样门禁。队列必须有容量与分配失败处理，已接纳请求在 caller 取消后不能丢失必要 I/O；服务有空闲退出/清理与脏数据保留 owner。它适合后续异步 I/O/后台任务较多的演进，但增加任务/队列生存期、背压、取消和额外唤醒，可能过度串行化同文件不同页。不得靠持自旋锁的 worker 阻塞等待，也不引入第二套调度器。

### 所有权、等待与迁移比较输入

| 对象/路径 | O1 | O2 | O3 |
|---|---|---|---|
| 唯一身份入口 | FS 实例中的 canonical inode 索引 | 稳定文件身份→FileState；inode 包装可多份 | 文件身份→协调服务/状态实例 |
| 页内容与脏/在途状态 | inode 内 PageCache/页协议 | FileState 内 Page 协议 | 服务拥有的文件状态与页协议 |
| 全部映射 | inode 的弱登记；VMA 持 inode/令牌 | FileState 的弱登记；VMA 持状态/令牌 | 服务登记；VMA 持状态/令牌，变更须及时进入协议 |
| 同步等待/错误 | inode 方法的有限票据及页 waiter | FileState 的有限目标/页 waiter | 有界请求完成票据；不等所有后续命令 |
| 退出/截断/回收 | 先协调 inode 内页/在途再销毁/更新 | 名称/inode 与状态生命期分离；后端句柄须有效 | 服务排定控制请求，取消与停止协议额外验收 |
| HAL/异常/uaccess | 三者共同要求：先通知再授权、所有别名重保护、锁外等待与重试、相关内核写入也受协调 | 同左，接口围绕状态/页句柄 | 同左；通知快速路径不能等待队列 worker 才记脏后放行 |
| 主要迁移面 | inode 构造/身份唯一化及具体 ext4 与 VM 回调 | cache/VMA/同步入口转到共享状态，新增窄后端适配 | 控制操作改队列、完成/取消/背压与文件服务任务 |

三者的同步流程都须能解释：校验并持有对象→捕获本次有限覆盖/相关在途→锁外等待前一同页写回与预算→短保护窗口内协调写入、撤权/TLB 并复制→原映射仍保留下一次写故障通知→锁外写出快照/后端与设备同步→提交本轮完成或可重试错误→唤醒/清理。这里只列协议义务，**没有宣称已给出无死锁的完整锁顺序或可执行接口**；登记/重验、并发 truncate、uaccess buffer 生命周期和内存分配顺序仍是 R05 的详细设计项。

迁移应保留同一文件只有一套权威页状态的检查点：先验证后端身份/对象生命周期，再迁移获得页入口、映射登记/通知和同步/截断路径；切换前后不得在生产中对同文件并存两套互不知情的缓存。候选均可在隔离导出副本验证，回退为恢复对照源码/输入并保留证据；切回旧版本不表示已完成 B，也不把正确性对照 A 自动合入。

10/29 比较推荐 O2，**11/01 用户已明确接受 O2**；未选 O1/O3 的原因、完整职责与执行边界见 04。检查见 [R03 索引](baseline/stage3-evolution-results.json)。未做内核实现/性能实验，G-B1/2/3 仍 NOT_RUN。

## S3-R05 · 详细协议设计

**2026-11-01 交付 v1 协议设计稿、预算与验证拆解；用户已确认先按原日期检查原型、再决定完整交付日期，真实原型/三门槛尚未执行。** 输入是 [D03-03 已确认的十项约束](04-technical-decisions.md#d03-03-完整决定与技术约束) 与 D03-01 全部合同；不重复复制决定。以下是可评审的协议拆解，尚非已验证实现。用户已在 [04 原决策卡](04-technical-decisions.md#r05--后端会话与最终-unlink已决定) 明确选择后端会话固定＋延迟回收；会话子协议与其余协议已按此收敛为 v1 原型规格；工期处理已按用户所选的“先检查后定完整日期”更新 01/04，下一项为 S4-01 接口/原型评审，不重开已选技术路线。

### R05 固定后端证据与会话取舍

源码均对照本仓库 `a12c0b10c0fabab93c1494ab522c68855e1f01c6`；检查路径/哈希及范围在 [当前 R03/R05 索引](baseline/stage3-evolution-results.json) 的 R05 字段。本次仅静态读取，未运行 unlink/复用故障实验。

| 固定源码证据 | 结论与设计影响 |
|---|---|
| [ext4.c:1439](../third_party/lwext4_rust/c/lwext4/src/ext4.c#L1439) `ext4_fremove`：links==1 时调用 `ext4_trunc_inode(...,0)`，解除名称后 links==0 调用 `ext4_fs_free_inode` | 当前最后一次 unlink 会立即清理内容与 inode；不能仅保留 ext4_file 就宣称会话安全。rename 覆盖目标也须走同一生命周期协议 |
| [ext4.c:1592](../third_party/lwext4_rust/c/lwext4/src/ext4.c#L1592) `ext4_fclose` 仅清 mp/inode/位置；[ext4.c:1672](../third_party/lwext4_rust/c/lwext4/src/ext4.c#L1672) fread 按 `file->inode` 再取 inode_ref | 描述符不是已验证的打开对象固定机制；失去最后链接后的编号复用可能使旧会话指向新对象，属于待动态验证的风险 |
| [ext4_fs.c:855](../third_party/lwext4_rust/c/lwext4/src/ext4_fs.c#L855) 分配初始化清零 inode，[ext4_fs.c:921](../third_party/lwext4_rust/c/lwext4/src/ext4_fs.c#L921) generation=0 | 不能直接以当前 on-disk generation 证明复用隔离；inode incarnation 必须关联受控分配/回收或完整会话固定协议，不能只是任意软件计数 |
| [inode.rs:210](../os/src/fs/ext4/inode.rs#L210) read_at/write_at 按保存路径重新打开；[inode.rs:586](../os/src/fs/ext4/inode.rs#L586) rename 可先 remove 目标，且忽略返回值 | O2 迁移须同时替换旧路径 I/O 会话与错误吞掉路径；原路径失效后不能据路径找到另一个对象再继续 I/O。来源读取不构成修复 |
| [ext4.c:1330](../third_party/lwext4_rust/c/lwext4/src/ext4.c#L1330) rename 在同一 child_ref 上建新链接并移除原名称 | 原文件 inode 可保持不变，但不能据此推断现有 Rust 包装和替换目标的会话都安全 |
| [ext4.c:1605](../third_party/lwext4_rust/c/lwext4/src/ext4.c#L1605) ftruncate_no_lock 对 size>=原长直接返回，未实现扩展；缓存 end 与各包装 getattr 分别维护 | 统一逻辑 EOF 还需设计扩展/零填充与后端长度提交，不能直接把现有 truncate 包装当完整范围协议 |

两种备选及最终决定单处维护在 04 子卡。**用户已选择后端会话固定＋延迟回收，并要求补 C/Rust 后端回归。** 下节将此决定细化为身份、会话、引用保留、回收及失败协议；这些是待实现/验证的设计，不是当前 C 描述符已经具有的能力。

### R05 后端会话固定与延迟回收协议

**方向已接受，以下为该方向下的详细设计草案。** 本轮不增加内部保留链接、不更换执行器、不先改主内核；C/Rust 修改及原型按必要协议完成后的顺序开展。

**身份与两级唯一化。** 拟使用 `FileKey = (MountInstanceId, backend_inode, Incarnation)`。MountInstanceId 由挂载生命周期注册并持有 MountCore，不能取临时 mp 地址；backend_inode 从受保护的后端路径解析/会话取得，不能用现有 VFS 内存编号。Incarnation 由后端对象登记和受控分配/最终回收转换关联，不能拿 generation=0 或每次 open 任意分配的编号替代。对已存在文件首次建立登记时必须在后端许可内唯一建立；重复 open、hardlink 和 rename 读到同一登记。只在旧对象已完成回收后允许新分配建立新 incarnation；计数溢出拒绝新登记，禁止回绕复用。身份记录在对象存续期间的保留与内存上限一起计费，不为省表项丢掉仍需验证的 incarnation。

解析并取得有效会话固定之后，释放后端执行许可，再通过 FileState 注册槽位 `Initializing / Live / Retiring` 做第二层唯一发布。竞争者取得的临时固定有明确回滚路径；不能在持注册自旋锁时进入 C/等待后端。旧槽位退出时校验完整 FileKey 及发布令牌，不能仅按 inode 删除新槽位。随后每个偏移仍通过唯一 Loading 槽位装页；后端身份唯一化不替代页唯一化。

**会话接口边界。** C 侧新增受控会话/固定记录，Rust 侧以不可随意复制的 `BackendSession` 封装；不把原 `ext4_file` 的裸结构复制当作引用计数。拟提供的语义入口如下（具体 C ABI/Rust 签名在实现前定稿）：

| 入口 | 前置条件与结果 |
|---|---|
| 解析并固定 / 克隆固定 | 在后端执行许可内解析并验证对象，建立或复用 identity 记录，再增加固定计数；失败不发布半初始化句柄。每个克隆固定对应一次明确释放 |
| 按偏移读写 | 验证 MountInstanceId、inode、incarnation 与会话有效性，再按偏移操作；打开文件描述的位置独立维护，不依赖共享后端 fpos。现有 C/Rust seek 都限制超过 EOF，不能直接复用为任意偏移写接口 |
| 修改长度 | 只能由持有对应范围变更许可的内容协调路径调用；涵盖扩展、零填充与缩短，成功后由 FileState 统一提交逻辑 EOF。不能根据某个包装的缓存 fsize 单独判定 |
| 后端/设备同步 | 按挂载/会话定位设备，不重开旧用户路径；保持页写回完成、后端缓存同步、设备 flush 三种结果的区别 |
| 关闭 / 释放固定 | 是明确、可报告错误的生命周期操作；成功与失败都使调用方知道谁继续负责会话及回收。不能简单清字段然后遗失未处理责任 |
| 最终回收 | 对完整身份与回收状态检查通过后才截断、释放块和 inode；不允许新的 I/O/固定穿过回收入口。失败移交保留责任并重试，不能把不确定释放的 inode 当作可复用 |

拟以**后端执行许可**保护该 lwext4 实例的共享内部状态和会话表，许可在锁外等待取得；C 调用期间不持 FileState、页表或页状态自旋锁。当前 [C 挂载锁宏](../third_party/lwext4_rust/c/lwext4/src/ext4.c#L61) 仅在 os_locks 存在时工作，[Rust 挂载路径](../third_party/lwext4_rust/src/blockdev.rs#L219) 未注册 `ext4_mount_setup_locks`，设备回调 lock/unlock 也为 None，不能把宏存在当作已有互斥证明。初版后端许可可串行化必要 C 操作，**不持有文件级大锁等待磁盘，也不串行化不同页的通知、准备、快照与完成协议**。C 内部 helper 不重新获取外层许可；设备回调不能反向等待 FileState/VM。非等待内部路径和可取消的入场等待分开实现。

**状态与引用责任。** 命名链接数、后端固定计数、FileState 外部使用者、已提交操作和保存义务分别计数/表达；其中任意一个非零不等于其余都存在。

| 转换 | 必须成立的条件与处理 |
|---|---|
| 有名称 → 无名称但仍存活 | 最后 unlink 移除名称、更新真实链接数；有打开对象/映射/同步票据/在途操作等有效使用者时保留数据和 inode，不先截断。名字消失不使旧 FD/映射失效 |
| 有名称、外部对象退出 | 干净且无在途/待观察义务才允许关闭会话、回收 FileState 缓存；有保存义务的脏页由保留根继续持有，失败仍保留并施加有界背压 |
| 无名称、外部使用者退出 | 先阻止新增使用、处理所有已提交 I/O/同步票据、撤销适用映射并完成 TLB/引用排空；满足最终删除条件后，通过明确转换丢弃不再具有保存义务的数据，再回收对象。不能在最后 unlink 当下套用此规则 |
| 会话固定归零 → 准备回收 | 无名称且无有效使用/在途/保护责任，身份状态进入 Reclaiming；在块/索引/位图改动前检查，而不是写坏后才检查固定计数 |
| 回收成功 → 允许新分配 | 完成必要后端元数据处理，移除旧 identity/发布槽位并使旧令牌失效；编号后来复用时得到新 incarnation，新 FileState 不继承旧页、映射和错误 |
| 回收或提交结果不确定 | 进入保留的 ReclaimFailed/需校验状态；将错误交给应观察者，在后端许可内确认实际元数据状态后再继续。保留记录本身并不能阻止底层位图重分配，位图释放/分配入口也必须参加协议；不能靠“失败了就 retry free”避免双重释放 |

FileState 的强保留集合由**外部运行时保留根**拥有，按挂载分组；MountCore 不反向强持该集合。引用方向为 `运行时根 → 保留 FileState → 页/BackendSession → MountCore`，MountCore 只弱查找 FileState；页不强回指 FileState；VMA 强持 FileState，登记弱持 VM。这样避免把“按挂载分组”误实现成 MountCore→FileState→MountCore 强环。

显式 close/unmap/退出路径在移除最后使用责任前，必须把仍待完成的工作交给保留根或已提交操作；预留守卫取消只回滚未提交资源。完成任务可在现有执行器运行，所持会话/页/快照保持有效，完成后释放预算并唤醒。最后一个 Arc 的 Drop 不承担异步持久化；在有责任的状态下根引用已存在，不依赖 Drop 临时分配一个“救援”任务。

**全部破坏性入口。** 本次补查固定源码，以下入口都要在 C/Rust 后端回归中覆盖；不能只补 `ext4_fremove`：

| 源码入口 | 协议接入 / 回归要求 |
|---|---|
| [普通最终 unlink](../third_party/lwext4_rust/c/lwext4/src/ext4.c#L1439) | 把移除名称与最终截断/释放分离，保留有效会话；非最后硬链接不破坏内容 |
| [打开中的 O_TRUNC](../third_party/lwext4_rust/c/lwext4/src/ext4.c#L1078) | 解析/固定阶段不提前截断：先取得唯一 FileState，再按范围变更协议执行原 O_TRUNC；O_CREAT/O_EXCL/权限校验仍按原调用语义处理，不静默丢 flag |
| [显式 ftruncate](../third_party/lwext4_rust/c/lwext4/src/ext4.c#L1605) | 与范围门禁、在途写回、统一 EOF 协调；保留会话不等于禁止合法截断。回收意图与主动内容截断必须区分 |
| [rename 覆盖目标](../os/src/fs/ext4/inode.rs#L586) | 源对象保持身份，原目标若仍打开/映射则进入无名称存活；不能继续在包装层 remove 后吞掉 rename 错误。名称操作失败要报告实际错误并协调真实链接/固定状态 |
| [递归目录删除的子文件释放](../third_party/lwext4_rust/c/lwext4/src/ext4.c#L2994) | 当前路径直接截断、把 links 设零再 free，须走共同受控删除 helper；不能绕过子文件其他硬链接或会话。目录自身的回收另外按类型校验 |
| [创建失败回滚](../third_party/lwext4_rust/c/lwext4/src/ext4.c#L995) | 未发布对象的失败释放仍需校验初始化/固定状态；不能影响另一条已发布会话，不留下虚假 Live/incarnation |
| [inode 回收与位图释放](../third_party/lwext4_rust/c/lwext4/src/ext4_fs.c#L933) | 在释放间接块/扩展属性/位图前拒绝有固定/责任的对象；核对 allocator 的实际释放结果，禁止旧 token 经新 inode 继续 I/O |
| [卸载](../third_party/lwext4_rust/c/lwext4/src/ext4.c#L444) | 有活会话/保存责任时拒绝或显式排空，不能先释放 bcache/设备。当前 mounted 标志与 Drop 中的 umount 不能代替该证明 |

rename 的运行时错误/回滚与元数据提交结果需要随实现细化；当前未声明已解决原有 rename 的全部原子性问题。不得以本次会话改造降低既有兼容语义，也不新增掉电恢复保证。mkfs 的 allocator 调用属于离线格式化，必须保证不能对有活挂载/会话的设备执行，不能把它混进运行时绕过入口。

### R05 C/Rust 后端回归计划

下表是必须实现的回归任务，**全部 NOT_RUN，当前没有可宣称通过的 C/Rust 会话实现**。C 层用可丢弃 ext4 镜像和实际 allocator 验证对象内容/编号；Rust 层验证 FFI 所有权、统一发布、取消和错误传播；最终分别在 RV64/LA64 内核路径复验。主机模型或 C 单元结果均不代替三门槛。

| 用例 | C 后端证据 | Rust / 内核衔接证据 |
|---|---|---|
| 重复打开、hardlink、rename | 同一对象固定记录与 incarnation，链接变化不换对象 | 多包装同 FileState/同偏移页；交叉写读/同步一致 |
| 最终 unlink 后旧句柄读写 | 名称不存在，旧对象内容仍可读写；未截断/未释放 inode | FD 与映射继续访问原内容，不按旧路径重开；fsync 仍能定位正确设备 |
| unlink 后同名创建 | 新名称属于独立对象，不影响旧会话 | 旧新 FileState/缓存/错误分离，旧映射不读到新文件 |
| 最后会话退出并编号复用 | 真正回收后允许 allocator 复用编号，新 incarnation 不同；未观察实际复用则不能把本项记 PASS | 注入旧令牌被拒绝，旧完成事件不能清新页/删除新注册槽位 |
| 多固定与释放顺序 | 克隆/关闭计数平衡，部分关闭不能提前回收，重复释放有受控失败 | Arc/显式会话守卫各自职责，临时初始化固定与竞争失败回滚 |
| rename 覆盖仍打开的目标 | 源与旧目标各保持正确身份和生命周期；注入名称操作失败 | 原目标 FD/映射仍读旧内容；返回真实错误，无误释放 |
| O_TRUNC / 显式缩短和扩展 | 零填充/长度结果正确；固定只延迟回收，不绕过内容截断 | 另一个包装、映射、写回看到统一 EOF；旧快照不能越过已完成截断 |
| 目录删除、剩余硬链接 | 子对象按真实链接数和固定状态处理，不强制 links=0 破坏其他链接 | 既有合法删除行为保留，活映射/另一名称无失效缓存 |
| 分配、初始化、发布失败 | 分配/链接/固定失败逐点注入，未发布对象不泄漏/不变成 Live | 唤醒竞争者、回滚预算/临时固定，取消不留下孤立初始化槽位 |
| 回收分步失败与重试 | 截断、元数据写入、位图释放各点故障，状态可校验；无双重 free/旧编号误用 | 错误独立可观察、责任保留、预算有界，设备恢复后可继续收尾 |
| 同步取消与已提交操作 | caller 退出后已提交 I/O 仍有有效会话并完成 | 快照/票据/会话引用最终释放，等待者得到完成或错误，无引用环 |
| 卸载、资源与计数溢出 | 有活固定/未完成回收不能释放挂载资源；达到登记上限受控拒绝 | 根引用/会话/登记/票据计数回到预期，ENOMEM/ENFILE/设备错误不假成功 |

当前 BlockDevice 的部分读写接口无 Result，lwext4 的设备回调对返回字节数也需逐项校验。设备错误/短写回归须从可观察的底层错误路径贯通到 C、Rust、同步票据，不能只在页完成层伪造 EIO。对应适配是既定错误合同的必要工作，尚未实施。

实施检查点依次为：先实现并复核 C 会话/回收及固定镜像回归 → Rust 会话封装与身份/发布/错误回归 → 与 VM/trap/uaccess 原型及三门槛联合验证。该顺序是任务依赖，不是已经进入原型或完整整合的声明；必要的 R05 其他协议仍须先闭合。

### R05 接口与状态契约

本节把前轮草案收敛为 **v1 原型设计规格**；是已选 B＋O2 内的设计细化，尚未实现/验证。具体 Rust 类型布局和 C ABI 在 S4-01 对照规格落实，不要求用户重新选择路线。

| 对象 / 入口 | 状态与契约 |
|---|---|
| `FileRegistry::resolve_or_create` | 后端有效身份/会话先建立，再唯一发布 `Initializing → Live → Retiring` 槽；初始化票据有取消/失败完成者。注册锁内不进 VM/后端，不等待；退出校验完整身份与发布令牌 |
| `FileState::get_or_load_page` | 同偏移预留唯一 `Loading → Resident / Failed` 槽，锁外读取；竞争缺页共用槽。失败唤醒竞争者并返还预算，发布前重验范围/EOF；旧装页不得复活已截断页 |
| `FileState::begin_sync` | 取得范围生存期许可，捕获固定目标向量、相关在途操作及错误观察起点，返回有界票据；不重新扩张目标 |
| `FileState::change_length` | 有限范围变更先关闭冲突的新许可、排空已接纳的使用/写回、撤销适用映射/TLB，再完成后端长度与统一 EOF 提交；缩短/扩展/O_TRUNC 同协议 |
| `Page::try_write / try_grant_mapping_write` | 锁内仅短状态检查与许可预留；无法继续返回含强引用/事件令牌的 Retry，确定失败返回分类错误。普通写与内核写映射页均先通知 |
| `Page::prepare_writeback` | 页级独占快照门禁、全部别名撤权/TLB、稳定复制；发布一个完成者负责的 WritebackOp。同页直至结果提交最多一个在途 |
| `Vm::resolve_access` | 返回 `Ready(AccessLease) / Retry(WaitToken) / Error(FaultReason)`。锁外等待后从地址重新解析，检查 VMA 有效期、权限、文件偏移、EOF 与页身份 |
| `Hal::arm_next_write / grant_after_notice` | 撤权与 TLB 确认后下一次共享写先进入公共层；恢复仅针对已通知、已重验的映射。RV 撤 W；LA 协调软件 W、D、PME/TLB，不提前放行 |

页状态使用 `mod_gen`、`written_gen`、`pending`、`inflight: Option<Op>`，并有 `writer_count / grant_count / snapshot_closed`。`pending=false` 可以与 `inflight!=None` 同时存在，表示这一轮已有快照、尚待完成。保存义务由 pending、在途及后端/错误责任共同决定，不能用单个 dirty 位代替。

一次新修改轮次在上一轮已封入快照/页干净后首次取得写许可时开启；同一已开放轮次中的连续 CPU store 无需逐条递增。复制封入 `snapshot_gen` 后，后续修改开启更高轮次；旧完成只提交自己的 written_gen，不能清掉更高轮次的 pending。失败恢复 pending 并保留错误/重试依据。页世代、操作 ID、同步票据 ID、映射有效期和错误序号分别维护；计数使用 checked increment，耗尽时停止新的授权/提交并保留既有责任、返回受控错误，不回绕比较。

### R05 模块迁移与兼容入口

| 修改入口 | v1 必要迁移 |
|---|---|
| VFS / ext4 包装 | 增加统一 FileState 获取与异步内容/同步协调入口，多个 Ext4Inode 不再各持权威 PageCache；其他后端按原能力或明确不支持处理，不要求整套重写 VFS |
| `os/src/syscall/fs.rs`、分派 | fsync/fdatasync 改为可等待协调，分派显式 await；fdatasync 允许保守同步相关元数据。保留既有目录同步回归，目录后端同步也在锁外取得后端许可 |
| `os/src/syscall/mm.rs`、分派 | msync 从 sys_temp 占位迁入实际范围校验/票据/等待/后端同步路径，不能继续返回占位成功 |
| `os/src/mm/vm/uvm.rs` | 缺页装页、首次/再次写通知、fork/split/mprotect/unmap/退出统一登记事务；旧 Result<(),()> 改为 Ready/Retry/Error 的可传播结果 |
| `os/src/trap/mod.rs` | 在已有异步 trap 外层等待 Retry，不能在 with_mut_vm_space 闭包中 await；恢复重走地址解析，错误按分类信号处理 |
| `os/src/mm/user.rs` 及写用户内存调用者 | 将异步准备与不挂起的短复制分开，逐项清点 read/pipe/socket/信号等所有可能写共享文件映射的路径；不让裸用户切片/写访问许可跨 await。页固定/Clone/Drop 释放与中途取消一并回归 |
| HAL / 后端 / 块设备 | RV/LA 重观察与 PME 路径、C 会话/回收、Rust FFI 和设备 Result/短计数贯通；源版本/许可声明保留，新增修改注明来源与范围 |

用户内存写许可只在已准备数据的短复制期间持有。以 read 为例，等待源文件/pipe/socket 数据时先写内核中转缓冲，数据就绪后才取得用户目标写许可；不能提前拿着共享文件页写许可睡眠等待外部输入，使 fsync 反等尚未发生的用户复制。copy-in 也先暂存，再取得目标文件门禁。S4-01 以调用者清单验证所有写入口，没有覆盖的路径不得先通过 G-B3。

### R05 锁与等待依赖

**短锁顺序为 VM → FileMeta → PageMeta，或 VM → PageMeta、FileMeta → PageMeta；不存在反向嵌套。** 这是设计规则，真实代码还需锁断言与运行验证。FileMeta 保护索引/统一范围/登记/错误短提交；PageMeta 保护页状态与该页等待登记。注册、运行时保留根、预算和后端入场均在上述短锁之外预留/处理。每次只锁一个 VM；多个页门禁按文件偏移排序申请，不能拿着后一页反等前一页。

```mermaid
flowchart LR
    V[VM 短锁] --> F[FileMeta 短锁]
    V --> P[PageMeta 与页事件]
    F --> P
    R[范围生存期许可] -.先取得.-> G[页快照逻辑门禁]
    G -.释放所有短锁后逐一操作.-> V
    O[已提交操作] -.无 VM 或页表短锁.-> B[后端执行许可与 I/O]
```

图中实线是可嵌套短锁，虚线是不同阶段的持有/调用关系。页快照门禁持有者可以锁外逐一访问 VM，但 VM 路径只尝试页许可，**持 VM 锁不能等待页门禁**。因此没有 VM→等待页门禁→等待 VM 的循环。

范围生存期许可为共享使用计数：同一文件不同页、重叠同步均能同时持有，唯一阻止的是冲突的截断/最终回收。同步从目标截取至最后后端同步完成持该许可，固定本次 EOF；需要变更 EOF 的扩展写也参加范围变更。变更排队后不接纳新的独立使用者，已有票据只可为其有限目标派生子许可；不能持父许可等待一个被变更队列挡住的新独立许可。已提交操作持子许可至完成，故 caller 取消仍不能让截断越过旧 I/O。

所有 `.await` 前释放自旋锁、VM/PTE 锁和用户裸切片借用。预算先于页复制窗口申请，不能占着复制门禁等待可由该页写回释放的预算。后端许可入场时没有短锁；Op 入场时一并预留完成/错误/唤醒记录；完成者不再申请新内存或预算，不申请 VM/快照门禁/新的范围许可，先发布共享错误（如有），再短提交页/Op 结果并唤醒，避免页完成先可见而对应错误尚未登记。

等待令牌在同一事件锁内完成“检查条件→登记 waker→再次检查”，返回 Pending 之前不留条件/登记空窗；状态变化在该锁内提交，取出 waker 后锁外唤醒。恢复必重验，spurious wake 只触发重试。取消按登记 ID 注销，早到通知保留在条件/事件版本中。页写回、装页、范围排空、预算和初始化等待遵循同一模式；禁止 `block_on` 在内核中忙轮询替代可调度等待。

### R05 映射、快照与撤销协议

1. 映射登记与地址有效期先于实际写授权，登记包括 VM 身份、VMA incarnation、虚拟范围/文件偏移与类型。fork、split、mprotect、unmap、退出、地址复用均通过登记事务更新。初次共享映射只能只读安装或先通知后授权；MAP_PRIVATE 的 COW 页使用独立私有状态，但源文件映射仍参加截断/失效。
2. 写故障先在 VM 锁内识别文件/登记并生成重试意图，释放 VM 锁，在锁外准备范围许可、首次脏预算和保留责任；再取得 VM 锁，重新验证登记/权限/EOF，在 PageMeta 内非等待检查快照门禁并预留 `grant_count`，先记修改轮次/脏状态，再安装 PTE、做必要 TLB 操作，最后释放 grant 预留。预留失败不能持 VM 锁去等待或分配。快照关闭与授权预留按同一页状态排序，已接纳的授权必须完成/回滚后计数归零。
3. 快照先取得快照/在途预算及范围许可，关闭该页新的普通写和授权入口，锁外等待 `writer_count=grant_count=0`。已可写映射仍可能写，因此还必须撤销全部相关共享别名写权限并确认 TLB；单靠页门禁不能复制。
4. 关闭门禁后新增登记只能安装受保护的共享 PTE；不能获得实际写权限。因此枚举时已存在的可写别名是有限集合，新只读登记无需反复扩大复制目标。逐 VM 操作前后验证登记有效期；弱引用失败必须由 VM 退出/撤销已完成证明解释，否则保持保护并按错误/重试处理，禁止假定安全。
5. 全部既有授权排空、PTE 撤权与 TLB 确认后复制一页，后端持独立快照。打开普通写/通知入口，**不统一恢复各别名写权限**；下一次写故障再通知和单独授权。复制期间无普通写许可、无有效可写 TLB 别名，不新增可写别名。
6. 解除映射先标 Revoking、撤 PTE 并完成必要 TLB/访问许可排空，再提交 Detached 并移除登记。地址重用取得新 VMA incarnation；旧登记令牌不能操作新映射。退出路径要完成这条链，不能把 Weak 升级失败当作撤销证明。

同一页的后继写回在旧 Op 的 I/O 及结果提交后才能开始；不同页各自推进。后端可能因 lwext4 共享状态串行化，单独计入开销，不因此持 FileState 互斥锁遍历映射、复制并等待磁盘。

### R05 有限同步目标与错误观察

**截取边界。** fsync/fdatasync 先取得描述对象和范围许可，校验 EOF/溢出；msync 先校验地址、flags、连续覆盖、映射类型并转换文件偏移，再取得对应许可。FileMeta 内一次取得当时有限 Resident/Loading 页集合；对每页在 PageMeta 短截取 `target_gen`、相关 `entry_op` 强引用及当时有效内容范围。写修改发生前必须已发布对应页，故截取前的修改不会位于集合之外。仍在 Loading 且未发表修改的页不是既有脏目标，但保留其生命周期并确认没有隐藏在途责任。干净、无在途页无需复制。

目标向量在预留容量内一次捕获；索引/逐页短锁里不做 I/O、不遍历 VM。页集合受缓存上限约束，不以反复扫描当前 dirty 集合代替目标。不同页的截取不是文件原子快照；每个目标至少覆盖进入截取前的既有修改，可以包含复制前随后到达的修改。范围许可防止 EOF/截断使旧目标失效，普通范围内的后续写入仍可继续。

**满足条件。** 票据保存固定 target_gen 和 entry_op；即使 pending=false，也等待本次应关联的在途操作。若已有 Op 覆盖目标则关联它；否则等同页前一 Op 完成后，至多提交覆盖该目标的一轮后继快照。快照可以覆盖更新世代，但不因此提高票据原目标。写回失败使关联票据失败，重试交给后续同步/显式重试任务，不能在一次调用里无限 retry 或追逐未来 dirty。目标已写出后仍须完成本次后端/设备同步；无新修改重复同步也必须检查 entry_op 与后端同步责任。

假定调度公平、后端会完成或报错，每个目标只等待有限的入场关联操作及覆盖自身的一轮后继操作；新写入不增加目标数，不能以页再次 dirty 为理由重新排空。范围变更等待这些已接纳的有限目标完成，完成者不反向等待变更许可。物理设备不响应属于 I/O 超时/错误处理，不伪称模型已经证明无条件终止。

**错误账本与观察。** FileState 维护独立 ErrorSeq 和有界错误记录，Op 保存自己的最终结果；每个打开文件描述有自己的观察位置。dup/fork 若共享同一打开描述，则沿用其约定位置；已进入的每个同步票据独立保存当时 cursor，所以一个调用返回错误不能抹掉另一个已接纳调用应获知的结果。msync 以文件映射绑定维护观察位置，fork 的新映射绑定复制起点、随后独立观察。

新观察者起点为创建时 ErrorSeq；每个票据除自己的 Op 结果外，检查其观察区间的新共享文件错误。文件共享写回/后端错误按文件保守报告，不能因范围外错误已被别人读取而清除。只更新返回调用自己的 cursor，不清全局账本。旧事件压缩为带序号上界的保守 EIO 摘要，落在摘要之前的观察者仍得到错误；不要求无限保存每个错误的原 errno。至多保留每文件 64 个精确事件与一个摘要，活票据自持关联结果；所有这些都参加元数据预算。

| 情况 | v1 行为与责任 |
|---|---|
| 无效 FD / 文件类型 / 地址 / flags / 范围溢出 | 在提交前验证，分别使用既有 EBADF、EINVAL、EFAULT 等可解释错误；不向不支持对象返回假成功。具体兼容 errno 用例在接口评审中逐项对照 |
| 短写、后端或设备失败 | 短写不是整页成功；保留 pending/重试依据，Op/票据返回相应错误或 EIO，后端同步失败不能被页完成掩盖 |
| EOF 末页 | 快照写出字节数按固定逻辑范围裁剪，不将文件扩到整页；扩展先零填充，统一 EOF 仅按协议提交 |
| 普通 I/O 用户缓冲区中途失败 | 已完成字节可按 syscall 规则返回短计数，未完成部分不假成功；若未完成任何字节则返回错误 |
| transient 门禁 / 预算 / 装页等待 | 锁外等待后重验，不直接当 EFAULT 或 SIGSEGV |
| 确定无映射/权限错误或文件页不可访问 | 区分地址/权限错误与文件 EOF/I/O 错误；trap 分别走地址错误信号或 SIGBUS 类结果，uaccess 返回分类错误。已有一律 SIGSEGV 的路径必须改造并回归 |

### R05 uaccess、取消与范围生命周期

将用户缓冲访问从持锁内容操作中拆出。普通 write 先用有界中转页分块读入用户数据，再取得目标文件范围/页写许可并复制；普通 read 先把文件数据复制到中转页、释放源页内容许可，再解析并取得目标用户映射写许可。这样同页别名、两个文件互为缓冲区不会构成 A→B 与 B→A 的页门禁等待。跨块重新校验 VMA incarnation/权限/EOF/页身份，不能把一次 ensure_* 的裸用户切片带过 `.await`。

`AccessLease` 持页固定与有效期证明；内核写共享文件映射的 lease 同时计入 writer_count 并记录修改，复制窗口须等它退出。只固定页不等于权限不变或内容稳定。Clone/Drop 对固定数/许可有明确增减，取消在各阶段释放未提交预留；`UserVmPagesLocker` 相关 TODO 必须在 G-B3 前落实到这些能力。用户复制中的底层异常转换不能在锁内重新进入同页的等待路径。

首次形成保存义务前由运行时保留根接管 FileState/后端责任。提交点必须同时移交快照、范围子许可、预算及完成者所有权；caller 取消只注销其等待/票据观察，不取消已提交 I/O。完成者提交结果后依次释放快照/预算/子许可、唤醒；失败脏数据仍由根持有，按配额背压。未提交取消回滚 Loading/准备状态与预算。最后 FD/VMA 退出仍遵守前节会话固定/最终删除协议，不依赖 Drop 做异步持久化。

### R05 数值预算与分配失败

以下为 **v1 单核原型配置**，用于建立有界失败和观测，不是已测最优值或对生产容量的承诺。源码实际 KERNEL_HEAP_SIZE 为 256 MiB（注释写 64 MiB 已过时），运行锁为 1 GiB；本轮不修改堆大小。预算只约束本设计新增资源，其他内核/设备缓存仍单独计量。物理页、对象配额与实际分配字节同时收费，不能仅凭理论数量声称不会 OOM。

| 资源 | 全局上限 | 局部上限 / 失败策略 |
|---|---|---|
| 居留文件缓存页（含 Loading） | 16384 页 = 64 MiB | 每文件 8192 页；先回收可回收干净页，保留脏/在途/固定页，不能通过重复装页突破上限 |
| 待保留脏页 | 8192 页 = 32 MiB，属于上行居留页子集 | 每文件 4096 页；形成新脏轮次/实际写授权前收费，同一页的 pending/在途/保存责任去重收费，旧完成遇新脏不得退还该页额度；不足时驱动有限写回后锁外等待，确定设备失败向调用者报告 |
| 独立快照与在途 Op | 64 页/64 Op = 256 KiB | 每文件 8；全局保留 4 个进展用槽，普通票据最多用 60，回收/配额推进不能等待自己占满的槽 |
| 用户中转缓冲 | 16 页 = 64 KiB | 每任务最多 2 页；分块处理，不按用户长度无限分配 |
| 活 FileState / 后端身份与会话记录 | 4096 个活状态 / 8192 个后端身份记录 | 身份记录含未完成回收/错误责任，达到上限拒绝新入场（ENFILE/ENOMEM），不删除仍需区分的旧身份；已干净/无使用者的状态按合法退出协议回收 |
| 映射登记令牌 | 16384 项 | 每 VM 2048、每文件 8192；安装前预留，fork/split 失败回滚，不能先写 PTE 再补登记 |
| 同步票据 / 目标记录 | 32 张 / 65536 个目标 | 每文件 8 张、每任务 4 张、每票据最多 8192 目标；入口预留容量，缺配额锁外等待，可取消 |
| 等待登记 / 精确错误记录 | 8192 项 / 每文件 64 项＋1 摘要 | 等待者退出注销；错误摘要保留观察能力，不能由一次读取清全局状态 |
| 新增协调元数据 | 实际分配总额 16 MiB | 含索引节点、身份/登记、票据、Op、waker、错误摘要等；按 allocator layout/slab 实际占用收费，局部上限不能相乘突破总额 |

配额预留不保证分配必成功。原型须使用可失败的分配/容器预留，不能调用可能进入现有 `handle_alloc_error` panic 的无限增长路径；相关容器/预分配池与最坏节点/页表分配在 S4-01 逐入口落实。预留失败只做无副作用等待/返回错误；分配失败释放预留、撤销半初始化状态并唤醒竞争者，尚未取得保护的共享映射不能被放行写入。

配额推进采用现有执行器上的有限任务，优先完成已接纳操作与脏页保存，不新增 O3 的常驻文件服务。等待队列先入先服务并允许早到通知，变更/回收有防饥饿的入场规则；没有可推进对象或后端确定失败时返回分类错误/保持有界保留，不等待一个不存在的未来释放者。数值调整须有高水位、失败与进展证据，不能通过放弃追踪/丢脏页减压。

### R05 三门槛与交付验收

[有界协议模型](../tests/research/file_state_protocol_model.py)检查固定目标/重脏、登记与 TLB 时序、取消保留、等待与错误观察的有限状态交错，同时要求错误协议能找到反例。模型中原子状态步、有效 TLB 确认、后端完成与公平调度均是假设；不证明硬件、实际字节稳定、真实锁图、后端身份回收或性能。运行入口和界限见 [02](02-build-and-test.md#r05-协议设计核查)。

| 验收任务 | 运行证据必须包含 | 通过标准与当前状态 |
|---|---|---|
| 身份 / 会话 / 唯一装页 | 重复 open/hardlink/rename 的完整 FileKey/State/Page ID；unlink/同名新建/真实 inode 复用；两包装交叉读写/截断；初始化失败与释放清单 | 同时只有一个活权威对象/同偏移页，旧句柄不指向新对象；C/Rust 12 组回归全部覆盖。**NOT_RUN** |
| G-B1 重观察 | 每架构至少 3 轮写→同步→再写；每轮通知、授权、撤权/TLB、快照/完成记录；RV W 与 LA PME/D 分支 | 每次新轮次通知先于实际放行；缺任一架构不通过。真实 HAL **NOT_RUN** |
| G-B2 全别名 | 多映射、多进程、fork/split/mprotect/新建/退出/地址复用；快照关闭与安装、unmap 与 TLB 的受控交错 | 每个可写别名均在有效登记中；撤销前不脱离追踪，Weak 失败有退出证据。**NOT_RUN** |
| G-B3 稳定窗口 / 生命周期 | 暂停在关闭门禁、PTE 撤权、TLB 确认、复制起止点；buffered/映射/uaccess 写、截断/释放、同页用户缓冲、预算/分配失败 | 复制期间原内容不能改变；无自我等待/丢唤醒/悬空引用，快照独立且有界。**NOT_RUN** |
| 端到端与重点回归 | 重叠 fsync、在途再修改、无新 dirty 有 entry_op、失败后重试；EOF/短写/后端设备错误、取消、独立页并发、错误独立观察 | 三门槛均通过后才做完整整合；原回归和新增项全通过才有合入资格。**NOT_RUN** |
| 成本/性能 | 同配置至少 5 样本，稀疏修改、无新修改重复同步（空闲/在途分别），原三负载；写出/复制/缺页/TLB/元数据高水位 | 正确性先通过，如实报告收益不足与代价。**NOT_RUN** |

每个真实用例记录：FileKey/页/登记有效期、目标世代/entry_op、保护与 TLB 确认、复制起止、提交/完成/错误、预算申请/释放、取消/退出责任。测试需受控调度点、故障注入与超时报告，不能以时间 sleep 或一次顺利完成代替关键交错覆盖。

R05 交付的是这套协议规格、预算、依赖/验收任务及 [01 的工期重估](01-progress-and-plan.md#r05-工作量重估与时间盒)。S4-01 逐入口复核接口与分配/等待落实，随后开展隔离原型；不得将模型/文档通过写成 G-B1/2/3 或主内核实现通过。当前实际门槛仍全部 NOT_RUN。

## 10/29 已确认路线与研究边界

用户选择受控 B，完整不变量/同步契约、G-B1/2/3、重点回归和 A/C 使用规则唯一维护在 [04 · D03-01](04-technical-decisions.md#d03-01--文件同步与映射脏状态机制)，排期在 [01](01-progress-and-plan.md)。研究范围是现有 ext4、双架构单核，包含多进程与异步并发；逐页快照无文件级原子/掉电承诺，不能以单核推定无并发。

R02/R03 继续围绕六个架构方面研究，但必须满足已选 B：唯一文件页状态与全部别名身份、HAL 重新观察写入、页锁和映射保护形成稳定窗口、快照后仍待下次故障通知、同页在途顺序/世代完成、有限同步目标、错误/截断/回收/内存预算及异步等待边界。具体模块、接口、锁顺序、同步覆盖点和快照预算数值还需 R05/S4-01 评审，不把这些设计细节从旧模型自动推导成已证事实。

旧隔离原型仅取消 clean 页跳过，旧 13 项模型以理想重保护/稳定快照为假设；二者不能证明已选受控 B 的三门槛或完整正确性。主内核仍有原失败，前置验证均 NOT_RUN。当前机读状态见 [决策索引](baseline/stage3-decision-status.json)，历史结果及哈希保持原样；其中当时的未选定字段不覆盖 10/29 用户决定。A 仅独立对照/经重评后的备选，C 本轮不推进。

## 对照版本与输入

下表描述第三阶段输入审计时点；研究/文档后来纳入 GitHub 交接提交，不能把旧“未提交”字段误读为新版本仍有相同未提交状态。生产内核相对 a12c0b1 的变化以实际 Git diff 为准。

| 对象 | 固定值 / 用途 |
|---|---|
| Chronix | `413b2c0f774c3e88f426ae7a1024cabcdc1a821c`，来源与机制对照，不作为当前 AlphaOS 性能成绩 |
| AlphaOS | `a12c0b10c0fabab93c1494ab522c68855e1f01c6`，阶段 1、2 功能/性能起点；本轮内核与 guest 输入未变 |
| 工作树 | 已有第三阶段计划与共同决策规范修改；本轮另加输入核验工具和现状分析。未提交，不称为干净检出 |
| Rust / 构建 | nightly-2025-01-18；两架构 release，默认 net 开、SMP/autotest 关。版本字段见 config/project.json |
| C 依赖 | third_party/lwext4_rust 源码覆盖；musl 工具链及归档 SHA-256 见 config/native-toolchains.lock.json，不使用 vendor 静态库 |
| 运行环境 | QEMU 8.2.2，virt、1 GiB、单核；RV 显式 OpenSBI、LA 直接加载 ELF。完整参数/程序哈希见 tests/runtime.lock.json |
| 测试盘 | 历史父盘加入自建双架构 initproc/ABI probe，派生盘 SHA-256 `52fab879a1fdd79081fcd6952f571843098d510b42e402e2ffe230ef183f4a79`，不是正式镜像 |

完整输入清单记录内核、HAL、utils、C 包、user、guest probe 与构建/运行锁的逐文件哈希，并逐字节对比 AlphaOS 对照提交。S3-01/02 未测性能；S3-03 的探索性基准见后文，没有改进版对照，不报告性能提升。自动化工具的新增也不等于内核机制变化。

## 模块调用与所有权

```mermaid
flowchart TD
    H[HAL 入口 / trap / 页表与指令] --> K[pre_main / main 公共初始化]
    K --> E[executor / processor 运行队列]
    E --> T[TaskControlBlock / UserTaskFuture]
    T --> U[用户程序]
    U --> R[user_trap_handler]
    R --> S[syscall 分派]
    S --> V[FdTable / File / Dentry / Inode]
    S --> M[UserVmSpace / UserVmArea]
    R --> M
    M --> P[文件 Page / 物理帧]
    V --> P
    V --> C[lwext4 Rust / C]
    C --> B[块设备 / VirtIO]
```

这是一套共享主干、双架构 HAL 的内核；用户任务通过异步 future/runnable 执行。图中箭头表示调用或访问，不表示独占所有权。

| 状态 | 实际持有者与同步边界 | 尚未证明的性质 |
|---|---|---|
| 任务与进程资源 | [TaskControlBlock](../os/src/task/task.rs) 持有 VM、FD、信号、父子关系等；Shared 为 Arc<SpinNoIrqLock<T>>，父/leader 等使用 Weak；部分当前任务字段为 UPSafeCell | Arc 只解决生存期，不证明跨核可变访问安全；fork 按 CloneFlags 决定资源共享，不能笼统称为完全复制 |
| 地址空间 | [UserVmSpace](../os/src/mm/vm/uvm.rs) 持有 PageTable、区域 RangeMap 和 brk；UserVmArea 持有映射文件/共享内存及帧引用 | VMA 生命周期、截断、解除映射与共享页写回的联合不变量待建立 |
| FD 与打开文件 | FD 表持有 File；[FileInner](../os/src/fs/vfs/file.rs) 持有 Dentry、AtomicUsize offset、flags 锁；Dentry 提供 Inode | 原子 offset 不等于整个 read/write/append 操作原子；当前未做并发共享 FD 验证 |
| 缓存与后端 | [Ext4Inode](../os/src/fs/ext4/inode.rs) 持有锁保护的 lwext4 文件对象及 Arc<PageCache>；[PageCache](../os/src/fs/page/cache.rs) 持有页表 BTreeMap 的锁和原子 end | 页内容并非由 BTreeMap 锁统一保护；缺页和缓存 get/insert 并非一个原子事务，多核重复装页风险待测 |
| 物理页与脏状态 | [Page](../os/src/fs/page/page.rs) 持有帧引用及原子 dirty；VMA 也可持有相同帧引用；PTE 有硬件 dirty 状态 | PTE dirty 与 Page dirty 是不同状态，尚无经过验证的统一状态协议 |
| 调度 / 设备 | executor 的 runnable/waker 与 processor 队列协作；SMP 队列只选在线 CPU。串口采用 inner→uart 锁顺序，输出共用 HAL stdout 锁 | 现有 LA 双核串口超时原因未定；不能用局部锁修复推断整体多核稳定 |

来源位置：[启动初始化](../os/src/main.rs)、[执行器](../os/src/executor/mod.rs)、[处理器](../os/src/processor/processor.rs)、[HAL](../hal/src/lib.rs)。本节只描述既有边界，不是新设计。

## 关键调用链

**1. 启动到用户任务。** HAL define_entry → pre_main：首核 mm::init，副核等待 KERNEL_READY 后启用公共页表 → main 初始化 processor/trap/device/FS → spawn_kernel_task → add_initproc → spawn_user_task → executor::spawn / runnable 队列 → run_until_shutdown。用户异常进入 user_trap_handler，syscall 分派后将返回值写回 TrapContext。LA 链接/入口和 RV 固件路径各自固定，用户态加载由共享主干处理。

**2. 文件写入到持久化。** user_trap_handler → syscall → sys_write：FD 查找及用户缓冲区校验 → Ext4File::write → Ext4Inode::cache_write_at → PageCache 查找/分配页 → 修改页、置 dirty、更新 end。后续 sys_fsync → FD/类型检查 → Inode::sync → Ext4Inode::sync：遍历脏页、按 EOF 裁剪、检查后端短写 → write_at → lwext4 → file_cache_flush → 块设备 flush → VirtIO。write 成功表示缓存路径完成，不等于设备持久化完成。fsync 当前保守保留 dirty，不把它当作已有并发写回协议。

**3. 文件映射到物理页。** sys_mmap → UserVmSpace::alloc_mmap_area 创建区域 → 用户访问缺页 → user_trap_handler → UserVmSpace::handle_page_fault → UserVmArea::handle_page_fault → UserMmapHandler::handle_lazy_page_fault。共享文件分支 map_shared_file → Inode::read_page_at → PageCache 页 → 映射同一帧；私有文件分支 map_private_file 在适当路径分配/复制帧并结合写保护处理。匿名 CoW 现有 probe 通过，不代表文件映射 CoW 或共享写回完整通过。

## 继承、适配与实际修复

完整逐文件比较保存在输入快照的 provenance.json；相对的是固定迁入清单，不以文件数表示原创程度。

| 归属 | 内容 / 可追溯位置 |
|---|---|
| 主要继承 | Chronix HAL/宏内核、异步任务、VM/CoW、VFS/页缓存、进程/信号/网络等主干；来源与原声明保留于 THIRD_PARTY.md 及来源锁 |
| 工程与平台适配 | Cargo workspace、固定工具链/依赖、双架构构建入口、LA 链接与物理入口、用户链接脚本及 initproc 制盘 |
| 已有功能修复 | fsync/fdatasync FD/类型/flush、Rust CString 释放；副核初始化屏障、在线 CPU 选择和串口同步等；不表示 SMP 缺陷全部解决 |
| 本队验证与工程工具 | 输入/资源锁、真实串口交互、三次独立启动验收、扩展 ABI/有限压力、隔离盘跨启动持久化、准备程度与许可清单检查 |
| S3-01 新增 | 版本/输入核验、来源差异统计、架构/状态所有权和调用链分析；无新内核算法，无性能收益结论 |

## 缺口：事实、推断、待测

| 项目 | 源码或实测事实 | 推断与下一验证 |
|---|---|---|
| 同步接口占位 | syscall/mod.rs 中 SYNC、MSYNC → sys_temp → Ok(0)；fs.rs 的 umount2 直接返回成功 | 接口成功不能代表语义实现。S3-02 功能矩阵必须标占位，后续用边界 probe 分开验证 |
| 共享映射 dirty | uvm.rs 的 map_shared_file 按 VMA 权限映射，初次为 WRITE 缺页时才调用 page.set_dirty；已有有效 SHARED PTE 的写故障分支只改 PTE | S3-03 两架构各 5/5 新 VM 读到旧值，离线盘也仍为旧种子；已确认行为失败，脏状态漏记为有支持但尚未插桩证实的根因假设 |
| 缓存 EOF / 写回 | 旧 PageCache::flush 使用整页写入和 expect；已修复的 Ext4Inode::sync 另行裁剪/传播错误；PageCache::update_end 是 load-max-store | 推断：并发扩展可能发生 end 更新覆盖；需明确所有调用入口与并发时序。不能只优化容器而跳过语义问题 |
| 锁与页生存期 | sync 持页索引锁执行后端 I/O，Page 与映射共同引用帧；普通文件部分错误路径仍 unwrap/expect | 可能扩大持锁时间或把错误变 panic；尚无性能/故障注入数据，先查正确性与锁顺序，再判断优化价值 |
| SMP | 最后实验 RV64 3/3、LA64 2/3；LA 一次 shell 串口交互超时，详细日志保留 | 根因待查，默认单核做对照。不能把这一次超时直接归因于某个锁或调度算法 |
| 覆盖与外部条件 | 分组 probe/有限压力及 8197 字节跨启动场景通过；正式 runner/镜像/实板资料缺，许可未闭合 | 未测路径不能标完整兼容；正式平台、长时压力、掉电与多核验证成本必须纳入后续取舍 |

## S3-02 · 功能矩阵与证据

以下旧 S3-02～04 为 10/27—10/28 的历史研究时点；“未选定/Proposed”等描述保留当时边界。当前受控 B 已于 10/29 确认，未实施/未验证状态见上节与 04。

计划 10/28，实际 10/27 提前执行。完整数据只维护在 [功能矩阵 CSV](baseline/stage3-capabilities.csv)，可在表格软件中按 group、implementation_state、rv/la_runtime_status 筛选；[结果索引](baseline/stage3-capabilities-results.json) 记录版本、计数和真实日志。

60 行是**功能审查项，不是 60 个独立测试或完整 syscall 数**；同一 probe 可为多行提供有限场景证据。矩阵覆盖进程、MM、FS、信号、IPC、网络，并补时间、多路复用及调度；不是穷举全部 ABI。测试使用 libc/应用入口，未做 syscall trace；不能据一个应用 PASS 断言所有列出的内核子分支都执行过。源码列保存文件/行/符号/哈希，双架构各有状态、逐项日志、检查名、证据时点和失败类型；另列已测契约、未验边界和源码限制。

| 实现分类 | 审查项数 | 如何解读 |
|---|---|---|
| COMPLETE 完整 | 0 | 尚无充分依据认证一个广义接口的全部契约，不能把场景通过提升为完整实现 |
| PARTIAL 部分 | 30 | 存在有限验证或明确语义缺口；即使本次场景 PASS，也保留边界 |
| STUB 占位 | 9 | 按功能组计数；返回成功或 fake FD 并未实施目标机制 |
| UNVERIFIED 未验证 | 20 | 有具体实现，但尚未定向验证完整场景；不是“不支持”或“已失败” |
| UNSUPPORTED 不支持 | 1 | 未登记 syscall 编号返回 ENOSYS 的分派路径；这是正常拒绝行为，不是一个已登记功能失败 |

运行状态另外记录 PASS/FAIL/NOT_RUN/SKIP。本次重新运行单核扩展测试，两架构各 15 个检查通过；命令内部也通过 make test（3 项宿主测试及双架构 release）。持久化和双核复用原始日志，不称为本次重跑：8197 字节跨启动场景两架构通过；双核 RV 3/3、LA 2/3。按审查行计，RV 23 PASS/37 NOT_RUN，LA 22 PASS/37 NOT_RUN/1 FAIL；**不能据此计算 syscall 通过率**。

审查还确认：mount 的实际挂载代码被注释；epoll_pwait2 虽有函数体但分派至 sys_temp；eventfd/signalfd/inotify 等入口经 sys_allocfd 分配 fake EmptyFile。这些均标 STUB。listen 忽略 backlog、accept4 未传 flags 等标 PARTIAL；信号、futex、网络未被现有 probe 定向覆盖的场景标 NOT_RUN，不因 shell/网卡启动成功就计通过。

复核入口（在 [02 执行区域](02-build-and-test.md#执行区域)）：

```bash
python3 automation/check_capabilities.py
```

预期 `PASS: capability matrix traceability`、退出 0；核验源码指纹和每架构实际检查，缺日志/源变更/状态不符则 FAIL。它不重跑 guest。重测当前覆盖用 `make validate-runtime MODE=extended`，成功退出 0；引用的新证据仍须人工审阅后更新 CSV，不自动以“最新日志”替换审查结论。本次还用 CSV 副本验证了“无证据伪造 PASS”“源码哈希变化”均被拒绝。

## S3-02 · 问题优先级比较（文件一致性研究已于 S3-03 确认）

以下比较的是**研究方向**，不是 S3-04 要求的同一核心问题的 2～4 个技术方案。这是 S3-02 时提出的研究方向比较；用户随后确认文件一致性为 S3-03 主问题，尚未选择核心机制，不是官方评分权重。

| 方向 | 证据与应用影响 | 价值 / 风险 / 时间估计 | 建议 |
|---|---|---|---|
| 文件读写、共享映射与同步一致性 | msync/sync 确认占位；先读后写的软件 dirty 漏记为源码推断。可能影响依赖映射/同步的应用，尚未实跑这些应用 | 已有 ext4/probe/隔离盘基础，容易形成可验闭环；最小复现与证据准备估 0.5～1 个工作日，机制研究估再 1 日。具体实现成本须比较方案后估计，无性能收益承诺 | **主研究方向，范围已确认**：先证明/证伪缺陷，再谈机制 |
| 双核串口超时与共享状态稳定性 | LA 实际 1/3 超时；会妨碍可信多核测量，根因未确定 | 故障重要，但可能跨串口/中断/锁/调度，先设 1 日定位时间盒，不能保证该时限修复。不能从一次超时推导应换调度器 | 保留独立稳定性线；若正式平台或主方案要求 SMP，提升为前置阻塞 |
| 信号/IPC/网络兼容与通知占位 | 多个功能有实现但 NOT_RUN，部分事件对象为 fake FD；实际目标应用/平台覆盖尚未知 | 潜在覆盖面大，但不宜同时补完整网络/信号/事件模型；先选目标应用最小闭环再估成本，当前不报统一工期或分值 | 次优先补测试，不盲目按函数数补接口 |

估时为基于已有工具与代码边界的粗略时间盒，不是完成承诺；正式配置、最小复现结果或用户需求可能改变推荐。若共享 dirty 假设被证伪或应用不依赖该路径，重新评估问题，不预设必须实现某机制。

### 建议主问题的目标与边界

**问题定义（研究范围已确认，机制未定）：** 在现有 ext4 与文件页缓存架构内，使 read/write、共享文件映射及同步接口的可见性和写回状态具有可说明、可验证的一致契约；当前已有 fsync 场景通过不能替代该契约。

- **目标：** 找到并复现真实一致性缺口，明确页内容、软件 dirty、PTE 状态和后端写回的关系；同步错误可观察，原有文件/进程流程不回退。先正确，再考虑性能。
- **约束：** 保留双架构与现有来源声明，先单核对照；SMP 相关主张必须补并发验证。正式配置和许可遗留保持独立，不以本地测试冒充比赛成绩。
- **非目标：** 重写整个 VFS/ext4、同时更换调度器、一次补全 Linux ABI、掉电/日志恢复保证，或预先承诺提升比例。是否引入新状态机、写回策略与模块划分均未决定。
- **验收草案：** 双架构分别验证普通写→映射读、共享映射写→普通读、先读触页→写→同步→下一 VM 校验，以及同步后再写的重复过程；私有文件映射不能污染后端。补页边界/EOF/截断、非法范围/标志、错误传播；具体语义在调研后确定。原有 15 项单核检查和既有持久化必须不退化。

S3-02 提交的是问题筛选与草案；用户已确认以此开展 S3-03 负载与调研。重要核心取舍仍先展示方案再讨论，没有 Accepted 核心实现方案。S3-02 矩阵保留当时快照，S3-03 的新增场景不能沿用旧 NOT_RUN 结论，应看下列新实验。

## S3-03 · 文件一致性负载与参考调研

用户于 2026-10-27 确认文件一致性为主研究范围；**仅确认研究范围，尚未选核心实现方案**。本节继续使用 a12c0b1 的内核机制，新增 probe 位于 tests/research，不修改已锁定 ABI probe、基盘或运行锁。固定配置见 [负载计划](baseline/stage3-benchmark-plan.json)，来源版本/文件哈希见 [参考清单](baseline/stage3-references.json)。

### 三条负载与测量口径

同一 8197 字节离线种子（全为 0x41），先完整普通读取预热干净 guest 文件缓存；单核、1 GiB、固定 QEMU/固件与 release/net 内核。每配置每架构 5 次独立样本，每样本 writer 与 reader 是两个全新 QEMU，分别使用本样本持久化盘副本。主机缓存不清空、未固定主机 CPU，默认内核日志保留，波动如实报告。

| 负载 | 定时区间：每样本 16 次 | 正确性门槛 |
|---|---|---|
| buffered | 生成模式、lseek、写全 8197 字节、fsync | 同进程精确读回 + 新 VM 精确读回全部内容/长度 |
| shared-write-first | 共享映射首次访问即写入；每次修改三页各一字节并 fsync | 同上，其余字节仍应为原种子 |
| shared-read-first | 先读取映射触发 READ 缺页，再按相同三字节模式修改并 fsync | 专门检验先读后写的脏状态疑点，不能用同 VM 缓存读回替代持久化检查 |

使用 guest CLOCK_MONOTONIC 的批次 ns，除以 16 后报告每轮工作负载平均 µs 的中位数与 min/max；不是单次 fsync 独立时延或 p99。构建、制盘、启动、预热和最终校验不计时；内核日志和 QEMU/主机调度在定时区间内。三个负载写入量/缺页和预热条件有差异，不能直接用它们互比“加速比”；只有同一负载今后的正确实现才能作性能对照。失败配置只作诊断，不汇总有效性能。

执行入口（在 [02 执行区域](02-build-and-test.md#执行区域)）：`python3 automation/stage3_benchmark.py --runs 5`。工具先 make test，再构建 probe/独立测试盘；原始日志、编译器/内核/镜像/输入哈希与逐次数据保存在 `tests/results/*-stage3-benchmark/`。少于 5 次仅为工具诊断。全部正确退出 0；发现语义/执行失败汇总 PARTIAL、退出 1，不能靠改预期掩盖。

### 固定版本机制调研：可借鉴什么、不能直接照搬什么

| 来源与定位 | 机制事实与可借鉴点 | 适配代价与局限 |
|---|---|---|
| Chronix `413b2c0`：os/src/mm/vm/uvm.rs、fs/page/cache.rs、syscall/mod.rs | 主干来源：文件页缓存与 PTE 状态分开，便于对应当前写入/缺页路径 | 这是问题来源对照，不是已经解决继承缺口的备选；不继承上游成绩 |
| [StarryX `3a3971c`](https://github.com/2zuqisong/StarryX/blob/3a3971c9047fbcea4ecbf75b22206e5bfbd971ec/xmodules/xcache/src/lib.rs)：xcache、page_cache manager、mmap.rs | 显式 UpToDate/Dirty/ToWrite/WriteBack；缓存宿主操作和范围同步入口分开 | 需适配本项目帧、inode、锁和错误契约；其固定版 sys_msync 仍占位，短写、映射脏状态和锁范围仍需审查，不能称完整方案 |
| [RocketOS-mirror `1361ad0`](https://github.com/li041/RocketOS-mirror/blob/1361ad0fd865bbfaf46adeefa000e8412413288c/os/src/syscall/fs.rs)：sys_msync | 对齐/flags 检查、遍历重叠文件 VMA 并调用页同步，可参考范围换算与错误测试组织 | VMA/后端结构不同；失效路径明确留有后端缓存清理 TODO，不能据函数存在称完整 Linux 语义 |
| [Linux v6.12 `adc2186`](https://github.com/torvalds/linux/blob/adc218676eef25575469234709c2d87185ca223a/mm/msync.c) 与 [VFS 文档](https://docs.kernel.org/6.12/filesystems/vfs.html) | 共享文件 MS_SYNC 经过范围换算进入文件同步；VFS 区分脏状态、写回完成和错误报告，提供待验证的不变量参照 | address_space/folio 等机制规模与本内核不同，只研究分层与状态契约，不直接搬入整套子系统或声称已复测其性能 |

固定源码从提交读取/核验，未把参考项目代码迁入 AlphaOS；缓存下载仅在忽略目录。后续若复用代码仍须逐文件核对许可、来源与修改，不因调研记录而消除现有许可遗留。

### S3-03 · 实验结果与可得结论

[结果索引](baseline/stage3-results.json) 指向完整配置、30 组样本/60 次 QEMU、原始串口和计时 CSV；1 次配置试跑仅用于校验工具，未混入这 5 次统计。工具/负载由本轮 AI 辅助编写，未修改内核或锁定镜像。

| 负载 | RV64 正确性 | LA64 正确性 | 计时如何处理 |
|---|---|---|---|
| buffered | 5/5 | 5/5 | 可记录基线，但波动较大 |
| shared-write-first | 5/5 | 5/5 | 可记录基线，但波动较大 |
| shared-read-first | 0/5 | 0/5 | 全部排除性能统计，仅作失败诊断 |

先读后写的十组 writer 均 fsync 返回成功、同 VM 内容校验成功；对应新 VM 均在偏移 0 读到旧值 65（0x41），预期为 112（0x70）。因此此前疑点已成为**可重复的持久化正确性失败**。宿主 debugfs 对全部 30 组只读旁证均与 guest 判定一致；十组先读后写失败样本的两份盘均仍为原始种子，盘哈希在旁证前后不变。源码的 PTE/Page 脏状态分离与首次访问差异支持“脏状态传播漏记”定位方向，但尚未通过状态插桩或修复对照证明唯一根因；S3-03 不修复或选定机制。

以下单位均为每轮完整负载的批平均 µs（中位数；min—max），不代表独立 fsync 尾延迟：

| 负载 | RV64 | LA64 |
|---|---|---|
| buffered | 3348；3237—6140 | 4765；3361—5375 |
| shared-write-first | 3384；3309—5214 | 3347；2758—5762 |

有效配置相对极差约 42%—90%，这里只把它作为**低稳定度探索基线**，不足以做优化排名或收益承诺。后续性能比较需要控制主机负载/采样配置并重新建立同环境对照；失败路径即使耗时较低也不能称更快。原始结果中的 performance_valid 仅表示内容/持久化与样本数门槛通过，不表示噪声已经受控。

下一步 S3-04 应围绕同一问题比较 2～4 个实质不同的状态/写回机制，重点验证如何可靠发现映射写入、如何处理同步后的再次写入及错误；不能以直接替换整个缓存/调度系统跳过比较。进入阶段 4 仍以用户确认具体核心方案为前提。

## S3-04 · 隔离验证与方案材料（2026-10-28）

[新证据索引](baseline/stage3-design-results.json)：独立源码副本只取消 fsync 的软件 clean 页跳过并记录状态，六个单核场景/12 次 QEMU 全部通过；先读后写每架构有 48 次 dirty=false 页实际写回，宿主只读盘检查吻合。只改这一筛选足以恢复这些场景，支持漏记标记/写回筛选链条的因果定位；不代表所有映射、错误、SMP 或生产 msync 已解决。

13 项有界状态检查包含 4 个按预期发现的反例；表明引入清脏后，一次性写故障捕获不够，旧 I/O 完成不能清除新世代写入，PTE 采集不能漏掉别名。模型假定完整重保护、TLB 确认和稳定快照，未实现或证明这些前提。主目录受保护源码/内核/盘哈希不变，原缺陷仍未修复；原型仅一次配置诊断、不作性能对照。

源码补查：RV dirty 清位当前为空操作；LA 页修改异常可在 HAL 内处理而不通知文件页。具体架构事实与原型边界已进入 [04 的三方案比较](04-technical-decisions.md#d03-01--文件同步与映射脏状态机制)。10/28 当时三方案待选；10/29 用户已确认受控 B，A 作为独立对照/重评备选，C 本轮不推进。此页保留研究事实，当前契约和实施准入见 04，不将旧模型或原型提升为已选 B 的验证。

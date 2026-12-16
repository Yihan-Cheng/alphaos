# 03 · 架构与研究

## 系统调用入口与信号返回

RV64 和 LA64 在各自 TrapContextHal 内描述寄存器位置，内联访问器后能消去取固定参数时的函数调用与已知边界检查。入口只读取一次调用号，在分派前取齐六个参数，并在返回时重新取得当前陷阱上下文，避免在可能挂起或更换用户映像的操作期间持有原来的可变引用。错误码、中断重启判断和程序计数器推进逻辑保持不变。

定位及标量读写只在取描述符和验证缓冲区的同步部分借用当前任务。返回时仍需访问任务的可阻塞读取持有独立引用。返回用户态前，在原信号管理锁内同时确认普通队列、实时队列均为空且没有保存的临时掩码，才省去出队操作。仍有任何待处理状态时走原分发和掩码恢复流程。调度、优先级和时间片检查保持原位置。

## 页缓存索引

PageIndex 保持文件偏移递增。前段使用按页号排列的可空槽，后段是 BTreeMap。只有下一页恰好接在前段末尾、后段为空并能取得向量空间才追加。跳过页号或向量扩容失败时插入树中。回填前段空槽不改变分界。查找、替换、范围遍历和清理都在原来的页表读写锁内完成。每个驻留页仍由同一个 Arc 指向，映射和读写共享原物理帧。[方案比较](04-technical-decisions.md#d06-06--页缓存的连续区与稀疏区)

回收或打孔时只减去实际移除的驻留页，裁掉尾部空槽，不移动任何存活页的偏移。全空时释放前段，非空时向量可能保留原容量。缓存长度增长用原子最大值，截短沿用写锁与尾页清零。ext4 多页命中先核对区间页数，断开处沿用缺页处理。tmpfs 预分配仍先预留配额，SysV 共享内存首次缺页时在写锁中复查，由 Page::new 对整帧清零。

## ext4 读写与后端提交

标量 read/write 在检查描述符、方向和用户地址后直接调用 Ext4File 的同步缓存方法。共享偏移、追加和通知沿用原路径。会挂起的文件仍按原方式等待，阻塞读保留信号处理。单页无额外对齐的物理页分配、释放直接走分层位图，连续页和对齐请求仍查找连续区间。任务状态原来只在单独的关中断锁下读写一个枚举值，改为私有 AtomicU8，以 Release 发布、Acquire 读取，保留返回用户态前的状态和信号检查。其他任务字段仍各自同步。

fsync/fdatasync 在原 inode 同步路径取脏页引用，释放页缓存映射锁后，在文件锁内按偏移顺序写入。只有完整、连续的脏页才合并，临时缓冲按需申请并在本次写回中复用。上限取自 Disk::write_one 的 64 个 512 字节扇区。文件层一次请求仍可能分成多个设备请求。最后不足一页只写到缓存 EOF，遇到非连续偏移重新定位。保留脏标志以免吞掉并发修改，重复同步仍会重写。短写报告 EIO，关闭、后端缓存和设备冲刷沿用原调用顺序。[方案取舍](04-technical-decisions.md#d06-05--ext4-连续脏页写回)

lwext4 封装把越过 EOF 的定位限制在 EOF，其截断接口只能缩小文件。写入前先区分盘上已有的间隔和越过 EOF 的间隔，前者只定位，后者分段写零。扩长文件同样补零，失败时尝试恢复原长度。缩短文件时在页缓存写锁内清除驻留尾页的越界字节。代价是大空洞实际占用磁盘空间。此路径没有实现全局 sync 或 msync。

## 接收等待与信号处置

本地读者在被唤醒后先查队列。数据已经到达时直接取出，队列仍空时保留本地和协议栈两路唤醒，并按原时间戳安排协议栈定时器。TCP 与 UDP 共用阻塞重试逻辑。非阻塞请求遇到 EAGAIN 直接返回。握手、关闭、协议栈接收、超时及回退条件保持不变。

read 和 recvfrom 在第一次轮询返回 Pending 时才登记唤醒信号。登记、切换到可中断状态和复查已到达信号共用信号管理锁，返回时恢复运行状态。即时完成的读取不会在取走数据后再报中断。唤醒只表示需要重新检查。未屏蔽且当前处置要求处理的信号才能使等待返回 EINTR，子进程退出状态仍由 wait 系列调用收取。select、poll 等等待者对自己的临时掩码使用相同的处置判断，避免监听者在工作进程退出时误报中断。

内核按用户 ABI 保留 SIG_DFL、SIG_IGN 或处理函数地址。默认动作分发返回类型明确的内核函数或空值。信号处置查询、exec、忽略集合和返回用户态时使用同一份处置，避免比较跨编译单元可能不同的内核函数地址。exec 重置用户处理函数，保留显式忽略。默认忽略 SIGCHLD、SIGURG 和 SIGWINCH。

## 回环 TCP 的有界双向队列

同一台机器的两个进程通过回环 TCP 通信时，原路径要走发送缓冲、回环报文、协议栈接收缓冲，再交给读者。B 分支保留两端 smoltcp 连接及握手、选项、FIN、重置处理，只对已确认的本机连接在内核内按方向各维护一条字节队列。[方案比较](04-technical-decisions.md#d06-04--回环-tcp-数据传递)

- 只在单核的本地 IPv4 两端参与。connect 以客户端句柄登记弱引用。accept 在套接字表锁下检查两个端点均已建立，反向四元组唯一且客户端没有未确认发送或待收数据，服务端也无待发送数据。把已到达服务端的问候数据放入队首后才启用。无法确认、已半关闭或有原始 TCP 观察者时沿用协议栈。客户端销毁时注销，连接双方共同持有队列。
- 最多 32 对，含等待配对的客户端。每方向按实际写入增长到 256 KiB，合计有效载荷上限 16 MiB，另计原有协议栈队列、等待者及分配器开销。读写按环形缓冲的连续两段复制，读空后复位游标。分配失败、超过单方向容量的请求或新出现的原始 TCP 观察者使该方向转回协议栈。读者先取尽旧队列，再读栈内数据或 EOF。
- 队满时写者登记等待，读出数据后唤醒。空队列上读者同时监听原套接字，以接收关闭、复位和配对前事件。poll 把已排队数据计为可读，对满队列屏蔽可写。半关闭只停用相应方向，保持另一方向和对端地址。处理阻塞写时累计本次已交付的字节，信号中断时返回实际进度。非阻塞写可短写，队满返回 EAGAIN。

阻塞式本机 connect 成功后给已就绪的接收方一次调度机会。接收方即使还没执行 accept，发方仍然可以写入。若已有未确认数据，继续走原栈。在本机对端、阻塞请求且长度不超过发送缓冲容量时，同样按实际进度续传。队满休眠前登记未屏蔽信号并复查已到达信号，避免必须等待接收方读数据才返回。

对于无地址输出、无标志的 TCP recvfrom，若本地已有数据，先求请求长度和已排队长度的较小值，再验证这一段用户映射，同步复制后立即返回。没有持队列锁验证映射，也没有跨等待保存用户缓冲引用。空队列、地址写回、验证失败等情况保留原有临时缓冲和错误处理。read 与 recvfrom 都在即时读成功时省去等待登记。

## 内核整块复制

文件页、套接字队列和报文缓冲区都要搬运数据。原内核按对齐的 64 位字逐次循环。第一版将循环体扩大到 64 字节，仍需每八对加载和存储更新两端指针并跳转一次。当前两种架构复用八个通用寄存器，按固定偏移搬完四组才更新指针。256 字节主循环把重复的指针更新和跳转从十二条减至三条。不足一组的尾部继续按 64、8、1 字节顺序收尾。

新页初始化和短连接都需要填充内存。memset 对齐后每轮写 128 字节。零填充直接复用零值，其他值取参数低八位并复制到整个寄存器。RV64 用移位和按位或展开，LA64 用整数乘法。尾部只处理余下的字和字节。两个函数都保留原始目的地址，零长度不解引用。短请求或未对齐时保留全部入参，跳转到链接器解析出的原函数。

仅内核使用 `--wrap=memcpy` 与 `--wrap=memset`，不改用户态、memmove 或编译器内联操作。复制仍要求源和目的区间不重叠，不使用浮点或向量寄存器。改链接器或架构后要复查实际调用、尾跳和区间边界。[回归步骤](02-build-and-test.md#b-线整块复制回归)

## 回环 TCP 发送和关闭

本地阻塞连接在首次 SYN 前若发现监听端口还空闲，单核仅在本地还有就绪任务且未到 1 ms 期限时继续让出。每次恢复都检查监听状态，避免连续选中连接者自身时耗尽固定次数。SMP 保留最多额外三次让出。就绪队列只提供提示，已经拒绝的握手不重试。对端先发 FIN 时，CloseWait 仍表示握手已经成功。回环阻塞发送先尝试将数据放入 smoltcp 队列，满队列则回到原有的轮询、注册唤醒和等待流程。发送后照常驱动协议栈。非阻塞与非回环发送保持原路径。

最后一个描述符关闭时，对端可能尚未读完。回环连接若仍处于 FinWait1、Closing 或 LastAck，套接字句柄交给单个定时器，每 10 ms 推进一次网络，FIN 已确认才走常规移除与复用。最多 16 条，共 8 MiB 收发缓冲外加元数据。超过名额或约 5 秒仍未排空时主动重置并释放。网络定时使用完整微秒数，保留整秒部分。

smoltcp 在 LastAck 收到最终 ACK 后清掉四元组。回收时先从套接字表移除。除已确认的回环对端外，允许对端已清空、状态已关闭且收发容量都符合本机专用规格的端点重新进入原有的两槽复用池。复用前仍须重置状态和选项，若未来其他端点也使用这组容量，需重新审查识别条件。

## 文件缓存和混合等待

ext4 打开文件保存原 inode 引用。标量、向量和定位读写共用同步缓存入口，避免重复从目录项查找和为同步操作分配异步对象。用户内存、权限、文件位置及通知仍由原流程处理。没有 fanotify 组时跳过事件准备。后端按文件名重开，删除或被替换的 inode 不能再用原路径读写。旧描述符可继续读写驻留页，缺少原内容时可能返回 EIO，脱离路径后的截断返回 EOPNOTSUPP。未实现完整的无名 inode 后端生命周期。

管道把 poll 观察者和阻塞读写者分开。同一观察者重复扫描时按唤醒目标去重。状态变化通知全部观察者，另唤醒一个实际读写者，关闭时唤醒相应方向所有等待者。这样混合等待因套接字就绪提前返回时，旧登记不会占用其他任务的唤醒机会。

## 回环 UDP 发送调度

本地收件队列在锁内移出一个完整报文及其源地址并扣减队列字节数。无标志 recvfrom 命中时直接持有这块内存，释放队列锁后再写地址和实际长度内的用户数据，省去临时接收区的分配、清零和一次复制。截短仍消费整包，零长度报文也是一次成功出队。普通 read 先检查是否有包。若为空，等待路径在同一把锁内复查和登记唤醒对象，避免漏掉到达事件。

回环直送在收件队列锁内完成入队并判断已占字节数，释放锁后唤醒接收者。队列达到 256 KiB 容量的一半时主动让出，避免连续写入挤满队列。低于半满时用发送套接字的计数器控制调度，至少 16 KiB 的连续大包每两次让出，小包每八次让出。没有匹配接收者或队列无法容纳报文时也让出。保留 256 个报文和 256 KiB 上限，队列溢出仍会丢弃。非回环及需要原始套接字观察的流量继续由协议栈处理。调度提示无法保证接收方马上运行。

## 分区设备与 FAT 挂载

整盘 rootfs 与可挂载分区有各自的边界。启动时保留历史 ext4 根盘顺序，并读取候选盘的 ext4 魔数区分整盘 ext4 与附加分区盘。devfs 枚举有有效 MBR 签名、合法类型和扇区范围的主分区。块设备适配器把分区内相对 LBA 平移为设备 LBA，分区越界由适配器和文件系统游标检查。

```mermaid
flowchart LR
    A["真实块设备"] --> B["MBR 主分区与扇区范围"]
    B --> C["devfs 分区节点"]
    D["loop 设备与后备文件"] --> E["有边界的磁盘游标"]
    C --> E
    E --> F["FAT 卷与目录项"]
    F --> G["VFS 路径覆盖、文件与卸载检查"]
```

挂载取得分区的独占所有权或固定 loop 的后备文件。先初始化 FAT 卷，再把 VFS 覆盖安装到已存在的目录。卸载先检查打开文件等持有者，再移除目录覆盖并释放设备。验证检查两次独立挂载之间能否读回内容、只读挂载能否拒绝修改，以及打开文件仍在时能否正确拒绝卸载。设计选择与边界见 [D06-03](04-technical-decisions.md#d06-03--分区设备与-vfs-挂载生命周期)。

更新：2026-11-04。本页是源码分析、参考研究和候选结构的技术资料，日常不用从这里判断进度。**当前进度只看 [01](01-progress-and-plan.md#当前进度与下一步)，已决定/待决定只看 [04 决策卡片](04-technical-decisions.md)。** 受控 B、O2 均已确认，当前在 S4-02 隔离源码原型与故障验证；生产整合和三门槛尚未完成。

## 执行区域

Linux / WSL Bash；固定 Rust、vendor、musl 工具链及锁定测试盘已准备。

```bash
cd /home/yihan/workspace/kernel-contest/ours/alphaos
python3 automation/stage3_snapshot.py
make check
```

预期均退出 0，分别输出 `PASS: stage3 input snapshot` 和项目结构 `PASS`。前者仅核验输入与资源，不重跑历史用户态测试；本次索引见 [stage3-inputs.json](baseline/stage3-inputs.json)，完整清单、来源对比和检查日志在其指向的 `tests/results/*-stage3-inputs/`。原始日志不提交，跨端需另传。

## 2026 线上决赛整机架构审查

版本 `d899bf3`，`ALPHAOS_SMP=1 make build`，比赛容器 QEMU 10.0.2。设备拓扑用 `-smp 8 -m 8G` 和本地历史派生盘验证，测例与官方合成结果的区别见本机 `tests/results/20261123-contest-2026-audit/`。规则、脚本和判分器锁定在 [final-2026 b5ec6ef](https://github.com/oscomp/testsuits-for-oskernel/blob/b5ec6ef8497e1818cbdec3b54bb722f036e57972/README.md)。

```mermaid
flowchart LR
    A["QEMU 固件与硬件描述"] --> B["HAL：次核启动、物理内存、陷入"]
    B --> C["进程、地址空间、调度器与 VFS"]
    C --> D["PID 1、glibc 与命令工具"]
    D --> E["CAgent / Rust 并行构建"]
    C --> F["procfs：CPU 与时间"]
    F --> E
```

1. **比赛配置的硬件资源存在硬上限。** QEMU 通过 QMP 报告 8 个 vCPU。RISC-V64 仅 0–3 核进入内核，其余在 OpenSBI。LoongArch64 仅 0 号核进入调度，次核 PC 都为 `0x1c00003c`。两架构 `nproc` 都返回 4，`/proc/cpuinfo` 都只列出 0 号处理器。启动栈、处理器表和锁的核号校验按固定上限分配，RISC-V64 只请求启动至该上限，LoongArch64 假定固件会释放次核。页帧分配器还从硬编码顶址划可用范围，RISC-V64 为约 1 GiB 的高端边界，LoongArch64 为从内核加载地址起约 512 MiB 的边界，均需扣除内核占用。扩大 QEMU 参数无法扩大这两个分配区间。[RV 板级配置](../hal/src/board/riscv64.rs) · [LA 板级配置](../hal/src/board/loongarch64.rs) · [启动](../os/src/main.rs) · [分配器](../os/src/mm/allocator/frame_allocator.rs)
2. **RISC-V64 的 SMP 睡眠恢复可以终止整机。** 相同内核和测试盘的 `basic` 在 1 vCPU 通过 32/32，2、4、8 vCPU 均在 `sleep` 进入后报锁 panic。符号化回溯在 `suspend_clock_sleep → set_running → task_status.lock()`。证据指向阻塞恢复和任务状态的交接，锁的首次获取者和确切循环仍待定位。此外，RV64 在 SMP 编译、QEMU 只提供 1 vCPU 的实时套件试跑中，任务迁移进入未初始化的运行队列并触发空值 panic。迁移目标选择与实际在线核也需要一致。LoongArch64 的 8 vCPU 功能通过只覆盖本次实际启动的 0 号核。[时钟睡眠恢复](../os/src/timer/timed_task.rs) · [任务状态](../os/src/task/mod.rs)
3. **正式用户态入口与异常边界需要加固。** 默认启动从 `/sdcard/{riscv,loongarch}/initproc` 装载 PID 1，文件系统还写死两个块设备的角色。正式 BuildStorm 要求将 Debian 盘用作 rootfs 和提供真实 `/proc/uptime`，后者双架构实测缺失。LoongArch64 本地 glibc 兼容试验中，Debian 的 Bash 遇到 LSX `vld`，用户态陷入被归为 `Other` 后触发内核 panic。比赛盘的 Bash/工具链是否使用同一指令仍待官方盘实测。[根盘挂载](../os/src/fs/mod.rs) · [PID 1](../os/src/task/mod.rs) · [用户态陷入](../os/src/trap/mod.rs) · [BuildStorm 脚本](https://github.com/oscomp/testsuits-for-oskernel/blob/b5ec6ef8497e1818cbdec3b54bb722f036e57972/scripts/buildstorm_testcode.sh)

优先复验普通用户负载能否在 1/2/4/8 核安全运行，同步确认两种固件的次核唤醒、可用内存和 CPU 报告来自实际拓扑。接上比赛 rootfs、PID 1 和真实计时后，先完成 glibc 与最小构建，再记录完整构建产物并用相同输入跑 Linux。现有结果支持针对这些路径整改，尚未测到文件缓存或调度理论本身在真实构建中的可扩展上限。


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

下表保留 R05 的12组完整验收规格；当时全部 NOT_RUN。11/01—02 的 C 层及最小恢复证据见本页 S4-02，完整 C/Rust/内核联合回归仍未通过。C 层用可丢弃 ext4 镜像和实际 allocator 验证对象内容/编号；Rust 层验证 FFI 所有权、统一发布、取消和错误传播；最终分别在 RV64/LA64 内核路径复验。主机模型或 C 单元结果均不代替三门槛。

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

## S4-01 · 正式接口、并发与资源设计

2026-11-01 开始，基于 `f6f30c8` 工作树，生产源码仍为交接对照。本节是 R05 的实现接口细化，继承 04 全部合同；未产生新的路线取舍。**接口声明已可编译，隔离准备可执行；具体实现、真实锁断言、C/Rust 后端回归和三门槛仍未运行。** 声明位于 [Rust contracts](../tests/prototypes/s4_interfaces/contracts.rs) 与 [C ABI](../tests/prototypes/s4_interfaces/backend.h)，不接入生产 Cargo workspace；没有用空实现、返回成功或旧模型充当原型。

### 类型与跨层提交边界

Rust 声明给出 FileKey、独立计数类型、状态枚举及 FileRegistry/FileState/BackendSession/PageProtocol/VmAccess/MappingHal/UserAccess/SyncTicket/WaitToken 接口。关联类型是原型实现必须提供的所有权对象，声明编译不证明其实现满足协议。不可复制的会话 token 不是 Arc，不允许通过复制裸 FFI 结构增加固定；`alpha_session_clone` 必须显式增加固定。FileKey 的 C/Rust 表示均为三个 u64（24 字节），session token 为 slot/epoch 两个 u64（16 字节）；inode 超出后端宽度、范围加法、所有计数递增均 checked，不能截断或回绕。

| 接口/对象 | 具体输入、输出与所有权 | 原子提交点 / 失败与取消 |
|---|---|---|
| `alpha_session_open/clone` | mount 受控对象、路径/flags、预留记录 → session token + FileKey + truncate intent；正 errno，读取/写入另返回 done | 后端许可内解析、固定、登记一次提交；O_TRUNC 仅作为意图返回，拿到唯一 FileState 后执行范围变更。失败输出无效，撤销未发布固定 |
| `read_at/write_at/resize/flush/release` | 按完整 token 查受保护身份；每次 I/O 独立 offset，不共享 fpos；done 始终初始化，错误可带已完成字节 | 短写与 errno 分开；页同步要求全部目标字节成功。C release 成功清 token，失败仍由调用者持有；Rust release 将 token 无分配交给预留回收 receipt/保留根，不在 Drop 中跑 I/O |
| `resolve_or_create(session)` | 消费临时固定，输出强 FileState handle；注册项含完整 key + PublishId + phase | 注册锁内只有查找/槽位转换。初始化者锁外建对象；重新持锁匹配 PublishId 后发布，竞争者释放临时固定。取消转 Failed/撤槽并通知，不让竞争者永等 |
| `get_or_load_page(offset, range)` | 页对齐偏移、强范围许可 → 唯一强 Page handle；Loading 槽带装页操作结果 | 先占 Loading 槽再锁外读；发布前重验 RangeEpoch/EOF/槽 ID。部分读失败不发布残页；已有竞争者持不可变失败结果，后续调用可开新装页 |
| `begin_sync(range, kind, observer)` | 固定范围/错误起点 → 有界 SyncTicket；每 Target 强持页与 entry_op，不能只存 ID | 目标存储先分配，FileMeta→PageMeta 一次捕获。票据持范围许可到最后 flush；Op 独立持子许可。取消只能放弃观察和未提交预留，不能撤销已提交责任 |
| `try_write/try_resolve` | Prepared（范围、脏额度、根、页固定、等待槽均已准备）→ Ready / Retry / Error | 短锁内检查并计入 writer/grant，修改通知先于 PTE 授权。Retry 强持条件对象/事件版本/WaitId；不携带 VM 锁或用户切片 |
| `prepare_writeback/submit` | 已收费的 Prepared → Snapshot（独立帧、世代、字节数、许可）→ Op | 关闭门禁、排空、全部撤权/TLB、复制之后才可提交。submit 同时转移快照/范围子许可/完成槽到现有执行器；失败归还完整 Snapshot 给调用者回滚，不出现无人负责的中间态 |
| `arm_next_write/grant_after_notice` | MappingKey；返回 TLB 已确认的保护证明 / 消费 Notice | Notice 构造仅在 PageMeta 修改通知＋grant 预留之后；VM 重验 token、权限、EOF、页身份再授权。HAL 不能自行制造 Notice，LA PME 先返回公共 fault 分支 |
| `UserAccess::copy_in/copy_out` | 用户数值地址与有界内核缓冲 → 实际复制数/错误 | 每页准备后在同步短复制段持 AccessLease，不返回可跨 await 的用户借用。copy-in 先完成再拿目标页写许可；copy-out 在源 I/O 完成后取目标许可 |

具体存储用有界 slab 槽＋generation 标识可撤销登记，强对象句柄保留责任；`Target<P,O>` 的 O 必须是可保留完成结果的句柄。MappingKey 的 VmId/VmaEpoch/MappingId 与 FileKey/PublishId 各自比较，不能靠地址相等判断旧令牌有效。VM 退出记录只在 PTE/TLB/访问许可已排空后形成 Detached 证明；Weak 升级失败但无证明时不可跳过。

范围许可不是文件互斥大锁。共享许可允许不同页及重叠同步并行；排队变更关闭新的独立入场，已有票据按固定目标派生子许可。只在冲突范围排空后执行 resize；按当前 v1 的保守文件 EOF 变更门禁实现，不引入新范围算法。取消变更必须恢复入场并唤醒；不让持父许可者重新申请独立许可而自锁。

### 锁断言与可等待位置

原型应在每个短锁 guard 中登记当前任务/执行上下文的 lock rank；IRQ 路径另计，不能仅用全局“单核计数”误把别的任务持有当当前任务。rank 为 VM=10、FileMeta=20、PageMeta=30，同级锁不嵌套；Registry/RuntimeRoot/Budget/Event/Backend 入场锁为独立短域，不能与该链混持。Page 事件条件与等待登记共用 PageMeta，其余事件各自锁；不是再加一层反向 Event→Page 锁。锁断言失败记录上下文/已持锁/申请锁，立即中止该原型用例。

| 路径 | 允许的持有 | await / 分配 / 重验规则 |
|---|---|---|
| 发布/目标截取 | Registry 独立，或 FileMeta→PageMeta | 不 await、不分配、不调用后端/VM。向量容量和索引节点均提前准备；锁外准备后变化则重验/重试 |
| fault 授权 / revoke | 一个 VM→FileMeta→PageMeta（可省中间层） | 只 try，失败返回 Retry；释放所有短锁再 poll。重试重新从地址解析，不复用旧 PTE 指针 |
| 快照关闭与复制 | 页逻辑门禁，不持 PageMeta 去取 VM | 撤权逐 VM，禁止同持两个 VM 锁；先预算再关闭。复制期间不 await、不分配、普通 writer/grant 为零且全部有效别名已撤权 |
| 等待登记 | 条件事件锁中 check/register/recheck，waker 槽预留 | Waker 复制/替换和销毁的实现也须审计，不能借回调重入；取出 waker 后锁外 wake。取消按 WaitId 注销，不影响后来复用槽 |
| 后端调用 | 可等待的 backend execution permit；无上述短锁 | C helper 不再入场；设备回调不反向进 FileState/VM。后端串行限制单独观测，不阻塞其他页通知/快照准备 |
| I/O 完成 | 先 FileMeta 发布错误，再 PageMeta/Op 短提交；醒后可见二者 | 不申请 VM、范围或快照许可，不分配；移出待释放对象到锁外析构/归还，唤醒在锁外。旧完成校验 OpId/页身份/世代 |

在 Future 每次准备返回 Pending 的位置检查 `short_lock_depth == 0`、`user_borrow_depth == 0`；后端调用入口同查，分配入口检查 `snapshot_copy_depth == 0` 和短锁深度。普通逻辑许可可以跨等待，但必须符合上表的等待依赖。`!Send` 本身不能禁止本地 Future 持借用跨 await，因此仍需 API 限制、调用审查和运行断言，不以类型声明自证。

### 分配入口、预算与回滚

沿用 R05 数值配置；这里只落实分配方式与责任。源码 `heap_allocator.rs` 的 Allocator 已返回 Result，`frames_alloc` 返回 Option；现有全局 OOM handler 仍 panic，旧 Page/Arc/BTreeMap/PTE 路径不能直接当可失败新接口使用。原型先在锁外用可失败 `Vec::try_reserve_exact`/`Arc::try_new`（固定 nightly 的 allocator_api）或显式 Allocator 分配 slab；每次增长按实际 capacity/Layout 收费。BTreeMap 插入没有本轮可依赖的 fallible 插入保证，新权威索引用预留槽/有界索引，不在临界段隐式分配节点。此为 v1 原型存储细化，不承诺生产最优结构。

| 分配/预留入口 | 计费与时机 | 失败与取消 / 归还 |
|---|---|---|
| 身份/会话/发布槽 | backend identity 8192、FileState 4096 与 16 MiB 元数据总额；进 C/注册锁前预留 | C 分配/路径创建另有失败状态；只有明确回滚成功才归还，元数据状态不确定保留身份/回收记录 |
| Loading/Resident 页 | 全局 16384/文件 8192；帧与 Page 元数据、Loading 完成结果一并准备 | frame/对象任一步失败移除自己的 Loading，发布错误、唤醒、退额度；不得替换竞争者的新槽 |
| 首次写/根保留 | 脏额度 8192/文件4096；root 槽先于实际通知/写授权准备 | 页有 pending/inflight/保存义务时共用一次额度；准备失败维持只读。取消未授权预留可退，已写脏不能退 |
| 快照与 Op | 64 全局/8 每文件，普通最多60、全局4进展槽；Snapshot 帧＋Op＋完成/错误槽＋执行器任务存储 | allocator 失败在关闭前退出；关闭后取消必须解门禁，已撤别名仍只读；提交后完成者归还。执行器 spawn 若会分配，须先做可失败预备，不能提交后才 spawn |
| 中转页 | 16 全局/2每任务；每页4KiB | I/O/复制完成后归还；不按 iovec 总长 vec!。消息型 I/O 的原子/截断语义不得被分块悄悄改变，按既有协议保留内核消息对象，用户复制分块 |
| 映射/拆分/fork/PTE | 登记16384/VM2048/文件8192，连同最坏页表节点与撤销记录，安装前预留 | 一页映射保守预留最多页表层数减一的中间节点，按实际 HAL 深度计，不固定套用 RV 到 LA；没有 fallible 安装入口前该项不可过门槛。失败先撤已装 PTE/TLB，再退登记/节点 |
| 票据/目标/等待 | 32票据、65536目标、8192等待；每票据8192/文件8/任务4 | 锁外备容量，竞争后超容量重试或错误；不能在捕获中扩容。取消票据归还其目标/观察槽，Op 仍独立持责任 |
| 错误/追踪 | 每文件64精确＋1摘要；固定大小事件 ring 也计元数据 | 完成时只覆盖预留槽/压缩摘要；满追踪 ring 标记 overflow，该用例证据不完整不得 PASS，不在故障路径格式化分配日志 |

四个全局进展槽还须避开“每文件8槽全被普通工作占用”的局部阻塞：推进优先关联已有 Op；需要新 Op 时等待其有限完成归还局部槽，不能持复制门禁等。确定 I/O 失败且无可推进对象时报告错误并保持保留责任，不假设以后必有人释放。内核其他旧分配器仍可能失败；局部预算不是整机无 OOM 证明。

### uaccess 写入口清单与迁移核对

[准备工具](../automation/prepare_stage4.py) 输出带源码行、所在函数提示、文本和文件哈希的 `uaccess-inventory.json`；是包含注释和读入口的保守词法清单，**不宣称全程序静态覆盖证明**。以下为本轮按源码核对的类别；实现时每项必须登记迁移/不适用理由及实测，不允许只清零搜索结果就通过 G-B3。

| 源码入口 | 已发现的问题 / 迁移责任 |
|---|---|
| `syscall/fs.rs` read/write、pread/pwrite、readv/writev、getdents、stat、pipe、readlink、sendfile/splice/copy_file_range 的偏移回写 | read/write 的用户切片跨 await；输入描述符/iovec 元数据也要先快照到有界内核存储，输出按 copy_out；普通文件和 pipe/socket 先完成源 I/O，后取得用户目标写许可 |
| `syscall/net.rs` recvfrom/recvmsg、accept、sockaddr_writer、getsockopt、socketpair、gethostname | recvmsg 直接向 iov.base copy_nonoverlapping，并按总长度分配；payload、地址长度和 msghdr 回写均要走统一入口，不能只迁移 recvfrom |
| `syscall/io.rs` ppoll/pselect/epoll、mq_timedreceive/getsetattr | 等待就绪期间不得持用户写许可；结果先保存在内核，醒后重新校验输出区 |
| `syscall/mm.rs` process_vm_readv/writev | 直接按物理地址复制绕开共享页写通知；两 VM 用中转页分阶段访问，不同持两把 VM 锁；目的可为另一个进程的共享文件页 |
| `syscall/process.rs` clone TID、wait 状态与身份信息；`task/task.rs` 退出/clear_child_tid；`syscall/futex.rs` 原子操作/robust-list | 不把原子读改成普通读；写用户字必须先拿许可，再在短原子段执行；退出清理不能因调用者消失而丢未提交/已提交责任 |
| `task/signal.rs` signal frame 与上下文；`syscall/signal.rs` mask/action/等待结果 | 当前 signal frame ensure_write unwrap；暂态 Retry 应锁外重试，真实非法栈走既有信号失败策略，不能拿重试当确定 EFAULT |
| `syscall/time.rs/misc.rs/sche.rs/ipc/sysv.rs` | 时间、资源、调度掩码、共享内存信息等标量输出同样可能落在文件映射中；同步 syscall 分派按需异步化 |
| `fs/devfs/rtc.rs/loop_dev.rs` ioctl，其他设备用户输出 | 输出先形成内核结构体再 copy_out；不能让设备锁跨等待用户页 |
| `mm/user.rs/page_table.rs` ensure/copy_out/translate/raw helpers、exec 栈建立、VM 内部复制 | 统一能力底座；私有新栈/私有 COW/纯内核 MMIO 可按对象来源列不适用，不能只凭函数名豁免。旧裸可变引用及 cast_perm 不作为新接口 |

### 隔离原型执行与证据设计

准备命令和依赖导入见 [02 · S4-01 隔离准备](02-build-and-test.md#s4-01-隔离准备)。导出的是当前未忽略工作树，有逐文件 SHA-256，不覆盖生产。真实原型须先在副本实现上述接口、事件和调度钩子；当前不存在宣称可跑三门槛的空 runner。S4-01 准备成功只产生 PREPARED，各架构门槛保持 NOT_RUN。

统一事件字段：run/case/arch、递增 event_seq、task/VM、FileKey/PageId/MappingKey、range_epoch、mod/target/snapshot_gen、OpId/entry_op、event、errno/done、预算 live/high_water。采用固定事件结构与预分配 ring，宿主将记录转 JSON；串口日志截断、丢事件、超时、缺断言一律不判 PASS。记录 kernel/source/镜像/QEMU/固件哈希，单核1GiB、fresh image；持久化 writer/reader 用两个新启动。C 后端结果、接口编译和硬件门槛分列。

| 原型工作包 | 必需钩子与受控交错 | 故障注入 / 字节与状态判定 |
|---|---|---|
| C 后端12组（沿用 R05 逐项编号） | after_pin、after_unlink_name、before_truncate/free_bitmap、after_bitmap_step、before_release、before_flush；在真实可丢弃 ext4 镜像运行 allocator | 指定第 N 次 malloc/块读写/flush 失败或短计数；重开镜像核 inode/位图/链接数/内容，复用必须实际观察。失败分步记录后再试，不能仅看 errno。Rust 逐组补句柄/发布/取消检查 |
| G-B1 RV/LA | arm_done → 写故障 notice → grant → store → snapshot → complete；至少连续3轮，首读后写为必选 | RV 验 W 撤权与本地 sfence；LA 验 D/PME/TLB，捕获任何先设 D 后 notice 的分支。每轮模式字节不同，新启动核内容，不能只数 trap 次数 |
| G-B2 | snapshot_closed、grant_reserved、mapping_registered、before_pte_install、revoke_done、before_detach | 每点交错 fork/split/mprotect/new mmap/unmap/exit/地址复用；旧 token 失败、新可写别名必须有登记；Weak 失败匹配 Detached 证据 |
| G-B3 | close_gate、writers_drained、all_aliases_armed、copy_begin/end、submit、completion_before_publish | 普通写/共享别名/uaccess 同页与 A↔B 中转、truncate/退出/取消；快照逐字节同一轮模式，原页复制窗口不变，后续写只改变原页；预算耗尽/第N次实际分配失败恢复不泄漏 |

钩子用“到达事件→测试协调者确认→释放”的屏障，释放必须由可运行任务/外部驱动推进；不能在持短锁的钩子中挂起，也不靠 sleep 猜交错。复制区内保持不挂起：测试中在 copy_begin 尝试写许可并断言被拒，检查 PTE/TLB 后执行真实 store 的延后路径；不为了制造交错破坏协议本身。负对照在独立副本故意去掉通知/别名撤权/等待登记，应失败，结果不回写正确实现的 PASS。

完成者的无分配断言、页表可失败安装、C 位图失败校验、全部调用者迁移都还是**下一步实现项**。此轮未用宿主声明编译推断它们成立；具体阻塞和并行排程只在 01 维护。

## S4-02 · 基础协调源码原型

2026-11-01 按用户要求由接口准备进入源码实现，先单线推进。实际实现位于 [s4_runtime/lib.rs](../tests/prototypes/s4_runtime/lib.rs)，执行用例位于 [runtime_tests.rs](../tests/prototypes/s4_runtime/runtime_tests.rs)。这是独立可执行的 no_std Rust 库；宿主测试运行该库代码，RV64/LA64 交叉编译同一源文件。生产内核尚未接入，因此与三门槛的状态分开记录。

### 我们的设计怎样落到源码

| R05/S4-01 设计约束 | 这批源码的具体实现 | 仍需接入的生产能力 |
|---|---|---|
| 等待条件与登记不能有空窗 | `Event<N>` 固定等待槽和 checked epoch；`listen` 先占槽，`Wait::poll` 同一短锁检查/登记。通知先到时凭 epoch 返回；取消按槽 serial 注销。waker clone/drop/wake 全在锁外 | 真实 Page/VM 状态重验、IRQ 及当前任务锁 rank、全局等待配额与公平排队 |
| 预算不足不部分扣账 | `Budget<K>::reserve` 在短锁内先检查完整资源向量、溢出和各项上限，再一次提交 used/peak；不可复制 `Credit<K>` 通过移动转移责任，Drop 只退配额 | R05 全局/每文件/每任务联合入场、进展槽、实际 Layout 收费和有界背压；当前库只提供资源向量机制 |
| 提交后取消不丢责任 | `Prepared` 锁外 fallible 分配 Event/Operation；`Runtime<T,N,K,W>` 的固定槽强持已提交 Op，`Observation` 只持结果观察权。丢弃最后观察者不退快照/会话等 payload；显式 `complete` 才清理 | payload 接真实快照/会话/范围子许可；执行器预备任务存储、真正 I/O 发起和超时、失败脏页保留 |
| 不能重复完成或误用旧编号 | OperationId 同时含 root 身份与 checked sequence；同槽复用、跨 Runtime 误交令牌均不能完成新 Op；完成先标 completing，清理期间仍占根槽 | FileKey/PageId/文件范围的关联校验，不用 root/op ID 取代后端身份 |
| 完成不临时申请资源，错误独立观察 | `complete` 移出资源锁外清理，发布不可变结果，撤根槽后锁外通知；多个已接纳观察者得到同一结果，一个观察者不清除它。测试统计该完成路径的真实 allocator 调用为0 | 共享文件错误账本必须先于页完成发布；未来具体 payload/Waker 的析构/唤醒也需逐项审计，泛型 T 并不自动保证无分配 |

`ShortLock` 仅是这批库内部的原型短锁，guard 标注 must_not_suspend，编译启用对应 deny lint；它**没有**内核 SpinNoIrq 的中断控制、任务 lock-rank 或运行时上下文断言，不能直接安装到真实 IRQ 路径。`Wait` 的通知只意味着需要重验，不授予对旧 VMA/PTE/页的继续访问权。

`Runtime` 是运行时保留根的数据结构，未引入 O3 文件协调服务。它没有 worker/常驻文件服务，也没有将所有文件操作改成消息请求；生产适配仍沿现有执行器直接调用。根销毁前必须显式排空，带活 Op 的 Drop 会断言失败，不能靠最后 Drop 做异步持久化。生产 `os/src/executor/mod.rs::kernel_spawn` 仍调用 `async_task::spawn`，队列仍为 VecDeque；这里没有假装已解决它们的任务/队列预分配，必须在真正发起 I/O 前补上适配。

### 本批实际验证与界限

执行入口见 [02 · S4-02 基础源码验证](02-build-and-test.md#s4-02-基础源码验证)，最新机器结果见 [S4 索引](baseline/stage4-preparation.json) 的 runtime_foundation。实际覆盖：通知先于登记、登记后唤醒、取消/槽复用、waker 更换与回调重入、300次宿主线程通知/poll 竞争、多资源失败原子性与 usize 溢出、提交前取消、提交后观察者全退出、独立错误观察、固定根容量、真实 allocator 在 Event/Operation 两个分配点分别失败、重复/旧/跨根完成拒绝、完成清理时重入以及完成路径0次分配。

这些是实际 Rust 实现测试，既不复用旧有界模型结果，也不表示完成 fsync/msync、文件页或硬件 TLB 验证。范围许可及页世代/写回元数据已在下节继续落实；全部数值配额/实际 Layout 收费、唯一 FileState/装页、实际 IRQ/VM/后端、分配器所有失败路径仍需后续实现；宿主多线程竞争也不扩大本轮单核内核支持范围。

### 范围许可与页写回元数据（第二批源码）

实际实现：[range.rs](../tests/prototypes/s4_runtime/range.rs)、[page.rs](../tests/prototypes/s4_runtime/page.rs)；新用例位于 [page_range_tests.rs](../tests/prototypes/s4_runtime/page_range_tests.rs)。继续沿 R05 协议落实，没有重选职责、路线或后端生命周期方案。当前原型以文件级 EOF 变更门禁保守协调范围，普通共享操作仍并行。

| 设计要求 | 源码机制与责任 |
|---|---|
| 截断等候已接纳操作，同时阻止新的独立操作 | `RangeGate` 共享 active 计数，固定容量的变更队列按 checked ID 先进先出；队首只有在全部共享许可退出后才能变为独占 `ChangePermit`。变更请求/等待 Future 取消会撤销自己的队列槽和等待登记，并锁外通知 |
| 已有同步不能被排队截断反向挡住 | 不可复制 `RangePermit` 保存 EOF/epoch 和预先限定的 children 额度；父许可可在变更排队后派生子许可，数量单调消耗，子许可不能再派生。范围必须是父范围子集；Busy 返回时原子操作没有半入场 |
| 确定失败与后端结果不确定分别处理 | 未提交的独占许可取消保持原 EOF；适配层确认真实后端长度变更和映射撤销成功后才调用 commit 发布新 EOF/epoch。`fail_uncertain` 将 gate 置为拒绝访问，不能假定旧 EOF 仍有效；实际后端校验/修复尚未实现 |
| 修改世代与同页单在途同时保留 | `PageTracker` 明确 modified/written/pending/closed/inflight；同一待写轮次连续通知不重复递增，封入快照元数据后再次写开启新世代。`try_close` 在已有在途时拒绝第二轮；成功只提交自己的 written，旧成功不清更新 pending，失败恢复 pending |
| 快照准备资源先于复制门禁 | `SnapshotReservation` 锁外 fallible 分配完成记录/事件；`PageRuntime::prepare` 在关闭之前准备通用 Op/完成资源。关闭→seal_metadata→把写回 payload 移入已分配 Op→submit 全部无需再申请内存；提交失败由返回的预留或明确取消路径退回资源 |
| 同步只有有限目标，并且不能漏等入场操作 | `PageTarget` 固定 target generation 和 entry 完成记录，pending=false 仍可 Waiting。旧 entry 完成后可以关联覆盖原目标的后继；即使随后又写第三轮，第二轮目标也可 Covered，不扩大到第三轮。错误由每个 target 强持记录，读取不清除别人的结果 |
| 取消调用者不释放已提交责任 | `PageRuntime` 将 `Writeback`（强页引用、范围子许可、完成记录）和 Credit 放入现有 Runtime 根；Observation 退出不能撤销它。`complete_with` 保持根槽占用，在锁外提交页结果/释放范围，最后退资源/发布 Op 结果。未提交 Writeback 的 Drop 才恢复 pending 并以 Cancelled 完成 |
| 缩短/重扩展后的旧令牌不能继续使用 | PageTracker 绑定创建时的范围 epoch 和 gate，旧 tracker 对新 epoch 返回 Stale，其他 gate 的许可返回 Invalid。生产 FileState 还须协调脏页裁剪/保留和 tracker 重绑；**不能直接丢旧脏页、另建空 tracker 来绕过此检查** |

`seal_metadata` 的命名明确表示这里只封入软件状态，未复制物理页，也未完成全部映射的 PTE 撤权/TLB 同步。`notice_write` 只记录元数据，尚不提供普通写内容锁或 PTE grant。今后的适配必须把它们放在已确认的“通知→内容/授权”和“关闭→排空→全部撤权/TLB→稳定复制→封入”顺序中；本批代码不能自行当作 G-B1/2/3 的证据。

完成记录不强回指页；页只引用完成记录，运行时根的 Writeback 引用页/范围，避免形成页↔写回操作强环。共享文件错误账本仍未实现，进入 `PageRuntime::complete` 前发布共享错误的责任由未来后端/FileState 适配承担。每页 Target 及派生额度已实现；整文件目标集合、与实际 backend flush 的关联、独立错误 cursor、唯一页索引及截断后脏页迁移仍在后续范围。

本轮实际验证扩大为 **29项宿主测试＋双架构 no_std 编译**（同一执行命令）；新增16项覆盖有界 FIFO、父/子范围排空、取消与保守失败、其他页可推进、EOF 末页裁剪、复制门禁取消、pending=false 的 entry 等待、两轮写回中再写与固定目标、独立失败观察与后续重试、同页串行、观察者取消后阻塞截断、旧 epoch/其他 gate 拒绝、Event/完成记录的真实分配失败及运行时满槽回滚。完成路径的分配计数测试也覆盖 PageRuntime→页结果→范围释放。字节裁剪验证的是范围长度和偏移，不是磁盘内容；宿主结果不替代真实 VM/HAL/后端。

### 后端会话与真实镜像故障原型

原型源码在 [s4_backend](../tests/prototypes/s4_backend/session.inc)，[补丁应用器](../tests/prototypes/s4_backend/apply_overlay.py) 只修改 `tests/results` 中从固定来源复制的 lwext4，保留原作者/许可头。生产 `os/hal/third_party`、内核产物和锁定基盘保持不变。宿主不是内核运行区域，当前修改后的七个 C 单元仅交叉编译至 RV64/LA64 对象；架构内核运行与三门槛仍 NOT_RUN。可执行入口在 [02](02-build-and-test.md#s4-02-后端会话与故障诊断)，后端整体仍为 **PARTIAL**；默认旧负对照模式退出1，`--recovery` 的最小原型通过时退出0。

**实际源码机制。** 在外部后端执行许可下，以 mount ID＋后端 inode＋incarnation 登记唯一身份，固定大小身份/会话表和预留槽在名称操作前申请。重复 open、硬链接与 rename 复用身份；token slot/epoch 区分旧句柄，克隆显式增 pin。按偏移 I/O 直接构造受验证 inode 会话，不按旧路径重开。O_TRUNC 返回意图而不在解析时截断；resize 提供显式缩短和有界零填充分块扩展，readonly 不能通过越 EOF 写先修改长度。Rust FileState/FFI 所有权尚未接入，这些是 C 层证据。

最后 unlink 只移除名称，有 pin 时跳过内容截断和 inode free；最后合法 release 才回收。普通最终删除、递归目录删除的子文件路径及低层 free 接入 guard，剩余硬链接不被强制 links=0；卸载有活会话或不确定回收时被拒绝。成功释放后身份可退出，allocator 的实际编号复用在新 open 取得不同 incarnation，旧 token 返回 ESTALE。对已经不确定的 inode 加 allocator 排除，防止位图部分释放后被直接重用。**这只证明基本固定/回收与隔离，尚不能证明回收失败可恢复。**

**本次修正的错误传播。** 原固定 `ext4.c::ext4_fwrite` Finish 用 put_inode_ref 的成功覆盖之前的 EIO；原 `ext4_bcache.c::ext4_bcache_free` 没接住 flush_buf 返回值。在私有副本分别保留最早错误、平衡 fwrite 的 write-back 模式退出并传播 flush 错误。真实驱动故障对照：原实现 `errno=0, done=0, device_errors=1`，修改后 `errno=5, done=0`；恢复设备回调后重写、flush 和读回字节一致。当前块设备回调已在宿主使用实际 pread/pwrite 并把计数不符判 EIO；生产 Rust BlockDevice/FFI 的短计数和 Result 仍未迁移。

**回收部分进展的实测反例。** 在 inode 位图释放之后、块组提交前设置确定性调度点，令下一次真实块写回调返回 EIO；不是直接在页完成层伪造错误。两种镜像均得到超级块内存视图 free_inodes=1012，而逐位读取位图 free=1013。allocator 跳过 quarantine 后新建对象未复用旧 inode，但共享计数仍未一致，回收 token/身份保留、卸载拒绝；不能据此宣称重试安全。11/01 诊断版本尚无恢复入口；11/02 已实现仅针对合格空 inode 批次的 alpha_reclaim_retry，见下节，未把旧反例标为完整回归通过。

实际操作及观察点是现有 ext4_ialloc.c 的位图→组计数→超级块顺序；注入来自新测试驱动的 bwrite 回调。当前生产 wrapper 的 `blockdev.rs::lwext4_mount` 仅 mount/recover，没有 journal_start；基盘有 has_journal 特性，内核是否启用事务必须按调用链判断。现有 JBD 事务接口、abort 清理与 checkpoint 路径见 `ext4.c::__ext4_trans_start/__ext4_trans_stop`、`ext4_journal.c::jbd_trans_finish_callback/jbd_journal_free_trans/__jbd_journal_commit_trans`；它们存在未传播的提交错误及假定 I/O 成功的 assert，不能直接宣布已解决此反例。新恢复取舍唯一维护在 [04 原后端卡补充](04-technical-decisions.md#s4-02-原卡补充--回收失败后的元数据恢复机制已确认)。

| R05 后端12组任务 | 本次实际证据 / 仍未覆盖 |
|---|---|
| 1 重复 open/hardlink/rename | 两种镜像均同 FileKey、交叉读写；Rust 同 FileState/页身份 NOT_RUN |
| 2 最终 unlink 后读写/同步 | 旧 C 会话可读写且可直接 flush；真实 FD/映射与 fsync NOT_RUN |
| 3 unlink 后同名新建 | 两对象内容/编号区分，旧会话保持原数据；VM 映射 NOT_RUN |
| 4 最后会话退出/真实 inode 复用 | 实际看到旧 inode 号被 allocator 复用，incarnation 不同，旧 token 拒绝；Rust 旧完成事件回归 NOT_RUN |
| 5 多固定与释放顺序 | 显式 clone、部分 close 后继续读写、最后 close 回收；配额/计数溢出 NOT_RUN |
| 6 rename 覆盖打开目标 | 源对象与旧目标会话各保留原数据；名称失败/回滚注入与原子性未验 |
| 7 O_TRUNC/缩短/扩展 | truncate intent、不提前清数据、实际缩短、8197长度/扩展零填充与 readonly 拒绝通过；真实 EOF/VM/在途联合回归 NOT_RUN |
| 8 递归目录与其他硬链接 | 新补丁在两种镜像保留外部链接/活子会话；全部类型/目录异常路径未验 |
| 9 分配/初始化/发布失败 | Rust/C 联合初始化与取消 NOT_RUN，当前固定表有界不等于完整失败回归 |
| 10 回收分步失败/重试 | **PARTIAL：空 inode 最小前向恢复宿主验证通过；完整非空/extent/xattr 边界与内核联合回归未过** |
| 11 同步取消与已提交操作 | 既有 Rust 协调库单独验证；与实际 C 会话/镜像联合 NOT_RUN |
| 12 卸载/资源/溢出 | 活固定拒绝卸载、成功关闭可卸载；完整高水位、上限及溢出尚未验证 |

两种镜像均为新格式化32MiB可丢弃盘：简化配置关闭 journal/64bit/metadata_csum，另一配置使用只读读取到的当前基盘同一特性集合（含 has_journal/64bit/metadata_csum）；**不是同一大小/内容/来源镜像，也不是正式平台盘**。正常会话结束后两种镜像的只读 e2fsck 均退出0；回收反例保留现场，不强行卸载或执行自动修复。无性能结论、无掉电承诺。

### 恢复方案1的有界最小实现（11/02）

[原卡及十项合同](04-technical-decisions.md#s4-02-原卡补充--回收失败后的元数据恢复机制已确认) 已 Accepted。本批实现位于 [recovery.inc](../tests/prototypes/s4_backend/recovery.inc)，测试位于 [recovery_tests.c](../tests/prototypes/s4_backend/recovery_tests.c)；仍只在私有源码副本应用，未接入生产内核。正常元数据操作没有被迁成通用事务系统，也没有启用 JBD。

**安全批次边界。** 只处理“名称已移除、最后一个会话固定、普通文件、size=0、块计数=0、没有外部 xattr、没有间接块或有内容的 extent 树”的最终 inode 释放；仅支持4KiB文件系统块。资格/预算不满足时在破坏性修改前返回错误，当前选定模式不回退到旧 truncate/free。完整非空截断、块/extent/xattr 释放尚未实现。旧 quarantine-only 路径仅用于同一工具的负对照，不是生产降级路线。

目标是一个有明确布局的4块批次：inode位图、块组描述符所在块、超级块所在块、inode表所在块。最初的3块草案遗漏了删除时间；增加“已释放但不复用”的用例后，只读fsck真实检出 zero dtime，已把 inode 表、删除标记和其 checksum 纳入目标。同一 inode 表块中的其他 inode 字节、同组其他元数据字段从已核对的旧块保留；这仍是当前4块回收动作，不是任意元数据重做系统。

| 阶段 / API | 实际实现与所有权 |
|---|---|
| 资格与预留 | `alpha_recovery_begin` 检查完整 mount/inode/incarnation、会话slot/epoch、最后固定、无名称/无块/无外部共享引用及旧缓存/入场状态，检查 ErrorSeq/全局批次编号不溢出；先占固定记录和全部缓冲额度再进入批次 |
| 批次执行 | 挂载标为 ALPHA_BATCH 后禁止新普通后端入场；保留3个实际缓存块引用（位图/组/inode表），制作4个旧块与绝对目标块，保存内存超级块前/目标视图、块号、相关对象/预算。检查位图已分配、组空闲数与位图一致、已有 checksum/UUID及原始磁盘/缓存块一致性；未初始化或不能解释的输入不作通用修复 |
| 首次修改 | 上下文全部建立后才设置 begun、把回收责任转入挂载，更新受保护缓存及内存SB。4块的目标值仅从本次稳定依据计算一次；恢复不再调用原释放函数、不再次加减计数 |
| 已提交/不确定/确认 | 每个目标写入前记录 uncertain；完整成功返回才记写确认历史，EIO保留不确定。后续错误不清确认历史；若独立读回不符合目标，保留历史并标为需重写。批次最终确认另以 flush、读回、缓存/内存及身份检查为准 |
| 受控 I/O 通路 | 普通公共接口和底层 inode/块分配/释放受门禁；缓存flush、超级块写、byte write路径在活动批次被阻止。恢复 direct write 还须逐项匹配记录内不可变目标缓冲指针、块号、长度，并持恢复执行标志；该标志不能放行旧缓存/旧元数据写出。journal生命周期入口也不能绕过门禁 |
| 恢复隔离 | 写前失败、写后EIO、部分写入、flush/读回错误均进入 ALPHA_ISOLATED；挂载静态根仍持身份、唯一会话、3个缓存引用及整个记录。普通请求返回EBUSY，tick/匹配FileKey的retry走独立通路，不等待自己的普通入场许可 |
| 核验与退出 | 4块目标写、设备barrier成功后，从真实文件块设备直接读取4块逐字节比较，并核内存SB及3个缓存目标。然后清理对应缓存脏责任/释放引用，退出旧会话和身份，退逻辑记录额度，最后回到 NORMAL。缓存不会再刷出旧目标；写入停止、镜像关闭后另做只读完整fsck及新只读进程数据验收 |

**责任与执行模型。** C 原型的协调对象归挂载实例，记录保存在受控静态池。发起宿主线程返回EIO并退出后，主验证上下文凭挂载与批次编号继续推进，完全不使用原发起者的会话句柄；活动记录禁止卸载，恢复自身不走普通门禁。`tick` 每次只执行一个固定4块批次的有限推进，持续错误返回后保留隔离，不在内部无限重试。内核适配应由现有执行器的预留完成任务/运行时根接管，任务/队列存储必须在修改前准备；**这个内核任务与 C/Rust FileState 引用方向尚未接线/验证**，不把宿主主上下文称作已经实现内核执行器。

已有操作通过显式入场计数排空；真实旧缓存块引用、脏缓存或 write-back 模式未退出时不启动批次。原型为同步 C 调用和同步 pread/pwrite 模型，任何回调返回后没有晚到 I/O；所有 C 调用由测试外部上下文串行进入，写回调内重入的普通请求仍被拒绝。它不声称支持无外部执行许可的并发 C 调用或晚到异步设备完成。外部直接内存访问以 hold/leave 表达，未排空则拒绝开始；本工具没有用户映射，实际 VM/uaccess/裸缓冲调用者的登记/冻结仍须在内核原型覆盖，不能据后端关门宣称全部内存修改停止。

**错误和复用。** 首次错误记入挂载错误序号/errno，重试成功不清除，反复观察不消费；这不是完整 FileState 错误账本/每观察者cursor实现。每个批次还有自己的第一次错误，失败不会被成功清理覆盖。批次编号使用本次运行内全局 checked 单调序号，避免卸载重挂后旧tick误作用新记录；完整FileKey和会话epoch另行验证。只有目标已核验、同步回调均结束、缓存责任交接完毕，才允许 inode 编号复用；旧 token 被拒绝，新文件得到不同 incarnation。

| 原型资源 | 硬配置 / 实测占用与不足策略 |
|---|---|
| 单批元数据 | 最多4个4KiB目标块＝16KiB，均保存必要旧/目标内容；3个现有C缓存块引用固定到确认完成。额外数据块为0，不承诺本批回收数据块 |
| 单记录 | 编译上限40KiB；实际 `sizeof` **39,096字节**，包括旧/目标块、读回缓冲、SB快照、引用及身份/进展字段。配额不足在修改前ENOSPC，不申请临时救援记录 |
| 记录数量 / 总池 | 每挂载1个，最多2挂载；编译固定池上限80KiB，实际 **78,192字节**。池始终预分配，逻辑used降为0不等于释放BSS；活动记录占用不能被预算调整撤销 |
| 协调表空间 | 当前记录池、身份/会话/挂载表及测试保留引用的sizeof和 **602,736字节**，断言处于既有16MiB新增协调元数据预算内；该数不含链接填充、少量标量及原有lwext4缓存，不作为整机/内核堆高水位 |
| 缓存 / 高水位 | 固定C缓存16块；批次保留其中3块（12KiB，属于既有FS缓存，不重复计入记录字节）。未排空旧引用/脏责任时EBUSY；记录占满时不接第二批，没有预留后再增长的恢复容器 |
| 推进保留 | 目标、旧状态、读回缓冲与完成记录全部在固定池中，失败后只复用原槽；12次连续失败未增加used/peak。尚未把C表/记录额度和Rust全局/局部配额联合接入 |

**实际验证。** 两种镜像 × 14种场景＝28个宿主场景均通过：当前位图后EIO、再次EIO、写后报错、inode目标写后报错、1536字节部分写入、发起线程退出、预算为0、先前入场/内存访问、真实旧缓存引用、12次持续故障后恢复、flush前/后EIO、读回EIO、卸载重挂旧批次拒绝。普通请求在首次目标写回调内部及隔离期间都尝试入场，低层allocator/缓存flush/direct旧元数据/byte写和SB写均被拒绝；恢复后旧文件8192字节和新文件8197字节逐字节校验，确认旧inode编号真实复用且incarnation不同。每个场景再留下一个不复用的已删除inode，关闭后只读完整e2fsck退出0，新只读进程读回内容/长度并核镜像哈希未改变。七个修改C单元分别RV64/LA64编译通过，**不是双架构内核运行**。

故障均来自文件块设备真实读写/flush返回路径：写前返回EIO、完整写4096字节后EIO、写1536字节后EIO，以及连续写/flush/read失败。没有用页完成层伪造成功或fsck修复。未验证的边界包括：非空截断、外部extent/间接块、xattr、块位图释放、任意预先损坏的FS、真实异步设备晚到I/O、内核取消/VM访问及完整C/Rust联合；已有依据校验失败会拒绝并关闭入场，不据此宣称能修复未登记损坏。掉电或记录丢失后的恢复不在范围。

最小原型通过只形成下一步设计/实现依据；后端整体仍PARTIAL，完整实现/整合准入、G-B1/2/3及生产回归均未通过。不增加总预算/交付日期，不以工具运行秒数代替研发工时。发现必须接管大量无关操作、无法保持有界批次或超过原检查预算时仍按04停止并重评。

### 完整实现准入复核与下一批边界（11/04）

本次是既定方案1内的源码/接口复核，**完整实现准入仍未满足**，不改变04路线或增加检查预算。源码依据固定到 lwext4 `6de4d23b340fed6307b5e0ecce07ab7acdbf1cdd`；带行号摘录、哈希和复核范围见[S4索引 admission_review](baseline/stage4-preparation.json)。下述批次及执行器接口是待实现设计，不据此记运行通过。

| 路径与实际依据 | 对安全批次的影响 / 尚缺工作 |
|---|---|
| `ext4.c:819` 的 `ext4_trunc_inode` 只按 CONFIG_MAX_TRUNCATE_SIZE 循环 | 每段仍调用原始 truncate，未事前保存确定目标；循环次数或字节分段不能算恢复批次 |
| `ext4_fs.c:1078` 直接指针先清零再调用 balloc；`ext4_balloc.c:152` 又分别修改位图、SB、inode块数、组计数并失效数据缓存 | 无外部树节点的单个尾块，候选目标为 inode表、块位图、GDT、SB，共4块；必须保存原指针/计数、校验实际所有权并隔离该数据块和旧缓存/I/O，不能重调原 free |
| 同函数间接块路径先写叶指针块，再释放数据块；inode i_blocks 仍须修改 | 若这些元数据块互异，简单一次完成至少5目标块，超出当前4块配置。不能扩大40KiB记录或按调用栈一刀切；须设计“已登记的指针脱离→隔离资源→分配状态完成”的子阶段，并证明必要旧依据跨阶段仍保留。尚无有界实现/故障证据 |
| `ext4_extent.c:509` 的 void free 包装丢弃 allocator 返回；remove_leaf/index 还更新节点、索引/checksum并释放树块 | 仅修最外层返回值不足；外部extent树、父索引修正与节点释放都要事前登记。inode内depth=0尾部extent可作为后续小批候选，不能据此外推任意树深或洞内拆分 |
| `ext4_fs_free_inode` 直接释放 file_acl；`ext4_xattr.c:823` 的 void free 忽略错误；另一条copy路径明确处理 h_refcount>1 | 外部xattr不能按普通独占块处理；共享时目标应是原引用数减一并更新指针/块数及checksum，独占时才释放位图/计数。这里是源码风险，尚未构造共享xattr镜像反例，不声称已经修复或运行验证 |
| 非块对齐缩短、部分保留页与扩展零填充 | 还涉及数据尾部、页状态和EOF发布的顺序；当前4元数据块记录不自动覆盖数据内容，候选首批只做最终unlink后的块对齐尾块回收 |

**本批实际修正。** `alpha_session_resize` 曾在启用恢复模式后继续调用旧 `ext4_ftruncate`。现在小于EOF返回ENOTSUP、等于EOF为无写入的真空操作；不影响旧模式的诊断对照，也不宣称普通缩短已经实现。新增 unsupported_resize 镜像用例，确认缩到4096/0均无设备写入，原8192字节内容/长度不变、没有恢复记录或错误隔离；随后空inode回收仍能正常完成。最新两种镜像×15场景＝**30个宿主场景通过**，逐镜像只读完整fsck、独立新进程核验和七C单元双架构编译通过。11/02的28项仍是历史证据，未改写旧日志。

本修正只约束会话适配入口。raw lwext4 truncate、没有活会话的删除、目录递归与rename覆盖等正常路径尚不能统一保证事前登记；活动恢复期间门禁仍会拒绝它们。**不能从门禁存在或新缩短拒绝推导整个挂载所有普通变更已获恢复保证。** 完整后端准入须逐入口覆盖这些路径及其在途/缓存责任，不能以本原型的ENOTSUP作为最终合法syscall行为。

**下一批候选的具体边界。** 先评审已unlink、最后固定、没有外部xattr、没有外部树节点的普通文件，逐次移除一个最高逻辑数据块；直接指针或inode内depth=0 extent分开实现。每批的唯一物理块、映射变化、块数、组/SB空闲计数、checksum及新边界都须从稳定依据制作一次。只有对应批次读回/缓存/旧I/O核验完才能换用记录缓冲；整个多批操作的挂载所有者、身份和进度游标持续保留，最终空inode释放前不得退掉最后会话。允许批间开放普通操作前，另须证明每个边界的FS一致性及尚待释放资源的排他保护；首轮可继续保持操作级门禁，不能擅自把“批确认”当成“整个操作完成”。这只是候选设计，尚未实现/验收，且不能替代间接块、深extent或xattr的完整范围。

**C/Rust所有权交接。** 当前 `alpha_session_release` 的单一errno不能独自表达“没开始”和“已转移恢复责任”。正式适配需返回三类结果：未开始（原token/责任仍在调用方）、已交接（mount＋批次serial／操作ID成为唯一推进依据，可携带首错）、已核验完成。转移前Rust运行时保留槽、后端会话/对象、范围许可、错误发布和唤醒存储均须就位；传给C的字节/token借用不能跨异步悬挂。C中的会话表和Rust句柄须只持一次底层pin，避免两边都release；此协议暂未接入ABI。

挂载根强持恢复协调对象与活动操作，活动操作持必要FileState/会话；FileState到协调对象使用弱关联或有明确拆除时机的句柄，防止强引用环。观察者或发起Future销毁不撤销根。现有 Rust `Runtime::complete_with` 无论成功/失败都会取走并释放payload/预算，所以**首次EIO且C记录仍活动时不能调用complete**；先发布错误/唤醒请求观察者，恢复责任继续由根持有，只有C给出已核验终态后才能退slot。将“请求报错”和“操作责任完成”分开，不能让错误返回暗中释放会话。

**沿用现有执行器的准入条件。** `os/src/task/schedule.rs:134` 已有 detached KernelTaskFuture，不依赖UserTaskFuture；这是可复用的执行上下文。可是 `executor::kernel_spawn` 使用 async_task::spawn，单核 TASK_QUEUE 是 VecDeque，调度push没有显式保留容量。不能在第一次EIO后临时spawn，也不能把预留Future误当已经保证后续wake不会分配。下一适配必须在挂载/批次修改前准备独立存活的任务与有额度的调度/唤醒位置，复用原执行器轮询；C执行许可在短批推进时持有，等待退避/设备完成时不持自旋锁或C元数据排他短锁。持续失败应挂起等待有界退避或显式重试事件，不无限自唤醒；设备恢复后能再次调度。该调度存储保证、睡眠/唤醒和真实任务退出还没有内核证据。

当前复核没有证明方案1必须成为通用重做系统，也没有证明完整范围能在原预算内完成；因此不重开路线、不启用JBD，也不授予完整实现/整合准入。下一小批仍按上述明确边界准备，若必须扩大记录/接管无关路径或预算不足，按04停止并带实际证据重评。三门槛继续分别NOT_RUN。

### 同块组直接尾块有界原型（11/04）

这是方案1内的隔离小批实现，不授予完整实现准入。源码在 [recovery.inc](../tests/prototypes/s4_backend/recovery.inc)，镜像回归在 [tail_tests.c](../tests/prototypes/s4_backend/tail_tests.c)，仍通过私有导出副本运行；原生产内核未变。`alpha_recovery_enable_direct_tail` 显式启用新路径，原 `--recovery` 继续测试空inode范围。

**本批资格与边界。** 已unlink的普通文件、最后一个有效会话、4KiB块、没有外部xattr、没有extent/间接块、无洞且长度按块对齐，最多12个直接数据块（48KiB）；数据全部与该inode位于同一块组。修改前检查全部15个指针槽、当前文件内重复块、块数/长度及范围；检查 inode/位图/GDT/checksum、位已分配、组空闲数和位图逐位统计、缓存与磁盘依据。拒绝数据指向本组inode表/位图/GDT或当前inode表目标等冲突。假设输入FS未预先损坏，未做全盘跨inode所有权修复或认证，不能将局部校验当作通用损坏检测。

每批移除一个最高逻辑数据块，4个绝对目标为**块位图、GDT、SB、inode表**，包含清指针、减size/i_blocks、更新空闲计数及所有相关checksum。不调用旧truncate/free。原inode位图仍为已分配；直到数据批全部完成才进入原4块空inode释放。数据位暂已改而磁盘指针尚未确认时，挂载级门禁禁止资源复用，恢复重复写同一目标，不重复加减计数。写后EIO或部分写入均保留不确定状态。

**跨批的安全边界。** 每批目标写、barrier、四块直接读回、内存SB和缓存核对完成后，才清理该批缓存脏责任、失效已释放数据块的旧缓存，并复用记录缓冲。`completed_batches` 单调保留已核验批数，`released_data_blocks` 记录已完成数据块数；`written_mask` 是当前批写确认历史，切到新批时重置不能抹掉先前批的完成证据。挂载serial、唯一会话pin、对象身份、首次错误、总记录额度和门禁一直保留，期间不开放普通操作。若下一批准备读失败，维持 `pending_prepare` 和挂载责任，重试准备；不会退回普通调用者或丢失已完成批次。

原型 `release`/`tick` 的 EAGAIN 只表示“本批核验完、挂载仍有下一批”，不是最终syscall结果；EIO也可能已经转移责任，不能仅凭errno决定Rust是否Drop会话。宿主控制上下文凭mount＋serial继续推进；发起线程退出/丢弃token，以及在两个成功批次之间消失，均能继续到最终inode释放。正式C/Rust仍须落实上一节的显式交接结果，当前没有将该原型errno协议接入生产ABI。

**资源在第一次修改前准备。** 单记录现在实测 **39,144字节**，固定两槽池 **78,288字节**，仍小于40KiB/80KiB原上限；协调表sizeof和 **602,832字节**，统计范围仍不含链接填充/标量和既有FS缓存。整次操作最多涉及1个inode、12个待回收数据块及5个不同元数据块（块位图/inode位图/GDT/SB/inode表）；每批仅4个4KiB写目标，status中的isolated_metadata统计当前批目标，未把只读预留inode位图重复当写目标。峰值额外保留4个既有缓存块引用：inode表、GDT、块位图及最终inode位图，共16KiB，均纳入既有16块C缓存。前三个在每批核验后交回缓存，最后一个跨尾块批次保留到空inode准备。限制同块组使全部后续缓存地址在首批前已加载；期间没有普通请求插入或新缓存地址，原始块读取直接使用记录内scratch。活动恢复发生缓存缺失时在 `ext4_buf_alloc` 前ENOSPC，不允许临时分配；专门测试真实未缓存块获取被拒绝，恢复仍可继续。持续故障不增长记录/配额，也不能调整额度撤销活动记录。

初版尾块回归通过后审计发现最终inode位图可能迟分配，已补上述预留和cache-miss门禁。另一轮实际复用断言发现默认extent分配策略未选中旧数据块；测试改为创建新的直接块文件再实际查物理块号，确认至少一个旧块被新文件复用，并验证新内容与同挂载旧文件。两轮失败证据保留，不作为通过；最新证据以S4索引 direct_tail 指向为准。

两种镜像各13场景＝**26项直接尾块宿主场景**通过：写前/后EIO、inode目标1536字节部分写入、2次/12次再次失败、发起线程退出、零预算、旧缓存引用、先前入场、批间发起者消失、下一批准备读EIO、第二批写后EIO及12块上限。3块文件完成4个批次，12块文件完成13个批次；每例重新分配同inode不同incarnation、实际旧数据块复用、8192字节旧文件及8197字节新内容核验，关闭后只读完整fsck和新只读进程验证通过。原空inode30项同时回归通过；七C单元双架构编译、完整私有补丁apply-check通过。仍是同步文件设备/外部串行C模型，不含晚到异步I/O、实际VM、双架构内核运行或三门槛。

**执行责任预留的实际位置。** C挂载静态池从首批至最终回收持续保留记录/会话；tick一次最多推进一个4块批次，跨批返回，不在内部无限循环。回归执行上下文的for循环不是内核调度适配；现有执行器的无分配唤醒/退避存储、Rust运行时根及FileState交接仍未实现或验证。下一批应先将此存续责任接到有界执行上下文，再考虑inode内depth=0 extent；不能把本轮直接块结果推广到extent、间接块、xattr、非块对齐缩短或一般合法truncate。完整后端PARTIAL，三门槛全部NOT_RUN，预算和日期均不自动增加。

### 有界恢复执行核心与真实C/Rust桥（11/04）

本批实现 [recovery.rs](../tests/prototypes/s4_runtime/recovery.rs)、[C桥](../tests/prototypes/s4_backend/owner_bridge.c)及[宿主联合回归](../tests/prototypes/s4_runtime/recovery_bridge_tests.rs)。它复用原真实回收记录/目标写入，新增固定任务存储和所有权返回，不改生产执行器、不引入O3文件服务、不把测试桥视作生产FileState适配。

**先预留，再开始。** `RecoveryLane<B,2>` 是供现有执行器以后接入的单调度者执行核心，含两个固定槽，无Vec/动态任务链表；开始C释放之前，先把非Clone后端句柄移动到槽内。槽满则原样退还句柄，不调用后端；未开始可以取消。一个槽含Reserved、Ready、Backoff、Parked和已核验/未开始终态，观察者仅持校验ID，不能通过销毁观察者释放后端。关机/卸载必须显式排空根；Drop的未排空断言是误用检测，不是异步收尾方案，不能把根放进发起请求Future或依赖panic留住它。

**真实的交接结果。** 测试C桥检查实际 `alpha_recovery_status`，以16字节repr(C)结果区分“未开始”“已归挂载”“核验完成”；EAGAIN不再被Rust误解为普通失败，EIO也不会自动触发retire。Rust句柄包含C静态上下文指针与checked代次，不可Clone；C在begin/advance/finish验证上下文身份、代次与存活状态。跨线程Send仅允许本宿主桥的外部串行模型，线程在join前独占执行根，C不保留结果缓冲的Rust栈指针。C上下文/会话/挂载依然由C静态实例强持；这不是生产Rust FileState、Arc会话包装或一般并发FFI的实现。

**推进与唤醒边界。** `poll_one(now)` 每次最多推进一个后端批次，轮询起点轮转，避免一槽连续占用；无短锁跨C调用。正常跨批继续进入Ready；EIO保留首次错误、句柄与serial，进入带绝对截止值的Backoff。到期前反复调用不再次I/O；执行器以后可用 `next_deadline` 设置预留定时唤醒。宿主测试用真实单调时钟和sleep推进，未安装内核定时器。`notify` 仅检查代次是否仍有效，不是已经实现的IRQ通知或唤醒入队，不能据此声称解决所有唤醒竞争。根ID和槽代次均checked不回绕，外来根/复用前的ID不能操作新任务；已开始后取消/退槽被拒绝。非预期adapter结果、serial变化或时间溢出进入Parked保留责任，需诊断；正向恢复验收覆盖有限I/O失败，不把这些协议异常写成已支持的自动恢复。

**实际证据。** `--owner` 在两种ext4新镜像上各5项，共10项真实C/Rust场景通过：写前EIO、12次写后再次失败、首次写后报错、预算不足后重新预留、无故障多批推进。发起宿主线程执行begin后退出，主控制上下文中的Rust根继续；错误后、每次未终结推进后都检查C门禁/活动记录，核验前retire被拒绝。确认错误观察不消费、完成后仍保留原错，C最终释放3数据块和inode，镜像关闭后只读完整fsck、新只读进程内容/长度和哈希检查通过。原空inode30项和直接尾块26项同时回归通过，七修改C单元双架构编译通过。

任务槽满、取消未开始、旧ID/跨根ID和双槽轮转另有执行核心检查；它们没有真实双挂载并发I/O。宿主链接的是同一固定lwext4源码的实际私有补丁，不是回收函数桩。Rust全局分配计数在start/dispatch区域实测0；线程创建、测试准备与格式化输出在测量区外，C malloc不由该计数器统计。C恢复期缓存分配仍由上一批cache-miss拒绝和预加载保护。该宿主桥两槽Rust根 `sizeof` **168字节**，只是当前payload下的固定执行元数据，不包含C记录、测试桥全局量、线程栈或将来的FileState；不作为生产总内存高水位。记录仍39,144字节，原40KiB上限不变。

`recovery.rs` 已随no_std库双架构编译，既有29项等待/页范围回归通过；真实C/Rust桥只在宿主链接/运行，未作双架构静态链接或QEMU运行。生产 `run_until_idle`、VecDeque及KernelTaskFuture均未修改，本批尚未证明生产队列压力下的调度公平、无分配硬件唤醒/计时、IRQ同步、真实进程取消、异步设备晚到完成或唯一FileState身份。因此完整后端仍PARTIAL，内核执行器接线/三门槛全部NOT_RUN。下一小批优先评审并隔离接入现有执行器的固定就绪/定时唤醒入口，再落实FileState会话引用，暂不扩展extent/xattr或预算/日期。

### 内核执行器与周期时钟隔离接线（11/04）

本批在导出的私有内核中接入 [kernel_probe.rs](../tests/prototypes/s4_executor/kernel_probe.rs)，通过[覆盖脚本](../tests/prototypes/s4_executor/apply_overlay.py)修改原执行器/时钟入口，用[执行工具](../automation/check_stage4_executor.py)构建与运行；生产os/hal/磁盘未改。后端明确模拟初始报错后再失败3/12次，**这是执行器/IRQ通路的内核证据，不能与宿主C镜像证据拼成“真实ext4内核恢复通过”**。

**入口与执行上下文。** 旧 `TimedTaskFuture`/TimerManager 用Box事件和BinaryHeap，不能在恢复开始后依赖新建Timer或增长队列。因此不改普通任务/普通定时器策略，而在原 `run_until_idle` 入口及每次普通Runnable返回后插入一次固定通路检查。已有100Hz用户/内核时钟trap都调用 `timer_tick`，只读单调时钟并更新 [ReservedWake](../tests/prototypes/s4_runtime/dispatch.rs) 的原子截止时间/就绪提示；IRQ不借用可变恢复根、不调用后端、不创建Timer或入普通任务队列。恢复根只由原单核执行器调度上下文访问，另有重入检测；SMP配置在该私有探针编译拒绝。

`arm_deadline` 不清除已到达的信号，避免“处理中发生IRQ→重设截止时间→旧信号被丢掉”。IRQ可能依据旧截止值产生额外提示，但提示不授予资源权限；执行器取走提示后，RecoveryLane仍检查本批状态和期限，不提前重试I/O。若另一槽已就绪，重新保留提示；全部等待则保留最早截止值，下一周期时钟再提示。被测退避20ms，定时粒度沿用10ms周期，未增加中断频率或要求精确到期；非让出执行权的长任务仍可能延后调度，未承诺硬实时界限。原系统idle循环仍保留，不能把提示检查当新增性能/低功耗优化；恢复后端本身没有无界重试/自唤醒循环。

**实际验证口径。** 私有副本 `make test` 通过，包含原3项宿主算法测试和双架构内核构建。RV64/LA64各1次单核QEMU，以32个会反复让出的普通内核Future制造繁忙队列；两个恢复槽在发起内核Future返回后继续推进，其中一槽先完成并让忙任务结束，另一槽继续在空队列阶段等待真实硬件周期IRQ。两槽完成前均不能退槽，最终保留首次错误5、全部排空；分别观察到繁忙/空闲时推进、实际IRQ唤醒及恢复开始/dispatch测量区域堆分配调用0。随后用户shell命令正常。计数是本次功能观测，不用于架构性能比较；每架构1次也不替代压力/长期回归。

分配计数在GlobalAlloc与Allocator入口插入，只针对恢复开始/dispatch测量区；普通任务创建和输出在区外，不能宣称整个内核零分配。时钟专用回调没有分配型操作，保留原TimerManager其他事件行为；未注入整个内核堆耗尽。探针 `ProbeRoot` 的sizeof为240字节，包含模拟payload及观察ID，不含外层Option、唤醒标记/计数器、C恢复记录或未来FileState，不能与此前168字节宿主桥根直接作开销比较。

额外两项宿主测试检验IRQ信号跨重设截止值保留及dispatch期间线程通知不丢，原Rust回归增为31项并随no_std库双架构编译。日志/完整补丁/版本/核验入口见S4索引 `kernel_executor`；首次脚本因通过标记插在shell提示符后超时，保留失败证据并修正解析；随后检测又补为等待完整换行标记，避免串口分块造成指标截断，当前以最新完整证据为准。原失败日志不改写。

**仍未证明的连接。** 生产执行器未安装该通路；内核中没有接真实C回收、FileState或用户syscall发起者取消。本轮只有发起内核Future正常返回；晚到异步设备完成、实际VM访问及所有别名/硬件写入重观察仍未执行，三门槛全NOT_RUN。下一步应先贯通既有块设备错误/flush与C FFI，再接真实回收和FileState会话引用：当前 `Disk::flush` 直接Ok(0)，部分块接口不返回Result，不能把模拟errno接上就说设备失败可恢复。这是原R05已有错误传播缺口，并非新增通用设备重构授权；先限定既定ext4/双架构单核所需入口、验证短计数与flush，不接管无关驱动。若需扩大范围/预算仍按04讨论。

此时可提出一条协作线：按既有G-B1合同独立做双架构PTE写入重观察原型，和后端/FileState线使用不同隔离目录/文件；输出真实命令、权限/陷阱/TLB轨迹、结果及未测项，不改已选B/O2。它不依赖完整ext4恢复，可减少主线等后端期间的硬件验证串行等待；尚未启动任何协作者，当前仍单线。

### 真实设备错误、短计数与DMA资源审计（11/05）

本批原型见 `tests/prototypes/s4_device`，执行区域见02，原始证据由索引 `device_io_audit` 引用。生产os/hal/third_party/镜像及两个内核哈希前后相同；仅在私有导出应用补丁。

**已实现的私有边界。** BlockDevice新增恢复专用可失败读写，默认EOPNOTSUPP，仅活动MMIO/PCI VirtIO驱动实现，不改未启用的旧virtio_blk模块或MMC。两驱动原有`expect`读写保留作普通路径对照；Disk私有副本改走Result。设备返回错误时C回调得到EIO，不能从EIO推断写入未发生。Disk.flush改为实际调用设备；初始化时读取设备FLUSH特性，固定库支持并协商该特性，未提供能力则拒绝，避免库无能力时Ok的语义。当前实测设备支持flush；未测无FLUSH配置/flush失败注入，也尚未把C恢复的外部barrier钩子连接到它。

C桥原来忽略`Ok(n)`的n。私有补丁只接受n等于请求字节数，短计数、0或超报均返回EIO。实际生产blockdev.rs与私有补丁分别用同一宿主驱动运行10个回调场景：完整/短/零/超报/Err各读写一次；原版准确复现错误成功，补丁精确计数才成功。这里是实际Rust C ABI函数加模拟KernelDevOp，非真实设备短写，不证明所有C ABI参数/指针/整数边界均已加固。

**双架构实际运行。** 私有make test通过（原3项算法测试及双架构构建），每架构单核QEMU一次，始终snapshot；在fs初始化后、普通任务启动前同步执行探针。通过实际Disk/C回调读512/4096B、将原内容原样写4096B、设备flush，再对容量末端发出一个读和一个写请求，真实设备返回错误并传到C为5。随后4096B读回与原内容相同、用户shell命令通过。越界请求用于观察真实错误，不是生产允许越界的接口合同；尚未覆盖介质中间写入后报错/部分写、异步完成、取消、正式C回收或完整FileState。

| 同步请求窗口（两架构本次相同） | 堆分配调用 | DMA share次数 / 累计申请4KiB页 / 同时峰值页 |
|---|---:|---|
| C读512B | 1 | 4 / 4 / 4 |
| C读或写4096B | 各8 | 各32 / 32 / 4 |
| 设备flush | 1 | 3 / 3 / 3 |
| 实际设备读或写EIO | 各1 | 各4 / 4 / 4 |

堆计数覆盖GlobalAlloc/Allocator入口，物理页计数覆盖Hal::share/unshare；每窗口结束活跃共享页0。排除队列初始化、其他启动分配和串口输出，既不是整个内核峰值，也不是性能比较。Disk把4096B拆成8次512B，故累计32页不代表同时占32页。

**新阻塞与设计边界。** 双架构share都用frames_alloc(...).unwrap()申请搬运页，库队列add_indirect用Box保存间接描述符；Hal::share返回PhysAddr而非Result。因而此前记录与任务槽预算不足以覆盖真实恢复，新的设备通路也仍可能OOM panic。本批未注入OOM，panic结论来自明确源码路径。副本使用的活动块设备buffer_cache()均为None；不因其他缓存实现存在就宣称已测试/需要重写它。

这与原目标的关系是：恢复记录留下来之后，还必须有资源把目标写回设备。设备资源是已确认事前预留合同的必要前置；涉及块专用Hal/描述符/许可边界的新取舍已写04原后端卡，状态待讨论。建议先做专用预留搬运池并关闭块间接描述符，与直接DMA注册缓冲或改通用库接口比较；尚未实施任何候选，不自动追加投入/日期。完整恢复整合仍未准入，三门槛仍全部NOT_RUN。

### A有界设备原型：实施前请求资源核算（11/06）

用户仅批准设备原型，合同见04。配置：每设备普通2槽、恢复专用1槽，单请求数据512～4096B且512B对齐；每槽固定拥有3个描述符，16项split队列仅用0～8，9～15不开放借用。恢复槽可反复顺序执行读/写/flush，不等待第二槽；尚未接真实元数据修改，只验证取得资源的前置协议。

| 形状 | 设备可读区 | 设备可写区 | 直接描述符 | 实际使用搬运页 / 每槽保留 |
|---|---|---|---:|---|
| 读512～4096B | 16B请求头 | 数据N B＋1B状态 | 3 | 3 / 3个4KiB页 |
| 写512～4096B | 16B请求头＋数据N B | 1B状态 | 3 | 3 / 3页 |
| flush | 16B请求头 | 1B状态 | 2 | 2 / 3页（数据页保留不用） |

每槽搬运物理内存3×4096＝12,288B；三槽9页36,864B。队列描述符16×16＝256B，可用环含保留event字段38B，完成环含保留event字段134B；同一个2页连续区放descriptor/available于第一页、used于第二页，既满足legacy对齐也满足modern配置，共8192B。**每设备物理预留合计11页45,056B（44KiB）**，与旧路径累计/峰值计数无关。CPU侧每槽另有最大4096B暂存、16B头、1B状态、身份世代、操作/长度、完成/取消/共享关联状态；其sizeof、驱动总sizeof及初始化分配在运行证据另报，不冒充总内存峰值。used环和槽中完成字段承担固定完成通知，无新建Waker/事件对象。

普通最多2个完整槽＝6项描述符；恢复专用3项，故普通满额时恢复仍可提交最长3项链；flush实际用2但仍独占本槽3项，不让其他请求借。全部准入在块适配入口，最深BlockHal::share只认当前已预留槽的登记CPU缓冲和固定物理页，不临时分配。固定库队列不公开；本轮在私有内核模块实现限16项/三形状的块专用直接队列，复用Transport，不改通用vendor接口、网络或MMC。

槽状态为Free→Reserved→Submitted→Completed→Reserved（持槽继续）/Free（显式归还）；提交前取消可释放，提交后取消仅移除调用者，设备所有者继续保留槽及全部CPU/DMA缓冲，只有观察used并核对状态后归还。不认识的used身份或不确定设备访问则保持隔离，不用超时假装设备已停止。读数据先落槽内暂存，状态成功才拷给调用者；失败不污染调用者。普通/恢复同步适配也用同一入口，不另走旧分配路径。

队列布局、头/数据/状态顺序及完成归还依据[VirtIO 1.1 §2.6、§5.2.6](https://docs.oasis-open.org/virtio/virtio/v1.1/virtio-v1.1.pdf)，本地固定库仅作实现对照。这里是实现前配置与设计，不代表测试通过；仍需实际双架构、取消/配额/错误及禁止分配验证。

### A完整请求池：实现与出口证据（11/06）

本批由 `tests/prototypes/s4_device_pool/{block_pool.rs,kernel_probe.rs,apply_overlay.py}` 和 `automation/check_stage4_device_pool.py` 实施，索引 `device_request_pool` 指向原始结果及acceptance-summary.json。**支持形状内的设备原型出口PASS；完整恢复/后续接线仍未准入。** 运行命令和原始日志入口见02。

**源码落实。** 新写块专用16项split队列，复用固定库Hal/Transport接口，未复制/修改其私有队列；特性协商仅保留RO、FLUSH、VERSION_1，不协商间接描述符或event-index。三槽固定分区0～2、3～5、6～8，各自绑定预留头/数据/状态搬运页和CPU暂存，9～15不出借。BlockHal::share要求源指针、长度、方向精确匹配当前已准入槽，没有分配回退。header用16B、状态以255毒化，数据最多4096B。设备只接触物理搬运页；所有者用可信mapping记录收尾，不信任设备回写的描述符地址。

每设备物理预留11页45,056B，CPU槽数组sizeof=12,696B；驱动内联对象RV64=128B、LA64=160B，包含现有Transport和帧所有权。另有40B全局共享上下文/设备ID。上述未计分配器取整/元数据、原设备包装/Arc/旧未启用BufferCache对象及测试计数/代码，不能当整机峰值；每guest仍有两块设备，各自独立预留。单槽持有全部资源并可连续读→写→flush，无第二槽依赖。

普通入口固定Class::Ordinary；普通C/Disk、传统直读写包装及恢复实验入口最终均进入同一Driver准入。测试接口可显式选择Recovery，生产权限/挂载许可封装尚未接线。C/Disk可失败入口返回Result；旧void直读写包装仍保留原expect语义，不据此承诺无关调用者的通用错误处理已改造。超过4096B的普通包装分段，Disk当前仍逐512B，合法边界外先拒绝，未发布队列。

**完成与取消。** CPU槽保存身份/世代、Submitted状态、错误和取消标记。设备used确认前不释放任何DMA资源；cancel仅解除发起者，存续设备所有者继续poll。完成时检查used身份/长度、状态，读成功才从槽暂存拷给调用者；错误读保持调用者原内容。驱动保留首次错误和取消错误计数，后续成功不清空，但尚未替代挂载/文件的错误观察者。异常used身份将设备标故障并保持在途隔离；同步适配最多2,000,000轮，未确认时返回EAGAIN并移交槽，不能因超时归还。该轮数是原型防无界轮询配置，不是时间延迟保证。正常执行器加有一轮有界后台收割入口，不在IRQ中借用驱动，也不持自旋锁等待设备。

**双架构实测。** 私有make test通过（原3项算法测试＋两架构构建），两架构各运行普通、有限错误、无FLUSH三种配置，共6次QEMU，每次后续shell通过。全局保留snapshot参数，但显式blockdev实际写入新建私有qcow2覆盖；原始backing盘和生产保护源码/内核前后hash不变。标准及故障配置各11窗口，无FLUSH各1窗口，**共46个从准备到完成/归还的受测窗口，堆与物理帧申请尝试均0**。守卫先实测各拒绝1次申请再清零，测量时不只是旁观计数。

| 观测 | RV64 / LA64均通过的证据 |
|---|---|
| C真实读写 | 512B读1提交/1完成；4096B逐512B读、写各8/8，24次share只复用既有页；改写启动保留区512B、实际读回新内容、恢复原字节 |
| 固定完整槽 | 两普通槽已提交并占满缓冲/描述符/完成状态时，恢复槽仍提交4096B读；普通额度保持占用，原恢复票据继续4096B写与flush；该窗口5/5，无第二恢复槽 |
| 有限真实错误 | QEMU blkdebug连续3个有效地址写返回EIO，C均见5；同地址重试成功。一次真实flush EIO经Disk返回5，下一次成功；另有设备越界读/写EIO，读失败不污染调用者 |
| 同恢复票据错误后继续 | 同一恢复槽连续两次越界读和一次越界写EIO，再在有效地址读、写、flush，6提交/6完成，持槽不变且首次错误仍为5；有效地址的有限注入另由C回调场景证明 |
| 取消 | 读、写、flush提交后发起作用域Drop，收used前恢复槽再次申请仍EAGAIN；存续设备所有者收尾后世代更新，旧票据拒绝；另一个取消错误读留存错误，四次取消均归还 |
| 能力与拒绝 | QEMU关闭write-cache/config-wce及其兼容开关，实际不提供FLUSH特性；读写完成，Disk.flush返回EOPNOTSUPP=95且未提交请求。不推断其他写出语义已获验证 |

**该设备批未扩大证明（后续空inode批另见下节）。** 取消来自真实已发布请求的发起作用域退出，由验证上下文继续收割，不是用户进程kill或真实异步IRQ晚到完成；未知used/设备永不完成只按保留策略实现，未注入设备挂死。不穷尽物理内存，不宣称旧unwrap的OOM panic已复现。未接C恢复barrier、真实回收批次事前取槽、元数据恢复或FileState，因此不声称已重跑1012/1013原反例或证明第一次元数据修改前资源失败零修改；这些是后续接线验收。三门槛仍全部NOT_RUN。

**失败证据保留。** 初版缺RangePPNHal导入导致编译失败；第二轮过滤器上方没有raw层，预期故障数为0而被工具判FAIL；第三轮未限定错误iotype，已武装写错误干扰读请求而停止。最终图为raw→blkdebug→私有qcow2→锁定backing，写/flush规则分别限定iotype，最终实际观察3/1才判PASS。配置原理参照[QEMU blkdebug文档](https://www.qemu.org/docs/master/devel/testing/blkdebug.html)，无FLUSH配置依据[QEMU v8.2.2源码](https://raw.githubusercontent.com/qemu/qemu/v8.2.2/hw/block/virtio-blk.c)。未改失败日志或降低期望。

按11/06设备批授权，当批到设备原型证据检查点停止；下一步是否连接C屏障/真实回收另行决定，预算/检查日期不变，不扩到通用驱动重构。

### C屏障与空inode真实内核恢复（11/06有限小批）

**结论：S4-02隔离副本中，空inode的真实回收与同次挂载恢复通过。** `tests/prototypes/s4_reclaim_kernel/{apply_overlay.py,bridge.inc,disk_methods.rs,kernel_probe.rs}`组合既有后端/设备原型；运行入口见02，机器索引kernel_empty_reclaim。完整后端仍PARTIAL，未准入FileState/生产整合。

实际链路：C会话打开空文件、unlink返回0、最后alpha_session_release进入alpha_recovery_begin；准备四目标与固定缓存后、第一次stage前，alpha_kernel_reserve核验FLUSH并持有完整恢复票据；Disk的读写与alpha_recovery_barrier经同一票据提交至实际MMIO/PCI队列。每次设备完成/状态核验后只回到Reserved；整批重试仍持该槽，最终C写入、flush、独立读回和缓存/内存核对成功后才retire并释放。无能力返回95，未开始stage、身份/pin仍有效、无槽遗留。原slot/DMA容量不变；C记录39,144B不变，夹具另用静态4KiB读回缓冲，不计为生产恢复记录。

责任是存续C挂载/会话和Rust Box<Disk>，由内核验证根调用release/tick收尾；EIO由真实release/tick观察，挂载first_error=5/error_seq=1成功后保留。已返回unlink不是错误观察者。本批同步有界poll等待完成，不连接此前模拟IRQ调度探针或用户进程取消；超时未知完成仍持槽，不假装DMA已停。

| 受测状态（两架构相同） | 观察与判定 |
|---|---|
| 修改前 | 位图空闲数、raw GDT、raw SB及内存SB均1012，inode在用 |
| 位图成功、GDT写EIO | raw位图1013，raw GDT/SB仍1012；confirmed=1、uncertain=2；记录active、pin=1，槽不可再次取得 |
| 同记录重试遇屏障EIO | 四块已确认写入，confirmed=15，但记录和门禁继续保留；原错误序号仍1 |
| 设备恢复后 | 四块目标/校验和/缓存/内存核验后，raw三者均1013；计数只增一次，门禁开放，记录inactive、pin=0、槽归还 |
| 仅屏障EIO | 数据块已写出、raw计数已一致仍不算完成；重试屏障成功与核验后才释放 |
| 无FLUSH | stage前95，raw位图/GDT/SB整块哈希完全相同，计数不变；后续普通清理仅为关闭夹具，不冒充恢复 |

失败期间3个公共入口及5个低层入口探针均EBUSY，防止分配/旧缓存写出；这证明指定入口受门禁，不等于真实并发交错全覆盖。恢复后创建replacement复用同inode但incarnation不同，旧token访问/写入ESTALE，新512字节内容运行时和关闭后独立读取一致。

最终私有make test通过（原3项算法测试＋双架构构建），RV64/LA64各4模式共8次实际QEMU运行，正常卸载与关机后8份镜像e2fsck -fn全0，debugfs只读验证内容且镜像hash不变。证据 `tests/results/20261106T120107.070643Z-s4-reclaim-kernel` 的result/acceptance-summary/final-verification及每模式日志。设备窗口各架构65/115/90/0，共540次均强制禁止且零堆/物理页申请；独立的首次stage至retire C链计数，heap/frame/C malloc-calloc-realloc调用也均0。准备阶段可能申请cache，ext4_bcache.c的malloc/calloc仍存在；恢复期禁止cache miss，固定pin及目标缓冲避免走这些点。不能推广到其他布局、普通I/O或整内核零申请，未做准备阶段OOM panic注入。

**失败尝试及新增边界：** 早期native配置/errno和FILE依赖导致编译失败，私有构建固定16缓存、lib-only、系统errno、关闭debug并补stdio声明后通过，未改生产或vendor。夹具普通cache flush留下内存SB1012而raw SB1013（113841证据），本次在开启恢复/故障前显式ext4_sb_write，确保不是把准备不一致误当回收故障；通用同步写出责任仍未解决。额外三设备启动实验中普通基线读EAGAIN、根挂载EIO（115646证据），尚未定位，未扩展通用驱动。本批最终回到双设备终止式内核，在VFS初始化前自测并关机；因此不能宣称后续shell/普通根挂载通过。失败证据保留于同日相应s4-reclaim-kernel目录，详见机器索引prior_attempts。

本批仅空inode/32MiB单块组/同次挂载；复杂截断、extent/间接块/xattr、用户取消、FileState、真实IRQ异步恢复、掉电/跨启动均未测，G-B1/2/3仍NOT_RUN。已停检查点，预算和日期不增；新增普通写出/启动问题是实际整合前的风险证据，后续是否定位及范围须共同决定。

### 普通同步与首失败读：有界定位结论（11/06，未修复）

证据`tests/results/20261106T132449.126998Z-s4-diagnostics/{result,acceptance-summary,final-verification}.json`，索引sync_startup_diagnosis，命令与配置见02。两个私有导出（原驱动、请求池仅加诊断）分别make test，再各架构3场景，共12组；诊断收齐不等于缺陷修复或12组启动全PASS。

**普通同步提交责任。** 实际调用链为sys_fsync→Inode::sync→Ext4Inode::sync→Ext4File::file_cache_flush→C ext4_cache_flush/ext4_block_cache_flush，再调用SuperBlock.device.flush。源码入口分别os/src/syscall/fs.rs:1593、os/src/fs/ext4/inode.rs:107、third_party/lwext4_rust/src/file.rs:266及native ext4.c:1425。设备flush只处理已提交写；C cache_flush只遍历块缓存，内存fs.sb不属于该缓存。inode分配更新内存SB free_inodes_count，显式SB写出在ext4_umount→ext4_fs_fini→ext4_sb_write（native ext4.c:444、ext4_fs.c:126）。普通alpha_session_flush同样只刷块缓存。

两架构×两驱动的4组同步对照均：fresh32MiB/1024inode初始空闲1013 → 创建空文件后内存SB/原始位图/GDT均1012、原始SB1013 → **真实Ext4Inode::sync返回Ok，原始SB仍1013** → 正常卸载原始SB1012 → 关闭后只读fsck通过、独立读镜像字段1012，检查前后hash不变。原始读取通过实际设备接口，绕过C缓存。VFS superblock仅用最小持有者提供同一实际设备，真实inode方法/C挂载/设备flush没有替换；未执行用户FD/syscall分派，不称完整fsync端到端验收。

这既不是新A池引入，也不是增加设备flush就能解决的缺口。cache_flush的窄语义有明确源码依据；但当前更高inode同步入口没有另行提交SB。需要在后端/FileState完整同步接线前明确挂载共享元数据提交及成功边界，属于该接线的阻塞；不能由一个总体计数字段就断言所有POSIX fsync行为失败，或擅自规定每次文件同步必须提交整个挂载的全部统计。本轮未改接口/写出责任，不重开已接受的空inode恢复出口。

**首笔失败读与设备状态。** 固定同一1GiB根盘backing和相同挂载前流程，RV沿旧x0/bus0、x1/fresh32MiB/bus1、x2/root/bus3、NIC/bus2布局。单设备两驱动正常；旧三设备首笔读均指向sda0=x2、物理MMIO0x10004000、1GiB、sector2/512字节。读取前设备status=0，另外两盘status=15。原驱动同一请求一直未完成，30秒由宿主终止，不能写成它返回EAGAIN；池记录slot0 Submitted、slot1/recovery Free，avail1/used0/device-used0、submitted1/completed0，EAGAIN唯一命中sync-poll-budget-exhausted。普通剩余描述符3..5、恢复6..8仍空闲，首请求已取得0..2；不存在这笔请求因容量不够而被拒绝。

根因位于已有设备发现代码：os/src/devices/manager.rs:113附近第二轮为找网卡重新构造每个MmioTransport；遇Block执行continue，临时对象析构。vendor/virtio-drivers/src/transport/mmio.rs:554的Drop会set_status(empty)，把已有驱动正在持有的同一设备重置。DTB扫描顺序中bus3块设备先于bus2网卡，找到网卡后break，所以bus1/0未被这轮扫描重置。QEMU trace确实记录该块设备data_plane_start后、首读前data_plane_stop，实际寄存器0与代码副作用相符；队列未产生pop/read/complete。无网卡的早期诊断配置会遍历并重置更多设备，不作为正式同配置对照；网卡/第三盘交换顺序的预备对照首读均正常，只作为拓扑依赖旁证。

实际错误由诊断调用者看到；正常Disk::read把底层errno变成-1，C bread再映射EIO，VFS挂载调用处没有重试（旧真实回收启动实验已观察C EIO及panic）。最终诊断按要求停首失败读，没有为复现额外跑完整用户态。池超时后保留pending/取消标记，未假归还DMA；另一个空槽不是重置设备的修复。LA64对应PCI单/三设备首读和根盘C挂载通过，不能把RV MMIO状态寄存器规则套到PCI BAR；最终状态采样仅编译在RV。结论限这些实测配置，未宣称全部启动配置可靠。

**影响与停止点。** 元数据提交分工影响完整后端同步；MMIO重复所有权影响对应初始化拓扑及扩大设备接线。二者都不阻塞独立无盘G-B1（已经通过）。本批仅定位，未扩池、修改通用驱动/HAL、修复发现流程或接FileState；原预算/检查日期不变，下一修复范围见04待讨论反馈。

### G-B1：双架构真实用户态单页重保护（11/06）

**G-B1单页硬件子验证PASS；正式G-B1未闭合，G-B2/3仍NOT_RUN。** 独立原型`tests/prototypes/s4_gb1/kernel_probe.rs`与`automation/check_stage4_gb1.py`未安装后端/驱动原型，不初始化设备或文件系统，QEMU没有磁盘。私有make test（宿主原3项及双架构构建）通过；RV64/LA64单核各运行一轮程序，每轮内部6次读→写→重保护。证据`tests/results/20261106T130425.778881Z-s4-gb1/{result,gate-results}.json`，机读gb1_single_page；formal_boundary明确原01合同要求的共同页通知/快照接线尚未执行，故正式gate为UNKNOWN，不使用初步gate-results绑定计PASS。

原型通过现有HAL的TrapContext/restore进入真实U态，独立用户页表共享必要内核映射；代码页与数据页分开。每次先用户读取同一数据页并ecall返回，再执行不同字节的store。设置PTE W=false，LA同时清D，经真实TLB全刷；实际store触发StorePageFault，断言此前物理内容不变且W仍为0，先增加软件通知序号，再设W/D并刷TLB放行同一指令。用户store完成后ecall返回，撤W/TLB后复制物理页，验证6个不同字节32/51/70/89/108/127，再进入下一轮。每轮保留arm→notice→grant→snapshot-complete四事件，权限/通知/内容断言均通过。

不重保护的对照实际写入成功但软件通知为0；LA一次PME由现有HAL内部处理为Processed，显示保留W仅清D会绕过软件观察。RV原set_dirty(false)仍为空操作，运行arm记录D=1，清W仍能强制真实通知；本路线不依赖精确清D。未改生产HAL，隔离通知由验证根接收，尚未接FileState/fault等待协议。

这里的“同步”边界由夹具直接撤权、复制和确认，不是生产fsync或真实文件I/O；数据页代表待跟踪文件页，但未映射实际文件。只证明单页的硬件重新观察/通知先于授权能力，不证明别名覆盖、多进程/取消、并发复制稳定性或完整同步正确性。它不依赖超级块flush/三设备启动排查，两项问题不能据此阻塞已过的G-B1。后续改动失效时须重验该绑定，不能凭已有PASS放行完整整合。

### S4-02 局部修复与共同页/别名最小接线验证（11/10）

本批原型见 `tests/prototypes/s4_file_sync` 与 `automation/check_stage4_file_sync.py`，证据见 `tests/results/20261110T130441.823830Z-s4-file-sync/result.json`（索引 `file_sync_repaired`）。生产保护文件哈希未改（`protectedUnchanged: true`）。

**1. MMIO transport 唯一所有权修复：**
针对此前在 RV64 三设备拓扑中发现的二次扫描网卡重置已初始化块设备缺陷，修改 `os/src/devices/manager.rs`：每个 MMIO 设备仅在首次枚举时构建单一拥有的 transport 并立即分类移交（Block 挂载入设备表，Network 暂存所有权供网卡初始化），未支持的设备显式析构重置且后续扫描绝不再重复构造同一设备的 transport。实测在 RV64 和 LA64 上，面对原始拓扑（0,1,3）与重排拓扑（3,0,1），全部 3 个块设备首读均正常完成，根盘挂载成功并正常启动 Shell，彻底消除了启动重置缺陷。

**2. Ext4 挂载级显式元数据提交：**
针对此前 `Ext4Inode::sync` 仅刷新局部块缓存而未持久化超级块的问题，在 C 端实现 `alpha_mount_commit`，在 Rust 根端通过 `Superblock::commit_metadata` 实现挂载级元数据显式提交契约。在文件数据写回后，显式将内存超级块及组描述符刷出至块设备并调用设备 `flush()` 屏障。实测用户态 `fsync()` 返回前，磁盘超级块空闲 inode 计数与内存完全同步（mem == disk == 64834）。用例分别注入提交阶段与屏障阶段的 EIO 故障，内核均如实向用户态返回 -1 且设置 errno=5，并保留待提交责任，二次 fsync 重试均成功提交。

**3. G-B1/B2/B3 双架构真实用户态多轮与别名验证：**
通过真实 musl C 用户程序 `s4-file-sync` 在双架构 QEMU 中实测：
- **G-B1 反复写入重新观察**：单页 MAP_SHARED 映射在首轮读取 'Q' 后连续 3 轮写入（'A', 'B', 'C'）。每次 `fsync()` 调用触发内核 `s4_reprotect`，物理页剥夺写权限并刷新 TLB；用户态再次写入正确触发缺页 Trap 并产生 `S4_PAGE_NOTICE`，随后授权写权限；
- **G-B2 全部共享别名覆盖**：对同一文件映射第二个别名 `alias`，通过 `alias` 写入 'D' 后，主映射 `p` 经 `fsync()` 校验即时同步可见；通过 `p` 写入 'E' 后，`alias` 校验即时同步可见；
- **G-B3 受控快照与磁盘持久化**：在页关闭受控保护窗口内完成原子快照并提交底层磁盘，底层独立原始扇区读回（`S4_RAW_FILE`）完全吻合用户写入数据。

至此，S4-02 规划的小任务 4.2.1 与 4.2.2 已在隔离环境中全部闭环通过。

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

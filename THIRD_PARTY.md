# 第三方来源、改动与许可

更新于 2026-12-27。这里只维护当前来源与许可事实；逐次迁入过程见历史归档，完整原始声明仍在相应源码和 LICENSE 中。

## 交付版来源标记

技术文档第 1 章和[附录](docs/submission/README.md) 区分代码基座、架构参考和直接依赖。本次在迁入清单中仍使用的 Chronix 源文件、lwext4 及 Rust 封装等文件头补充出处，保留原作者声明。清单的哈希记录原始迁入内容，不随新增注释更新。构建时解包的第三方依赖保留原始源码包与许可证。

## 固定来源

| 来源 | 固定版本 / 记录 | 当前使用范围 |
|---|---|---|
| [Chronix](https://github.com/THRAI/chronix/tree/413b2c0f774c3e88f426ae7a1024cabcdc1a821c) | `413b2c0f774c3e88f426ae7a1024cabcdc1a821c`；[来源锁](docs/baseline/chronix-source-lock.json)、[迁入清单](docs/baseline/imported-files.json) | os、hal/hal-marco、utils、user、attach、etc 与许可证；AlphaOS 是派生适配，不继承上游成绩 |
| [StarryX](https://github.com/2zuqisong/StarryX/tree/3a3971c9047fbcea4ecbf75b22206e5bfbd971ec) | `3a3971c9047fbcea4ecbf75b22206e5bfbd971ec` | 架构参考，未接入第二套内核主干 |
| lwext4_rust / lwext4 | [独立来源锁及原文件哈希](docs/baseline/lwext4-source-lock.json) | third_party/lwext4_rust source-only 本地覆盖，从 C 源码生成双架构静态库，未复制预编译库 |
| Cargo vendor | 固定上游 archive SHA-256 `86e0824c2275927f287747299f723283dad4a67e50742da67b4fd591c60a68ed` | 保留每包声明/checksum；包括 fdt MPL-2.0、smoltcp 0BSD 等，不统一改为根许可 |
| musl 交叉工具链 | [版本、来源与哈希锁](config/native-toolchains.lock.json) | 下载包仅在忽略缓存，保留随包声明；工具及运行库与本队代码的许可分别核对 |
| 历史镜像 / 固件 | [运行资源锁与派生配方](tests/runtime.lock.json) | 父盘副本加入自建双架构 initproc/probe；BusyBox 本体未重建。权威父盘 URL 未知，不是正式镜像 |

为支持比赛容器断网编译，`automation/package_rust_sources.py` 从上述锁定的 Chronix 归档提取 Rust 依赖和随包许可，生成 `third_party/rust-sources.tar.xz`（SHA-256 `cc0e0cfac5dfa5e66ea271cd4661feb3e51d8253a54a662b5a5b4ae1fe70d3fc`）。归档剔除预编译文件和由本地 C 源码覆盖的 lwext4 包，并同步 Cargo 每包文件清单。平台过滤隐藏目录后，构建从 `config/cargo-vendor.toml` 恢复 Cargo 配置。比赛镜像提供 GCC 和 binutils，本仓库只记录其目标、版本和 GCC 指纹。

未将上游 PDF、IDE 配置、镜像或产物作为内核源码提交；上游附带的 `attach/riscv/sqlite3` 预编译程序本地保留并忽略。迁入前 AlphaOS 宿主页对齐算法保留，旧启动骨架可从基础提交 `d2f262b` 恢复。

## S3-R02 只读研究来源

2026-10-29：新增 Chronix/StarryX/NoAxiom/MangoCore 固定版本的架构阅读与对比，精确提交、Git blob/SHA-256、文件/关键符号及原始 URL 见 [研究来源锁](docs/baseline/stage3-architecture-sources.json)，使用范围和声明边界见 [03](docs/03-architecture-and-research.md#s3-r02--参考架构研究)。快照只放忽略缓存，无参考代码新迁入生产实现。所查 StarryX 顶层与 xprocess/xcache/xuspace 清单未提供明确许可声明，不能把其 ArceOS 子树声明外推覆盖这些模块；后续直接复用仍须先核清。根许可文本和第三方来源注释保留于原快照，研究本身不表示新增复用授权或解决现有许可缺口。

## AlphaOS 实际改动

- 工程：包名/banner 标明 Chronix 派生；统一 Cargo workspace、固定工具链、构建入口、依赖及资源锁、验证工具与操作说明。
- 平台：修复 LA64 链接/物理入口和用户程序链接脚本，构建两架构 initproc 派生测试盘。
- C 依赖：重写 build.rs 使用固定 musl GCC/CMake 从源码构建；修复 wrapper 的 file_cache_flush CString 错误路径释放。
- 2026-12-03 的 loop 卷支持修改了固定 lwext4 源码的挂载槽和匹配策略，以及 Rust wrapper 的挂载失败清理、日志启停和块 I/O 长度检查。原始文件与版本仍见 lwext4 来源锁。用户态 `mkfs.ext3` 和 `mkfs.ext4` 使用 AlphaOS 源码入口，加上同一版本的 lwext4 和带原始许可声明的 `blockdev/linux/file_dev.c`，由锁定 GCC 静态编译并嵌入启动程序。仓库交付对应源码和构建入口。
- 功能：补 fsync/fdatasync 的 FD/类型校验、ext4 脏页与块设备 flush；修复部分副核初始化、在线 CPU 选择和串口同步。双核仍未稳定，不代表全部 syscall 已验。
- 验证：实际用户态交互、独立启动重复验收、有限 ABI/压力、隔离盘跨启动持久化与输入审计；架构/研究见 [03](docs/03-architecture-and-research.md)。

保留原作者、根 GPL v3 文本和各文件声明（包括 HAL manifest 原有 GPLv3 字段）。不能以根 LICENSE 覆盖第三方许可；新增引用仍需记录来源、版本、许可和修改。

## S4-02 隔离后端改动

2026-11-01：`tests/prototypes/s4_backend` 包含本队新增的会话/固定表、按偏移I/O/显式释放及故障镜像测试驱动，`apply_overlay.py` 仅对 `tests/results` 私有副本修改固定 lwext4 的 ext4.c/ext4_fs.c/ext4_ialloc.c/ext4_bcache.c/ext4_balloc.c/ext4_blockdev.c/ext4_super.c。原版本和原始文件哈希继续以 [lwext4 来源锁](docs/baseline/lwext4-source-lock.json) 为准，导出的完整文件保留全部原作者/许可头；实际源指纹、完整差异、生成配置与执行证据见 [S4 索引 backend_sessions](docs/baseline/stage4-preparation.json)。

改动范围为：会话/身份固定与延迟释放、unlink/目录/卸载/allocator guard、错误传播和故障调度点；11/02 按已确认方案1增加空 inode 的有界同次运行前向恢复；布局/CRC纯helper沿用该固定C源码的计算，输出完整源码保留原声明，源和修改点均可从机器证据/完整diff追溯。非空/extent/xattr等完整恢复及内核联合验证未完成。生产第三方源码保持原样，本次未迁入另一份上游代码或改变原文件许可；既有 Rust wrapper/musl 归属问题继续 NEEDS_REVIEW。

## 许可核对

### 执行区域

Linux / WSL Bash；已准备 vendor。

```bash
cd /home/yihan/workspace/kernel-contest/ours/alphaos
make license-check
```

预期当前 `NEEDS_REVIEW`、退出 2；精确依赖声明和文件哈希在 `tests/results/<UTC>-licenses/result.json`。这项核对尚未全部通过。

| 核对项 | 结论 |
|---|---|
| Chronix / HAL | 根 GPL v3 文本、原作者及原始声明保留；本队没有将其改为宽松许可 |
| lwext4 的 extent/xattr C 文件 | 固定源文件头明确允许 GPL v2 或后续版本，已保存哈希；与只写 GPL v2 的情形区分 |
| Rust wrapper | 固定包清单写 GPL-2.0，未在所查 wrapper 文件中找到明确的后续版本授权；不能用许可证末尾的示例文字补造该授权 |
| musl 来源片段 | c/ulibc.c 标注 musl 来源，详细归属仍应向上游核实，保留原文件并记录缺口 |
| 其他 Cargo 依赖 | 按实际 metadata 导出各自 license/source/版本，工具依赖与内核源码不混为同一许可 |

GNU 官方说明区分 GPLv2-only 与允许后续版本的情形：[许可兼容说明](https://www.gnu.org/licenses/license-list.en.html#GPLv2)。本项目据此保留 Rust wrapper 的兼容性核对项，不能宣称整个组合已获得 GPLv3 兼容性确认。

闭环路径：取得 wrapper 权利方明确的后续版本授权/兼容授权，或替换为授权清晰的实现并重新验收。当前未擅自联系作者、重授权或删除声明。工具链发布包仅进入忽略缓存；其许可和运行库声明仍随原包保留，工具本身与本队代码的授权分别记录。

11/04隔离直接尾块扩展仍复用固定lwext4的布局及原checksum帮助函数；修改ext4_balloc.c暴露只读校验包装、ext4_bcache.c增加恢复期分配门禁，均仅应用于tests/results私有副本，原声明保留。直接指针/目标记录/跨批协议和测试为AlphaOS新代码，未将隔离补丁接入生产源或启用JBD。

11/05设备审计覆盖仅修改私有导出的AlphaOS块设备/DMA/Disk以及固定lwext4 Rust wrapper的回调计数判断，保留导出原文件与声明；未改vendor VirtIO库。原版/补丁源码哈希、完整差异、固定vendor源码摘录见S4索引device_io_audit。s4_device探针/覆盖工具为本轮新增，未解除既有wrapper许可核对缺口。

11/06 A有界设备原型：s4_device_pool为新写的固定形状块请求池、16项split直接队列与探针，按VirtIO 1.1布局实施，未复制或修改vendor队列；复用锁定virtio-drivers的Hal/Transport接口和原MMIO/PCI映射。原声明随私有导出保留。QEMU 8.2.2 blkdebug仅用于故障注入，完整命令/规则与源码hash在设备请求池证据中；生产os/hal/third_party/vendor不改，已有wrapper许可缺口不据此消除。

11/06空inode真实内核小批：s4_reclaim_kernel为新写的隔离组合覆盖、C夹具与Rust桥，复用前述lwext4固定会话/有界记录和块请求池。私有native配置固定16缓存/系统errno/lib-only，关闭debug后在ulibc补stdio声明；C分配宏只增测试追踪，设备与C生产源码均未改。原作者声明随导出保留，完整diff/源码manifest、QEMU blkdebug规则与原始失败见kernel_empty_reclaim证据；不改变现有许可审查状态。

11/06定位与G-B1：s4_diagnostics的C原始计数观察、真实Inode同步夹具和只读寄存器/队列诊断，以及s4_gb1的双架构用户态单页程序/权限轨迹均为新写隔离验证代码；复用既有HAL切换、页表/TLB和lwext4接口。MMIO重置结论依据保留的原DeviceManager及锁定virtio-drivers Drop源码，没有修改vendor或生产发现流程。QEMU内建trace/blkdebug仅作测试，原始命令、配置、源码manifest/diff和失败尝试在sync_startup_diagnosis/gb1_single_page证据中；来源/许可待审项保持。

11/10局部修复与真实用户态G-B1/B2/B3接线：s4_file_sync增加显式挂载元数据提交C函数alpha_mount_commit及Rust Superblock方法，修改DeviceManager为单次分类移交transport，增加支持5轮读写/别名的真实用户态程序user.c。私有修改仅应用于隔离测试副本，保留原作者及许可证头；完整差异与源码指纹在file_sync_repaired证据中；生产源码保持原样，现有wrapper许可核对缺口继续保留。

### musl 1.2.5

[上游源码](https://musl.libc.org/releases/musl-1.2.5.tar.gz)原包保存在 `third_party/musl-1.2.5.tar.gz`。MIT 许可和各文件声明见 `third_party/musl-COPYRIGHT` 和原包。构建脚本校验 SHA-256，应用 `third_party/musl-alphaos.patch` 后离线编译。AlphaOS 修改了标准流整块读写、单段系统调用、对齐复制和四个调度接口。动态解释器适用于 RV64 LP64 和 LA64 LP64D。设置 `ALPHAOS_USE_MUSL_RT=0` 可使用镜像原有的运行库。

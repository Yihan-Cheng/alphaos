# 第三方来源、改动与许可

更新：2026-11-01。这里只维护当前来源与许可事实；逐次迁入过程见历史归档，完整原始声明仍在相应源码和 LICENSE 中。

## 固定来源

| 来源 | 固定版本 / 记录 | 当前使用范围 |
|---|---|---|
| [Chronix](https://github.com/THRAI/chronix/tree/413b2c0f774c3e88f426ae7a1024cabcdc1a821c) | `413b2c0f774c3e88f426ae7a1024cabcdc1a821c`；[来源锁](docs/baseline/chronix-source-lock.json)、[迁入清单](docs/baseline/imported-files.json) | os、hal/hal-marco、utils、user、attach、etc 与许可证；AlphaOS 是派生适配，不继承上游成绩 |
| [StarryX](https://github.com/2zuqisong/StarryX/tree/3a3971c9047fbcea4ecbf75b22206e5bfbd971ec) | `3a3971c9047fbcea4ecbf75b22206e5bfbd971ec` | 架构参考，未接入第二套内核主干 |
| lwext4_rust / lwext4 | [独立来源锁及原文件哈希](docs/baseline/lwext4-source-lock.json) | third_party/lwext4_rust source-only 本地覆盖，从 C 源码生成双架构静态库，未复制预编译库 |
| Cargo vendor | 固定上游 archive SHA-256 `86e0824c2275927f287747299f723283dad4a67e50742da67b4fd591c60a68ed` | 保留每包声明/checksum；包括 fdt MPL-2.0、smoltcp 0BSD 等，不统一改为根许可 |
| musl 交叉工具链 | [版本、来源与哈希锁](config/native-toolchains.lock.json) | 下载包仅在忽略缓存，保留随包声明；工具及运行库与本队代码的许可分别核对 |
| 历史镜像 / 固件 | [运行资源锁与派生配方](tests/runtime.lock.json) | 父盘副本加入自建双架构 initproc/probe；BusyBox 本体未重建。权威父盘 URL 未知，不是正式镜像 |

未将上游 PDF、IDE 配置、镜像或产物作为内核源码提交；上游附带的 `attach/riscv/sqlite3` 预编译程序本地保留并忽略。迁入前 AlphaOS 宿主页对齐算法保留，旧启动骨架可从基础提交 `d2f262b` 恢复。

## S3-R02 只读研究来源

2026-10-29：新增 Chronix/StarryX/NoAxiom/MangoCore 固定版本的架构阅读与对比，精确提交、Git blob/SHA-256、文件/关键符号及原始 URL 见 [研究来源锁](docs/baseline/stage3-architecture-sources.json)，使用范围和声明边界见 [03](docs/03-architecture-and-research.md#s3-r02--参考架构研究)。快照只放忽略缓存，无参考代码新迁入生产实现。所查 StarryX 顶层与 xprocess/xcache/xuspace 清单未提供明确许可声明，不能把其 ArceOS 子树声明外推覆盖这些模块；后续直接复用仍须先核清。根许可文本和第三方来源注释保留于原快照，研究本身不表示新增复用授权或解决现有许可缺口。

## AlphaOS 实际改动

- 工程：包名/banner 标明 Chronix 派生；统一 Cargo workspace、固定工具链、构建入口、依赖及资源锁、验证工具与操作说明。
- 平台：修复 LA64 链接/物理入口和用户程序链接脚本，构建两架构 initproc 派生测试盘。
- C 依赖：重写 build.rs 使用固定 musl GCC/CMake 从源码构建；修复 wrapper 的 file_cache_flush CString 错误路径释放。
- 功能：补 fsync/fdatasync 的 FD/类型校验、ext4 脏页与块设备 flush；修复部分副核初始化、在线 CPU 选择和串口同步。双核仍未稳定，不代表全部 syscall 已验。
- 验证：实际用户态交互、独立启动重复验收、有限 ABI/压力、隔离盘跨启动持久化与输入审计；架构/研究见 [03](docs/03-architecture-and-research.md)。

保留原作者、根 GPL v3 文本和各文件声明（包括 HAL manifest 原有 GPLv3 字段）。不能以根 LICENSE 覆盖第三方许可；新增引用仍需记录来源、版本、许可和修改。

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

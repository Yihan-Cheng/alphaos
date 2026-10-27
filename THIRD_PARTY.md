# 第三方来源与修改记录

AlphaOS 于 2026-10-26 执行 TAKE-02，迁入 Chronix 固定提交 `413b2c0f774c3e88f426ae7a1024cabcdc1a821c`（`https://github.com/THRAI/chronix.git`）。原作者信息、源文件声明与根 GPL v3 LICENSE 保留；HAL manifest 原有 `GPLv3` 字段保留。原始文件清单及哈希见 [迁入清单](docs/baseline/imported-files.json)，全部上游与依赖记录见 [来源锁](docs/baseline/chronix-source-lock.json)。

迁入范围：os/、hal/（含 hal-marco）、utils/、user/、attach/、etc/、LICENSE。未将上游 PDF、IDE 配置、镜像或编译产物作为 AlphaOS 源码提交。根 Cargo.toml、Cargo.lock 与 source replacement 配置从该固定版本合并。原 AlphaOS 宿主页对齐算法保留；原启动骨架可通过历史 HEAD 和 TAKE-01 快照恢复。

本轮修改：

- `os/Cargo.toml` 包名改为 alphaos-kernel，保留原作者；`os/src/banner.rs` 输出 AlphaOS 并标明 Chronix 派生。
- 新增 `os/build.rs`，按目标选择原 QEMU 链接脚本；删除 os/hal/user 的原 cargo 配置模板，统一根 source replacement。HAL 和 utils 实现未修改。
- `user/build.rs` 和按架构拆分的链接脚本修复 LA 用户程序仍使用 RISC-V OUTPUT_ARCH 的配置；user/Makefile 改为显式目标的 workspace 编译。用户程序本轮未编译/运行。
- 重写根 Makefile、automation 构建/准备/运行/测试入口和开发容器配方，固定 nightly，分开宿主测试与内核构建。依赖的外部版本、source、checksum 保持上游锁定值。

依赖包的许可证各自保留，不能将根 LICENSE 作为所有包的唯一许可证。vendor 包从固定上游 archive 获取，包 SHA-256 为 `86e0824c2275927f287747299f723283dad4a67e50742da67b4fd591c60a68ed`；内含 `.cargo-checksum.json` 和各包声明。其中 lwext4_rust manifest 标为 GPL-2.0，携带 LICENSE.GPLv2 和 C 库 LICENSE；fdt 为 MPL-2.0；smoltcp 为 0BSD；其余详见来源锁。早期阶段使用 vendor 内静态库；本次补强已改为下述源码构建，许可核对仍有未闭合项。

后续修改应继续保留上述归属，并在交接记录中标明相对固定基线的修改与验证范围。

BOOT-RV 更新：已用 AlphaOS 构建内核实际运行历史镜像内的 RV64 initproc / BusyBox 并完成最小工作流；本轮没有重建 user/ 或 BusyBox 本体。自动冒烟为项目新增工具，该历史验证当时使用锁定预编译 C 库。此结果不继承上游完整功能或比赛成绩。

阶段 2 更新：LA64 的 QEMU 链接基址和 HAL 物理入口已修正到高端 RAM；HAL 不再属于完全未修改的上游文件。测试盘由锁定历史父镜像派生，加入从 user/ 构建的两架构 initproc；BusyBox 本体未重建。派生配方、原始父盘及输入/输出哈希在 tests/runtime.lock.json，原有许可与作者保留。


补强更新（2026-10-27 收尾）：导入 source-only `third_party/lwext4_rust`，来源、原始文件哈希及固定 ext4fs revision 见 docs/baseline/lwext4-source-lock.json；未复制静态库。Cargo patch 选择本地源码，重写 build.rs 以固定 musl GCC/CMake 生成静态库，修复 Rust file_cache_flush 的 CString 错误路径释放。工具链锁在 config/native-toolchains.lock.json，下载包仅缓存并保留其原声明。

新增 fsync/fdatasync 的 FD/类型检查、ext4 脏页与设备 flush；修改双核初始化/在线 CPU 选择及串口锁，并增加用户态 ABI probe 和验证工具。改动不代表所有原有 syscall 均已验证。C extent/xattr 文件头为 v2-or-later；Rust wrapper 与 musl 片段的遗留项见 docs/license-review.md，不能以根 GPLv3 覆盖其授权。

提交范围补充：上游 attach/riscv/sqlite3 为预编译程序，本地保留但不纳入源码提交；原始来源清单仍保留其上游记录。

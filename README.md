<p align="center">
  <img src="docs/assets/nwpu.png" height="100" alt="西北工业大学校徽">
  &nbsp;&nbsp;&nbsp;&nbsp;
  <img src="docs/assets/alphaos.png" height="100" alt="AlphaOS 标志">
</p>

<h1 align="center">AlphaOS</h1>

<p align="center">
  <strong>面向 RISC-V64 与 LoongArch64 的 Rust 异步宏内核</strong><br>
  西北工业大学 · AlphaOS 团队
</p>

<p align="center">
  <a href="https://github.com/Yihan-Cheng/alphaos">开发仓库</a> ·
  <a href="docs/submission/AlphaOS技术文档.pdf">技术文档</a> ·
  <a href="https://pan.baidu.com/s/1e8j_DG_dKb99a040jEexFg?pwd=suis">演示视频</a> ·
  <a href="docs/02-build-and-test.md">构建与运行</a>
</p>

AlphaOS 是西北工业大学 AlphaOS 团队基于 Chronix 开发的操作系统内核，参加了 2026 年全国大学生计算机系统能力大赛中西部与华南区域赛的操作系统内核实现赛道。

项目让两种处理器架构共用一套内核子系统，通过 Linux 系统调用接口为用户程序提供进程、内存、文件和网络服务。仓库包含内核源码、用户程序、构建工具与测试用例。团队在 QEMU 上运行了双架构测试，并在 VisionFive 2 开发板上验证了部分功能。

**参赛队员**　成弈含、杨启明　　**指导教师**　张羽

## 作品材料

1. [**AlphaOS 技术文档（PDF，77 页）**](docs/submission/AlphaOS技术文档.pdf)
2. [**作品演示视频（百度网盘）**](https://pan.baidu.com/s/1e8j_DG_dKb99a040jEexFg?pwd=suis)　提取码 `suis`
3. [**技术文档附录**](docs/submission/README.md)　交付版本、AI 工具使用补充说明、开源来源与许可

## 系统架构

![AlphaOS 总体架构：用户程序经系统调用进入内核，任务调度、虚拟内存、文件系统和网络共用双架构硬件抽象层](docs/assets/architecture.png)

以程序读取文件为例，内核先根据文件描述符找到打开的文件，再由文件系统查找所需的数据页。若数据已在缓存中，内核可以直接把内容交给程序。若需要等待设备读取，调度器可以让其他就绪任务运行，等数据到达后再唤醒原任务。

这条流程在两种架构上共用。底层的异常入口、页表操作和中断控制器由硬件抽象层（HAL）分别适配。

| 子系统 | 主要职责 | 源码入口 |
| --- | --- | --- |
| 进程与调度 | 管理任务的创建、运行、等待与唤醒 | [执行器](os/src/executor/) · [任务管理](os/src/task/) |
| 虚拟内存 | 管理进程地址空间、文件映射与缺页处理 | [内存管理](os/src/mm/) · [映射系统调用](os/src/syscall/mm.rs) |
| 文件系统 | 提供文件读写、缓存与同步 | [页缓存](os/src/fs/page/) · [ext4](os/src/fs/ext4/) · [tmpfs](os/src/fs/tmpfs/) |
| 进程间通信与网络 | 通过管道和套接字传递数据 | [页流](os/src/utils/page_stream.rs) · [套接字与网络](os/src/net/) |
| 启动与硬件适配 | 初始化平台和设备，启动首个用户进程 | [硬件抽象层](hal/) · [设备驱动](os/src/drivers/) · [初始进程](user/src/bin/contest_init.rs) |

## 构建与运行环境

| 项目 | 版本与配置 |
| --- | --- |
| Docker | 本地客户端 `29.1.3`，构建配置见 [Dockerfile](Dockerfile) |
| 比赛构建镜像 | Docker Hub `zhouzhouyi/os-contest:20260510` · 希冀 `docker.educg.net/cg/os-contest:20260510` |
| Rust 工具链 | [nightly-2025-01-18](rust-toolchain.toml)，包含 `rust-src` 和 `llvm-tools` |
| 双架构本地回放 | QEMU `10.0.2`，单核、1 GiB 内存，分别运行 RISC-V64 与 LoongArch64 内核 |
| 测试磁盘 | [pre-20250615](https://github.com/oscomp/testsuits-for-oskernel/releases/tag/pre-20250615) 的 `sdcard-rv.img` 和 `sdcard-la.img`，校验值见[资源清单](tests/resources.lock.json) |

### 编译

在指定比赛环境中，进入仓库根目录执行 `make all`，即可生成两套内核与辅助磁盘。

| 目标架构 | 内核 | 辅助磁盘 |
| --- | --- | --- |
| RISC-V64 | `kernel-rv` | `disk.img` |
| LoongArch64 | `kernel-la` | `disk-la.img` |

在仓库根目录执行以下 Docker 命令。构建时使用镜像内的交叉工具链和仓库中的依赖源码，在断网容器内编译，并将产物复制到当前目录。

```bash
docker build -t alphaos:20260510 .
container=$(docker create --network none alphaos:20260510)
docker start -a "$container"
for file in kernel-rv kernel-la disk.img disk-la.img; do
    docker cp "$container:/work/$file" .
done
docker rm "$container"
```

### 在 QEMU 中启动

先按[构建与运行指南](docs/02-build-and-test.md)准备运行盘、固件和 QEMU。上表中的辅助磁盘不能单独作为系统运行盘。根据目标架构选择一条命令，在配置好的本地环境中执行。

```bash
make run ARCH=riscv64
make run ARCH=loongarch64
```

退出 QEMU 时，先按 `Ctrl+A`，再按 `X`。

## 版本说明

技术文档以 Wave140（`5be8ff8`）为实验基准，文中的 2796.38 为该版双架构本地回放估分。比赛交付以 Wave149（`cb58253`）为基础，补充了交付材料、构建环境和源码出处。最后推送至希冀的内核版本为 `4e94036e`，另包含临时文件路径修复，以及内存回收、网络和信号处理方面的改进。版本背景见[技术文档附录](docs/submission/README.md)。

## 参考作品与致谢

感谢以下团队公开源码与设计资料。下表列出各作品在 **2025 年全国大学生计算机系统能力大赛操作系统设计赛内核实现赛道** 的全国总决赛奖项。点击作品名可查看源码，点击奖项可查阅获奖记录。

| 作品 | 参赛学校 | 奖项 | 与 AlphaOS 的关系 |
| --- | --- | --- | --- |
| [Chronix](https://github.com/THRAI/chronix) | <img src="docs/assets/hit.png" height="24" alt="哈工大校徽"> 哈尔滨工业大学（深圳） | [一等奖](https://github.com/oscomp/os-competition-info/blob/main/os-kernel-winners.md) | AlphaOS 的代码基座，沿用异步宏内核框架与双架构硬件抽象层 |
| [NoAxiom](https://github.com/NoAxiom/NoAxiom-OS) | <img src="docs/assets/hdu.png" height="24" alt="杭电校徽"> 杭州电子科技大学 | [一等奖](https://is.hdu.edu.cn/2025/0826/c13510a284988/page.htm) | 参考任务调度与唤醒机制 |
| [Starry Mix](https://github.com/Starry-Mix-THU/starry-mix) | <img src="docs/assets/thu.png" height="24" alt="清华大学校徽"> 清华大学 | [一等奖](https://github.com/oscomp/os-competition-info/blob/main/os-kernel-winners.md) | 参考 Starry 与 ArceOS 的组件化内核设计 |
| [NPUcore-BLOSSOM](https://github.com/haven1010/npucore-os) | <img src="docs/assets/nwpu.png" height="24" alt="西工大校徽"> 西北工业大学 | [二等奖](https://www.nwpu.edu.cn/info/1198/111348.htm) | 同校往届作品，供双架构适配与实板实践参考 |

## 来源与许可

项目源码沿用 [GPL v3 许可文本](LICENSE)。第三方组件保留各自的版权及许可声明，版本、改动和许可核对范围见 [THIRD_PARTY.md](THIRD_PARTY.md)。AlphaOS 团队原创的技术文档及附录采用 [CC BY-SA 4.0](https://creativecommons.org/licenses/by-sa/4.0/)。

[设计与研究](docs/03-architecture-and-research.md) · [技术决策](docs/04-technical-decisions.md) · [工程进度](docs/01-progress-and-plan.md) · [比赛资料](docs/05-contest-and-submission.md)

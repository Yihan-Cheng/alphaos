# AlphaOS

2026 年全国大学生计算机系统能力大赛 · 中西部与华南区域赛 · 操作系统内核实现赛道

**西北工业大学 · AlphaOS**　参赛队员 成弈含、杨启明　指导教师 张羽

## 作品材料

- **[AlphaOS 技术文档（PDF，78 页）](docs/submission/AlphaOS技术文档.pdf)**
- **[作品演示视频（百度网盘）](https://pan.baidu.com/s/1e8j_DG_dKb99a040jEexFg?pwd=suis)**　提取码 `suis`
- **[技术文档附录](docs/submission/README.md)**　交付版本、AI 工具使用补充说明、开源来源与许可

技术文档第 1 章说明架构选型，第 2 章单列 AI 工具使用说明（PDF 第 24～27 页），第 3～9 章介绍内核实现，第 10 章给出性能实验和 VisionFive 2 实板验证。

文档的实验基准为 Wave140（`5be8ff8`），2796.38 是该版本的本地回放估分。本次归档沿用希冀 Wave149（`cb58253`）的运行逻辑，补充交付材料、构建环境和源码出处。两个版本的差异见[附录](docs/submission/README.md)。

## 内核设计与源码

AlphaOS 是基于 Chronix 的 Rust 异步宏内核，支持 RISC-V64 与 LoongArch64。两种架构共用任务调度、虚拟内存、文件系统和网络子系统。异常入口、页表和中断控制器由硬件抽象层适配。

| 设计问题 | 实现入口 |
| --- | --- |
| 任务如何等待、被唤醒与重新调度 | [执行器](os/src/executor/) · [任务管理](os/src/task/) |
| 如何管理虚拟地址空间、处理缺页和写时复制 | [内存管理](os/src/mm/) · [映射系统调用](os/src/syscall/mm.rs) |
| 文件页如何缓存与同步 | [页缓存](os/src/fs/page/) · [ext4](os/src/fs/ext4/) · [tmpfs](os/src/fs/tmpfs/) |
| 管道与本机网络如何传递数据 | [页流](os/src/utils/page_stream.rs) · [套接字与网络](os/src/net/) |
| 双架构如何启动并运行应用 | [硬件抽象层](hal/) · [设备驱动](os/src/drivers/) · [初始进程](user/src/bin/contest_init.rs) |

## 编译

从仓库根目录使用 [Dockerfile](Dockerfile) 构建。基础镜像为 `zhouzhouyi/os-contest:20260510`，对应希冀镜像 `docker.educg.net/cg/os-contest:20260510`。构建脚本使用镜像内的交叉工具链及仓库中的依赖源码。

```bash
docker build -t alphaos:20260510 .
container=$(docker create --network none alphaos:20260510)
docker start -a "$container"
for file in kernel-rv kernel-la disk.img disk-la.img; do
    docker cp "$container:/work/$file" .
done
docker rm "$container"
```

已进入指定比赛环境时，在项目根目录直接运行 `make all`。输出为 `kernel-rv`、`kernel-la` 和辅助磁盘 `disk.img`、`disk-la.img`。更多操作见 [构建与运行指南](docs/02-build-and-test.md)。

## 来源与许可

项目源码沿用 [GPL v3 许可文本](LICENSE)。第三方组件保留各自的版权及许可声明，版本、改动和许可核对范围见 [THIRD_PARTY.md](THIRD_PARTY.md)。AlphaOS 团队原创的技术文档及附录采用 [CC BY-SA 4.0](https://creativecommons.org/licenses/by-sa/4.0/)。

[设计与研究](docs/03-architecture-and-research.md) · [技术决策](docs/04-technical-decisions.md) · [工程进度](docs/01-progress-and-plan.md) · [比赛资料](docs/05-contest-and-submission.md)

# AlphaOS 技术文档附录

西北工业大学 · AlphaOS · 2026 年中西部与华南区域赛操作系统内核实现赛道

[技术文档原件](AlphaOS技术文档.pdf) · [演示视频](https://pan.baidu.com/s/1e8j_DG_dKb99a040jEexFg?pwd=suis)（提取码 `suis`） · [项目首页](../../README.md)

## 阅读与复核

PDF 共 78 页。以下页码按阅读器显示的文件页序计算，包括封面和目录。

| 页码 | 内容 |
| --- | --- |
| 9～23 | 基座选择、参考实现、双架构设计和主要改进 |
| 24～27 | AI 工具版本、分工估算、提示词与典型交互 |
| 28～68 | 进程、内存、文件系统、进程间通信、时钟、网络及架构适配 |
| 69～76 | 性能对照、单项消融方法及 VisionFive 2 实板验证 |
| 77～78 | 总结与展望 |

## 文档实验版本和本次交付版本

正文所称“最终送测版本”指实验定稿时采用的 Wave140（`5be8ff850d29d5156189b04a0c1071bb44b130d6`）。表 1-5 的 2796.38 来自该版双架构本地回放估算。实验版本、日志和消融对照均按 PDF 标注理解。

本次交付沿用希冀 Wave149（`cb5825352389d69eab43fccb46f198f64fb934fd`）的运行逻辑。相对文档基准，后续工作涉及临时文件的目录项复用、缺页与物理页分配、线程唤醒、系统调用入口及运行库适配。可在仓库根目录执行下列命令复核两版的实际差异。

```bash
git diff --stat 5be8ff8 cb58253 -- os hal user automation third_party
```

- [启动脚本](../../user/src/bin/contest_init.sh) 为部分动态解释器路径配置自带 musl。该库从仓库内的 1.2.5 源码构建。[补丁](../../third_party/musl-alphaos.patch) 涉及标准流、内存复制及四个调度接口。原盘 musl 的龙芯动态程序在对应条件下可通过 [调度兼容库](../../user/src/sched_compat.c) 调用内核。脚本还设置 glibc 内存分配参数。
- [LTP 运行脚本](../../user/src/bin/contest_ltp.sh) 按清单选择并执行程序。整组开始和结束标记只能说明脚本执行范围，不能据此推断全量用例均通过。
- [系统调用分派](../../os/src/syscall/mod.rs) 保留部分兼容占位接口。统计系统调用支持情况时，应区分入口存在与完整语义实现。
- 本次归档不发起新评测，平台成绩以希冀对应作业的实际记录为准。

## AI 工具使用说明补充

正文第 2 章记录了通过 VS Code 使用 OpenAI Codex CLI 0.154～0.180 系列的环节、典型提示词、设计分工和代码量估算。表 2-1 的核心设计人工约 70%、辅助设计人工约 20% 是按工作类别估算的设计分工。第 2.1 节另按代码量估算，Codex 起草超过一半的新增或改写代码，其中半数以上经过人工审校、修改或重构。原样沿用的上游代码及第三方依赖不计入。两类估算的统计对象不同。

开发中还使用了 Google Antigravity 辅助性能问题分析、候选代码修改与本地测试。交付时核对到的本机客户端版本为 2.34.0，未逐轮记录其历史客户端版本及所选模型。交互中提供评测结果与运行日志，围绕性能变化和卡住的执行路径提出修改、复测和保留版本的要求。没有独立可靠的该工具代码量统计，未将重复改写的代码另行累加。此次材料归档由 Codex 辅助整理入口、来源注释和构建检查，保留团队提供的 PDF 原件。

## 开源来源与许可

[源码许可](../../LICENSE) 保留 GPL v3 文本。以下区分代码基座、设计参考与直接依赖。逐文件来源和第三方许可范围见 [THIRD_PARTY.md](../../THIRD_PARTY.md)。

| 作品或组件 | 用途与来源 |
| --- | --- |
| [Chronix 413b2c0](https://github.com/THRAI/chronix/tree/413b2c0f774c3e88f426ae7a1024cabcdc1a821c) | 双架构内核代码基座，见[迁入文件清单](../baseline/imported-files.json)及相应源码文件头 |
| [StarryX 3a3971c](https://github.com/2zuqisong/StarryX/tree/3a3971c9047fbcea4ecbf75b22206e5bfbd971ec) | 进程等待、退出与文件缓存分层的架构对照 |
| [NoAxiom 77c4a15](https://github.com/NoAxiom/NoAxiom-OS/tree/77c4a15c75a7af9b31fa723b7095f3e53f9950e9) | 异步执行器与调度策略的职责划分 |
| [RocketOS 1361ad0](https://github.com/li041/RocketOS-mirror/tree/1361ad0fd865bbfaf46adeefa000e8412413288c) 和 [MangoCore 2c96919](https://github.com/Mango-Iced-Americano/MangoCore/tree/2c9691974f9cb6a7de4da46e1a37d1e64d9a98ac) | 映射范围求交、在地址空间锁外进行文件写回 |
| [lwext4_rust / lwext4](../baseline/lwext4-source-lock.json) | ext4 的 Rust 封装及 C 源码，取自 PACTHEMAN123/ext4fs 的 `6de4d23` |
| [musl 1.2.5](https://musl.libc.org/releases/musl-1.2.5.tar.gz) | 动态运行库，保留[原作者声明](../../third_party/musl-COPYRIGHT) |
| [Cargo 依赖清单](../../Cargo.lock) | 包括 smoltcp_chronix、virtio-drivers 等。离线源码包保留各组件的随包声明 |

本队原创技术文档及本附录采用 [知识共享署名－相同方式共享 4.0 国际许可协议（CC BY-SA 4.0）](https://creativecommons.org/licenses/by-sa/4.0/)。署名请使用“西北工业大学 AlphaOS 团队，成弈含、杨启明”。引用材料与第三方源码各自适用原有许可。

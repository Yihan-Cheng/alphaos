# 基线决策与指标整理交接

- 日期：2026-10-26，Asia/Shanghai；协作者 Codex；分支 main。
- 基础 HEAD：`d2f262b1610b0f77df785b8f3b8f23b562912049`。本次为未提交文档改动，未 commit/push。
- 用户已确定：Chronix 主基线、StarryX 架构参考，目标 RISC-V64/LoongArch64，优先成熟基线以节省时间。
- 新文档：[基线](../../design/baseline.md)、[系统能力](../../design/system-capabilities.md)、[关键设计指标](../../design/key-design-metrics.md)。同时更新 README、架构状态、待决议问题、CONTEXT/PLAN/STATUS。
- 外层参考结构：`references/baselines/primary/chronix`、`references/baselines/architecture/StarryX`；原 modules 路径保留相对软链接。来源与 SHA 写入 selection.json；其他作品保留模块参考。该外层整理不在 AlphaOS Git 仓库内。
- 验证：在当前 Linux 工作区运行 `make check`，退出 0，输出 `PASS: AlphaOS structure, identity, JSON and local document links`；另用 Python 校验两个固定提交、Git 干净工作树、相对软链接与参考入口链接，均通过。
- 未修改内核源码，未运行 make test；没有宣称新的功能或性能测试通过。原 Chronix 构建/启动证据属于上轮参考实验，不属于 AlphaOS。
- 下一步：将固定 Chronix 源码、归属/许可证与构建测试入口接管到开发工程，保留原骨架历史；先建立双架构功能基准，再验证页缓存/mmap 设计的收益。当前文档中关于原骨架的能力说明保留为真实实现状态。
- 指标纠正：行数不作为 OS 能力指标；syscall 必须区分完整、部分、占位，平台支持区分构建/启动/用户态/回归；设计规模指可稳定支撑的进程、FD、连接、缓存、映射与核数范围。

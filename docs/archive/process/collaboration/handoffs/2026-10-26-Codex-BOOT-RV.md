# BOOT-RV / DOC-02：RV64 用户态与说明归并

## 执行区域

Linux / WSL Bash；固定工具链、vendor 与运行资源已准备后：

```bash
cd /home/yihan/workspace/kernel-contest/ours/alphaos
make smoke ARCH=riscv64
make check
```

预期退出 0，分别输出 `PASS: user-mode smoke riscv64` 和结构检查 `PASS`。串口、命令与结果在命令打印的 `tests/results/<UTC>-smoke-riscv64/`。首次准备和查看日志统一见 [开发与验证](../../../../02-build-and-test.md)。

## 实际结果

计划 10/29，实际 2026-10-26（Asia/Shanghai），Codex / main。基础 HEAD `d2f262b1610b0f77df785b8f3b8f23b562912049`，工作树未提交。内核源码无需修复；新增真正交互的自动冒烟，更新操作入口及文档组织。

RV64 在固定 QEMU/固件和历史镜像 snapshot 下进入 BusyBox，验证 echo、pwd、ls、ext4 文件创建/读取/追加/删除、子 shell 输出与返回 7、父 shell 继续执行。每条命令独立校验实际输出和返回码，panic/超时/提前退出失败。全部通过后 QMP 请求退出，再核验锁定原盘未改变。不是以 QEMU 退出码 0 单独判 PASS。

首次尝试的 guest 检查均通过，但管道串口 Ctrl+A 不能退出 QEMU，因此整体记 FAIL 并保留原日志；修复宿主控制方式后重新完整验收通过。强制零启动时限的负面检查也正确返回 FAIL。

文档只保留一个当前操作入口和一个已知问题页，早期说明/报告归档并修复相对链接；压缩 STATUS/CONTEXT/PLAN，原始日志、快照与阶段 JSON 不改写。

状态 **PASS**；机器汇总见 [BOOT-RV 结果](../../../../baseline/boot-rv-results.json)。

| 实测检查 | 结果 / 证据 |
|---|---|
| make test | 退出 0；3 项宿主测试、两架构 release，通过；`tests/results/20261026T120948Z-boot-rv/test.log` |
| make smoke ARCH=riscv64 | 退出 0；9 项检查全部通过；`tests/results/20261026T122242.684049Z-smoke-riscv64/` |
| make check / git diff --check | 退出 0；文档链接、结构、路径与差异检查通过；本次证据目录 check-final.log / diff-check.log |
| make check-runtime | 退出 0；原盘、固件、QEMU 哈希仍一致；runtime-after.log |
| 零启动时限负面检查 | 预期退出 1、TimeoutError，无命令被判为通过；`tests/results/20261026T122308.224247Z-smoke-riscv64/` |
| 首次宿主退出方式失败 | 全部 guest 检查通过后 Ctrl+A 退出失败，整体 FAIL；`tests/results/20261026T121326.850136Z-smoke-riscv64/` |

环境为 nightly-2025-01-18 / QEMU 8.2.2、单核、1 GiB、固定 OpenSBI 和历史镜像。实际 QEMU 参数、内核/运行锁/runner/source 哈希、逐步指令均在验收目录 result.json 与 commands.json 中。文件工作流发生在 ext4 /home；原盘 snapshot 隔离，验收后重新核验原盘不变。BusyBox 与 initproc 是镜像中已有程序，本轮未重建用户程序或完整 C 供应链。

文档整理：README 28 行，只导航和给常用命令；当前手册 93 行，已知问题 16 行；STATUS/CONTEXT/PLAN 共 63 行。四份旧操作说明和早期骨架报告移入 docs/archive/，所有本地 Markdown 链接检查通过；旧阶段 JSON、原始日志和快照保留。过时的参赛/设计能力描述已更新，原骨架设计页明确标为历史。

LA64、双架构各 3 次、正式测例、SMP/实板和性能仍未验收，下一任务 BOOT-LA。

本轮未提交/推送。开工快照与最终工作树、diff、状态和 SHA-256 清单保存在 `tests/results/20261026T120948Z-boot-rv/`。这些证据被 Git 忽略，跨端须另传；文档重排没有改写原始输出。

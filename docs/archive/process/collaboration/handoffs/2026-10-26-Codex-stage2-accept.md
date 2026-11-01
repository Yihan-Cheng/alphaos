# BOOT-LA / BOOT-ACCEPT / BUFFER-01：阶段 2 验收

## 执行区域

Linux / WSL Bash；固定工具链、vendor、e2fsprogs/debugfs 和运行资源已准备后：

```bash
cd /home/yihan/workspace/kernel-contest/ours/alphaos
make accept-boot
make check
```

预期均退出 0，出现 `PASS: dual-architecture boot acceptance (3/3 each)` 和结构检查 PASS。首次制盘和日志位置统一见 [开发与验证](../../../../02-build-and-test.md)，未闭合项见 [已知问题与排期](../../docs/known-issues.md)。

## 实际执行

按用户要求在 2026-10-26（Asia/Shanghai）提前完成 10/31、11/01 及其 10/30 前置任务，Codex / main；基础 HEAD `d2f262b1610b0f77df785b8f3b8f23b562912049`，本轮未提交。

- LA 初次无串口输出，QMP 显示入口落在 RAM 外；将 LA 链接基址改为 `0x9000000090000000`，HAL 物理入口改为 `0x90000000`。随后真实运行暴露历史盘缺 LA initproc，panic 被自动检测并保留。
- 从 user/ 源码构建两架构 initproc，固定 debugfs 时间/UTC 制作派生盘，读回每个 ELF 核验。父镜像不改写，派生盘哈希 `628644e96e56ca1e35e4e5d67c1f4e68d2af5adf2e133193b1cb215117158203`；两次生成一致。
- 新增 make accept-boot：先 make test，再从零为每架构连续启动 3 次；验证输出/返回码、QMP 退出、原盘未变和输入版本一致，单次失败即整体 FAIL。
- BUFFER-01 复核完成：LA 加载和镜像启动程序问题已闭环；完整 C 供应链等仍失败/未确认项带证据和负责人、目标日期重排，不声称所有问题已解决。

## 验收与证据

机器汇总：[stage2-results.json](../../../../baseline/stage2-results.json)。实际 QEMU 8.2.2、固定 nightly-2025-01-18、单核/1 GiB；使用锁定 OpenSBI、派生镜像及预编译 lwext4。

| 检查 | 实际结果 / 证据 |
|---|---|
| 最终 make accept-boot | 退出 0；`tests/results/20261026T130553.475629Z-boot-accept/`，RV 3/3、LA 3/3；build.log 含 make test 的 3 项宿主测试和双架构构建 |
| 每次用户态工作流 | 9 项全部通过，source/kernel/运行锁一致，QMP 受控退出、原盘不变；六个串口及 commands/result 路径列在汇总中 |
| 修复后干净重建 | 退出 0；`tests/results/20261026T130128.758050Z-clean/`；空 Cargo 缓存/target，121 个包 manifest 均在导出源码内 |
| 异目录派生盘复现 | 退出 0；`tests/results/20261026T122943Z-stage2-accept/relocated-image.json`；无 .git、旧 vendor/target 或 Cargo 依赖缓存，新目录重建的盘与锁定哈希完全相同 |
| C 库源码重建复核 | make check-native 退出 2，GAP；`tests/results/20261026T130038.064004Z-native/`，两架构缺完整 musl 工具链，已排入 11/02 |
| 资源/结构/语法检查 | make check-runtime、make check、git diff --check、Python/Bash 语法检查均退出 0，命令日志在本次证据目录 |

实际步骤覆盖 BusyBox、echo/pwd/ls、ext4 /home 文件写读/追加/删除、子 shell 输出和状态 7、父 shell 继续执行。六次为本轮新运行，不拼接旧 PASS；构建/runner 输入在整组执行前后未改变。入口 ELF 机器号和虚拟地址也在构建记录中校验，避免重新落入 RAM 空洞。

初始失败保留：原地址无输出的超时、QMP 寄存器/内存图、缺 LA initproc 的实际 panic，均见 `tests/results/20261026T122943Z-stage2-accept/` 及对应单次日志。原始失败没有改成 PASS。

## 11/01 复核结论与下一阶段

BOOT-LA 和 BOOT-ACCEPT 门槛通过，阶段 2 的本地单核最小工作流完成。BUFFER-01 的排查与验收补齐完成；未闭合项并未“清零”，已在已知问题页写明证据、影响、负责人和内部目标日期：11/02 工具链/镜像/兼容矩阵跟进，11/03 许可和容器复核；注册与正式平台、B 独立克隆按外部条件继续跟踪。

这不是正式成绩、完整 syscall、压力、持久化、SMP 或实板验收。原父盘权威 URL 未知，跨端仍需另传资源；当前修改未提交，不能声称队友已拉取。

证据目录 `tests/results/20261026T122943Z-stage2-accept/` 含开工与最终工作树快照、最终 diff/状态、LA 相对上游的最小补丁和 SHA-256 清单；按约定被 Git 忽略，跨端需另传核验。

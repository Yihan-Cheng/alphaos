# 阶段 1 缺口与阶段 2 入口

## 执行区域

终端：本机 Linux / WSL Bash；前置条件：固定 Rust 工具链、已准备 vendor；运行资源检查另需导入历史镜像和匹配的 QEMU。

```bash
cd /home/yihan/workspace/kernel-contest/ours/alphaos
make check-native
make check-runtime
```

当前预期：第一条输出 `GAP: lwext4 native source rebuild`、退出 2；第二条输出 `PASS: runtime image, firmware and both QEMU binaries match lock`、退出 0。前者不是成功重建。具体准备和重跑方法见 [TAKE-03 说明](reproducibility.md)。日志分别在 `tests/results/<UTC>-native/`；资源锁在 `tests/runtime.lock.json`。

更新 2026-10-26：阶段 1 的源码迁入、固定 Rust 依赖及使用锁定静态库的干净双架构构建已验证；如下缺口保留，不将阶段 2 或完整供应链从源码重建视为完成。

| ID | 实际发现 / 证据 | 影响与下一动作 |
|---|---|---|
| NATIVE-01 | 删除副本所有 `.a` 后，RV/LA CMake 均因默认 PATH 找不到对应 musl cc/c++ 而失败 | 当前构建使用上游预编译库；后续配置可独立获取、带哈希的双架构 musl 工具链并重跑 check-native，再验证库链接与运行。外层存在 RV 工具，但未纳入独立工程，不能据此认定供应链闭环 |
| IMAGE-01 | 历史镜像已按完整内容哈希锁定且含双架构目录，权威上游 URL/版本尚未知 | 本地兼容验证可使用；跨端需另传相同文件，不能一键从 URL 获取；注册后替换/另锁区域赛资源，不冒充正式成绩 |
| FETCH-01 | 无缓存下载遇到 HTTPS EOF；离线固定 archive 重建通过 | 下载错误日志保留；网络恢复后可重跑 make verify-clean，离线用户先准备并核验 archive |
| BOOT-RV/LA | 本轮只做暂停 CPU 的 QEMU 资源加载预检查 | 按 10/29、10/30 分别执行 BusyBox 命令、文件读写和子 shell；不能凭预检查、编译或上游日志宣称通过 |
| LICENSE-01 | lwext4_rust GPL-2.0 字段与 Chronix 根 GPL v3 文本的核对项仍在 | 保留所有原始声明，分发前核对具体许可版本；本轮不重新解释或改写原文 |
| ENV-01 | Rustup 工具链、QEMU 二进制与固件固定；未验证 Docker 镜像构建，未锁整个宿主动态库 | 当前是本机可复现配方，不是正式评测环境或完整 bit-for-bit 重现；后续独立克隆/容器验收 |

TAKE-03 的验收范围是执行干净重建、固定本地资源与参数并报告真实失败及缺口；NATIVE-01 是未解决项，不以检查已执行来改成 PASS。阶段 2 目标与日程保持原验收标准。

# 基线补强交接

Codex / main；实际完成 2026-10-27（Asia/Shanghai）。基础 HEAD d2f262b1610b0f77df785b8f3b8f23b562912049；保留原工作树改动，未提交/推送。

## 执行区域

Linux / WSL Bash，已准备固定 Rust、vendor、musl 工具链和锁定镜像：

```bash
cd /home/yihan/workspace/kernel-contest/ours/alphaos
make check-native
python3 automation/verify_clean.py --archive .cache/chronix-vendor.tar.xz
make validate-runtime MODE=all
make accept-boot
make check
make official-check
make license-check
```

前两项、基础启动验收和结构检查成功预期退出 0；扩展全套有失败应报告 PARTIAL（make 退出 2）；正式配置和许可检查目前预期退出 2。每次证据在 tests/results 的对应 README/result.json，汇总见 docs/baseline/closeout-results.json。

## 本次结果

- lwext4 改为 source-only 本地覆盖；固定 musl GCC 来源/哈希，生成 C 静态库，清空库后双架构重建和异目录空依赖缓存构建通过。
- ABI/有限压力双架构通过；独立盘两次全新 QEMU 写入+fsync/读回 8197 字节通过。修复 fsync/fdatasync 无效 FD 假成功及实际 flush 路径。
- 修复离线 CPU 队列选择、初始化竞态和串口同步；修复 runner 在状态行未收齐时误判。最终双核 RV 3/3、LA 2/3，一次串口交互超时仍未解决，完整扩展汇总 PARTIAL。
- 正式配置用户暂无、后补；仅实现模板和准备检查，正式评测/实板 NOT_RUN。
- 许可完成清单与固定文件头核对，Rust wrapper 后续版本授权和 musl 片段归属仍需确认，NEEDS_REVIEW；未联系作者或重授权。
- project.json Rust/双架构字段修正并增加一致性检查。历史失败证据及阶段结果不改写，当前默认单核。

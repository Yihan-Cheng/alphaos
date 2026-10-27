# 许可核对

## 执行区域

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

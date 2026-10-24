# AlphaOS 协作约定

1. 开始前按顺序读取 README.md、collaboration/STATUS.md、collaboration/CONTEXT.md、collaboration/PLAN.md；查看当前分支、HEAD 和未提交改动。需要比赛资料时再读 docs/contest.md，不要求加载整个参考仓库。
2. 作品名 AlphaOS，仓库/Cargo 包名 alphaos；参加 OS 内核实现赛道。config/project.json 是身份字段的来源。
3. 先在 STATUS.md 认领任务，注明协作者代号、分支、涉及文件和下一检查点。未认领的计划不算已开工；已认领任务需要协调后再接手。不要重置他人改动或强推共享分支。
4. 修改后运行与改动相关的检查；内核改动至少 make test。结果写明命令、环境、退出状态、证据路径和对应提交；未测试要明确写未测试。
5. 会话结束时更新 STATUS.md；稳定结论写 CONTEXT.md；交接追加到 handoffs/。通过 make handoff 可生成本机快照，但不能据此伪造已经运行的检查。聊天中的计划、模型记忆、文件夹占位不能作为完成证据。
6. 参考代码若进入项目，记录精确来源、版本、许可证、修改点，并保留所需声明；不得把参考系统作为 AlphaOS 的实现或用预制输出代替测例执行。
7. tests/external、target、镜像、个人密钥和完整聊天记录不提交。开发环境与评测环境区分；全国赛/历史测例不自动视为本区域赛正式配置。
8. 当前提交目录可独立克隆使用，不依赖父目录 ours/、shared/ 或个人绝对路径。此 Git 仓库内直接开发，不运行父工作区的一向同步来覆盖协作者变更。

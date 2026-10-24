# 初步框架交接

- 基线：新仓库 main，首次提交前没有 HEAD；初次提交主题“初步框架”。
- 作品 AlphaOS，仓库 alphaos；用户确认内核赛指南是本届区域赛发放材料，旧文件名为命名意外。
- 已准备：独立构建与 kernel-rv 产物、精简 README、参赛来源与报告、协作入口及外部测例锁定下载。
- 验证：开发目录和提交目录均执行 make check 与 make test；结构检查通过、3 项宿主单测通过、QEMU 冒烟 PASS。
- 提交目录冒烟证据：`tests/results/20261024T085143.996171Z/result.json`；完整原始日志本地保存，不随源码上传。make official 返回 NOT_RUN、退出码 2，符合尚未接入的预期。
- 外部资源：make prepare-tests 已按 SHA256 准备 runner 与 pre-2025 测例源码；它们在忽略目录 tests/external，不作为自有实现提交。
- 未验证：Docker 容器构建、独立新机器安装、正式平台测例、LoongArch、用户态和后续内核模块。
- 当前 GitHub 协作库为 Yihan-Cheng/alphaos，私有。此交接在首次推送前编写；实际是否推送成功以远端 main 的提交为准。
- 队伍仍未注册；补齐 config/project.json 的 team_id 和 submission_remote 后，核对区域赛平台评测版本。
- B 接手：先读 AGENTS 和 collaboration 四个入口，查看 Git HEAD 与工作区，再执行 `make check`、`make test` 并认领一项任务。建议从 MM-01 或 TRAP-01 的接口审阅开始。

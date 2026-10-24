# 接口约定

已实现：
- mm::align_up(address, alignment) -> Option<usize>：仅接受非零二次幂；溢出返回 None。
- arch::riscv64::console_byte(u8)：早期串口输出，不分配内存。
- arch::riscv64::shutdown(failed) -> !：SBI 关机，失败时保留 PANIC 标记。

下一步接口待设计：
- 物理页分配：所有权句柄、释放时机、耗尽错误。
- 地址空间：映射权限、用户地址检查、页表生命周期。
- 任务：上下文保存与恢复、调度状态、退出和回收。

先实现单核；中断安全与锁顺序必须在引入中断/并发前明确，不能沿用当前早期启动假设。

.section .text.entry
.globl _start
_start:
    csrw sie, zero
    la sp, stack_top
    la t0, sbss
    la t1, ebss
1:
    bgeu t0, t1, 2f
    sb zero, 0(t0)
    addi t0, t0, 1
    j 1b
2:
    call kernel_main
3:
    wfi
    j 3b

# Source: Chronix, https://github.com/THRAI/chronix @ 413b2c0f774c. See THIRD_PARTY.md.
    .section .text
    .global sigreturn_trampoline
    .align 12
sigreturn_trampoline:
    li.d $a7, 139
    syscall 0
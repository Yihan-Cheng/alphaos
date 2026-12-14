    .section .text.__wrap_memcpy,"ax",@progbits
    .p2align 2
    .globl __wrap_memcpy
    .type __wrap_memcpy,@function
__wrap_memcpy:
    # Keep a0 for the return. Only use word accesses on aligned pointers.
    or      t0, a0, a1
    andi    t0, t0, 7
    bnez    t0, .Lcopy_fallback
    andi    t4, a2, -64
    beqz    t4, .Lcopy_fallback
    mv      a3, a0
    add     t4, a1, t4
.Lcopy_block:
    ld      a4,  0(a1)
    ld      a5,  8(a1)
    ld      a6, 16(a1)
    ld      a7, 24(a1)
    ld      t0, 32(a1)
    ld      t1, 40(a1)
    ld      t2, 48(a1)
    ld      t3, 56(a1)
    sd      a4,  0(a3)
    sd      a5,  8(a3)
    sd      a6, 16(a3)
    sd      a7, 24(a3)
    sd      t0, 32(a3)
    sd      t1, 40(a3)
    sd      t2, 48(a3)
    sd      t3, 56(a3)
    addi    a1, a1, 64
    addi    a3, a3, 64
    bne     a1, t4, .Lcopy_block
    # Finish in bounds, even when the next page is unmapped.
    andi    a2, a2, 63
    beqz    a2, .Lcopy_done
    li      t0, 8
    bltu    a2, t0, .Lcopy_bytes
.Lcopy_words:
    ld      t1, 0(a1)
    sd      t1, 0(a3)
    addi    a1, a1, 8
    addi    a3, a3, 8
    addi    a2, a2, -8
    bgeu    a2, t0, .Lcopy_words
    beqz    a2, .Lcopy_done
.Lcopy_bytes:
    lbu     t1, 0(a1)
    sb      t1, 0(a3)
    addi    a1, a1, 1
    addi    a3, a3, 1
    addi    a2, a2, -1
    bnez    a2, .Lcopy_bytes
.Lcopy_done:
    ret
.Lcopy_fallback:
    tail    __real_memcpy
    .size __wrap_memcpy, .-__wrap_memcpy

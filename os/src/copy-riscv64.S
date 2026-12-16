    .section .text.__wrap_memcpy,"ax",@progbits
    .p2align 2
    .globl __wrap_memcpy
    .type __wrap_memcpy,@function
__wrap_memcpy:
    # Keep a0 for the return. Only use word accesses on aligned pointers.
    or      t0, a0, a1
    andi    t0, t0, 7
    bnez    t0, .Lcopy_fallback
    # Use four groups of eight registers per loop, then complete 64-byte groups.
    .macro copy64 off
    ld      a4,  0+\off(a1)
    ld      a5,  8+\off(a1)
    ld      a6, 16+\off(a1)
    ld      a7, 24+\off(a1)
    ld      t0, 32+\off(a1)
    ld      t1, 40+\off(a1)
    ld      t2, 48+\off(a1)
    ld      t3, 56+\off(a1)
    sd      a4,  0+\off(a3)
    sd      a5,  8+\off(a3)
    sd      a6, 16+\off(a3)
    sd      a7, 24+\off(a3)
    sd      t0, 32+\off(a3)
    sd      t1, 40+\off(a3)
    sd      t2, 48+\off(a3)
    sd      t3, 56+\off(a3)
    .endm
    andi    t4, a2, -64
    beqz    t4, .Lcopy_fallback
    mv      a3, a0
    add     t4, a1, t4
    andi    t5, a2, -256
    beqz    t5, .Lcopy_block
    add     t5, a1, t5
.Lcopy_bulk:
    copy64 0
    copy64 64
    copy64 128
    copy64 192
    addi    a1, a1, 256
    addi    a3, a3, 256
    bne     a1, t5, .Lcopy_bulk
    beq     a1, t4, .Lcopy_tail
.Lcopy_block:
    copy64 0
    .purgem copy64
    addi    a1, a1, 64
    addi    a3, a3, 64
    bne     a1, t4, .Lcopy_block
.Lcopy_tail:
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

    .section .text.__wrap_memset,"ax",@progbits
    .p2align 2
    .globl __wrap_memset
    .type __wrap_memset,@function
__wrap_memset:
    # Preserve the destination in a0. Fill aligned blocks with the low byte.
    andi    t0, a0, 7
    bnez    t0, .Lfill_fallback
    andi    t1, a2, -128
    beqz    t1, .Lfill_fallback
    mv      a3, a0
    add     t1, a0, t1
    andi    t0, a1, 255
    beqz    t0, .Lfill_block
    slli    t2, t0, 8
    or      t0, t0, t2
    slli    t2, t0, 16
    or      t0, t0, t2
    slli    t2, t0, 32
    or      t0, t0, t2
.Lfill_block:
    .irp off,0,8,16,24,32,40,48,56,64,72,80,88,96,104,112,120
    sd      t0, \off(a3)
    .endr
    addi    a3, a3, 128
    bne     a3, t1, .Lfill_block
    andi    a2, a2, 127
    beqz    a2, .Lfill_done
    li      t2, 8
    bltu    a2, t2, .Lfill_bytes
.Lfill_words:
    sd      t0, 0(a3)
    addi    a3, a3, 8
    addi    a2, a2, -8
    bgeu    a2, t2, .Lfill_words
    beqz    a2, .Lfill_done
.Lfill_bytes:
    sb      t0, 0(a3)
    addi    a3, a3, 1
    addi    a2, a2, -1
    bnez    a2, .Lfill_bytes
.Lfill_done:
    ret
.Lfill_fallback:
    tail    __real_memset
    .size __wrap_memset, .-__wrap_memset

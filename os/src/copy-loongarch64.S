    .section .text.__wrap_memcpy,"ax",@progbits
    .p2align 2
    .globl __wrap_memcpy
    .type __wrap_memcpy,@function
__wrap_memcpy:
    # Keep a0 for the return. Only use word accesses on aligned pointers.
    or      $t0, $a0, $a1
    andi    $t0, $t0, 7
    bnez    $t0, .Lcopy_fallback
    # Use four groups of eight registers per loop, then complete 64-byte groups.
    .macro copy64 off
    ld.d    $t0, $a1,  0+\off
    ld.d    $t1, $a1,  8+\off
    ld.d    $t2, $a1, 16+\off
    ld.d    $t3, $a1, 24+\off
    ld.d    $t4, $a1, 32+\off
    ld.d    $t5, $a1, 40+\off
    ld.d    $t6, $a1, 48+\off
    ld.d    $t7, $a1, 56+\off
    st.d    $t0, $a3,  0+\off
    st.d    $t1, $a3,  8+\off
    st.d    $t2, $a3, 16+\off
    st.d    $t3, $a3, 24+\off
    st.d    $t4, $a3, 32+\off
    st.d    $t5, $a3, 40+\off
    st.d    $t6, $a3, 48+\off
    st.d    $t7, $a3, 56+\off
    .endm
    move    $t8, $a2
    bstrins.d $t8, $zero, 5, 0
    beqz    $t8, .Lcopy_fallback
    move    $a3, $a0
    add.d   $t8, $a1, $t8
    move    $a4, $a2
    bstrins.d $a4, $zero, 7, 0
    beqz    $a4, .Lcopy_block
    add.d   $a4, $a1, $a4
.Lcopy_bulk:
    copy64 0
    copy64 64
    copy64 128
    copy64 192
    addi.d  $a1, $a1, 256
    addi.d  $a3, $a3, 256
    bne     $a1, $a4, .Lcopy_bulk
    beq     $a1, $t8, .Lcopy_tail
.Lcopy_block:
    copy64 0
    .purgem copy64
    addi.d  $a1, $a1, 64
    addi.d  $a3, $a3, 64
    bne     $a1, $t8, .Lcopy_block
.Lcopy_tail:
    # Finish in bounds, even when the next page is unmapped.
    andi    $a2, $a2, 63
    beqz    $a2, .Lcopy_done
    addi.d  $t0, $zero, 8
    bltu    $a2, $t0, .Lcopy_bytes
.Lcopy_words:
    ld.d    $t1, $a1, 0
    st.d    $t1, $a3, 0
    addi.d  $a1, $a1, 8
    addi.d  $a3, $a3, 8
    addi.d  $a2, $a2, -8
    bgeu    $a2, $t0, .Lcopy_words
    beqz    $a2, .Lcopy_done
.Lcopy_bytes:
    ld.bu   $t1, $a1, 0
    st.b    $t1, $a3, 0
    addi.d  $a1, $a1, 1
    addi.d  $a3, $a3, 1
    addi.d  $a2, $a2, -1
    bnez    $a2, .Lcopy_bytes
.Lcopy_done:
    jr      $ra
.Lcopy_fallback:
    b       __real_memcpy
    .size __wrap_memcpy, .-__wrap_memcpy

    .section .text.__wrap_memset,"ax",@progbits
    .p2align 2
    .globl __wrap_memset
    .type __wrap_memset,@function
__wrap_memset:
    # Preserve the destination in a0. Fill aligned blocks with the low byte.
    andi    $t0, $a0, 7
    bnez    $t0, .Lfill_fallback
    move    $t1, $a2
    bstrins.d $t1, $zero, 6, 0
    beqz    $t1, .Lfill_fallback
    move    $a3, $a0
    add.d   $t1, $a0, $t1
    andi    $t0, $a1, 255
    beqz    $t0, .Lfill_block
    li.d    $t2, 0x0101010101010101
    mul.d   $t0, $t0, $t2
.Lfill_block:
    .irp off,0,8,16,24,32,40,48,56,64,72,80,88,96,104,112,120
    st.d    $t0, $a3, \off
    .endr
    addi.d  $a3, $a3, 128
    bne     $a3, $t1, .Lfill_block
    andi    $a2, $a2, 127
    beqz    $a2, .Lfill_done
    addi.d  $t2, $zero, 8
    bltu    $a2, $t2, .Lfill_bytes
.Lfill_words:
    st.d    $t0, $a3, 0
    addi.d  $a3, $a3, 8
    addi.d  $a2, $a2, -8
    bgeu    $a2, $t2, .Lfill_words
    beqz    $a2, .Lfill_done
.Lfill_bytes:
    st.b    $t0, $a3, 0
    addi.d  $a3, $a3, 1
    addi.d  $a2, $a2, -1
    bnez    $a2, .Lfill_bytes
.Lfill_done:
    jr      $ra
.Lfill_fallback:
    b       __real_memset
    .size __wrap_memset, .-__wrap_memset

    .section .text.__wrap_memcpy,"ax",@progbits
    .p2align 2
    .globl __wrap_memcpy
    .type __wrap_memcpy,@function
__wrap_memcpy:
    # Keep a0 for the return. Only use word accesses on aligned pointers.
    or      $t0, $a0, $a1
    andi    $t0, $t0, 7
    bnez    $t0, .Lcopy_fallback
    move    $t8, $a2
    bstrins.d $t8, $zero, 5, 0
    beqz    $t8, .Lcopy_fallback
    move    $a3, $a0
    add.d   $t8, $a1, $t8
.Lcopy_block:
    ld.d    $t0, $a1,  0
    ld.d    $t1, $a1,  8
    ld.d    $t2, $a1, 16
    ld.d    $t3, $a1, 24
    ld.d    $t4, $a1, 32
    ld.d    $t5, $a1, 40
    ld.d    $t6, $a1, 48
    ld.d    $t7, $a1, 56
    st.d    $t0, $a3,  0
    st.d    $t1, $a3,  8
    st.d    $t2, $a3, 16
    st.d    $t3, $a3, 24
    st.d    $t4, $a3, 32
    st.d    $t5, $a3, 40
    st.d    $t6, $a3, 48
    st.d    $t7, $a3, 56
    addi.d  $a1, $a1, 64
    addi.d  $a3, $a3, 64
    bne     $a1, $t8, .Lcopy_block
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

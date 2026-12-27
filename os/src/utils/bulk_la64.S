# a0 = dst, a1 = src (zero for memset), a2 = positive multiple of 32.
# Kernel code is built without LASX. Encode only these vector instructions
# locally, after CPUCFG checks. No call, stack unwind or scheduling here.
.text
.balign 16
.global alpha_bulk_la64
.type alpha_bulk_la64, @function
alpha_bulk_la64:
    ori $t3, $zero, 4
    or $t4, $zero, $zero
    csrxchg $t4, $t3, 0
    csrrd $t0, 2
    ori $t1, $t0, 7
    csrwr $t1, 2
    addi.d $sp, $sp, -64
    addi.d $a3, $sp, 31
    srli.d $a3, $a3, 5
    slli.d $a3, $a3, 5
    .word 0x2cc000e0 # xvst xr0, a3, 0 (also saves f0)
    beqz $a1, .Lclear
    # Handle each 2 KiB group with a single loop branch. Offsets remain
    # in the signed 12-bit immediate range. Handle a single 1 KiB block next.
    srli.d $t2, $a2, 11
    beqz $t2, .Lcopy
    andi $a2, $a2, 2047
    ori $t5, $zero, 2048
.Llarge_copy:
    .set big_copy_off, 0
    .rept 64
    .word 0x2c8000a0 + (big_copy_off << 10)
    .word 0x2cc00080 + (big_copy_off << 10)
    .set big_copy_off, big_copy_off + 32
    .endr
    add.d $a1, $a1, $t5
    add.d $a0, $a0, $t5
    addi.d $t2, $t2, -1
    bnez $t2, .Llarge_copy
    beqz $a2, .Ldone
.Lcopy:
    andi $t2, $a2, 1024
    beqz $t2, .Lcopy_tail
    andi $a2, $a2, 1023
    .set copy_off, 0
    .rept 32
    .word 0x2c8000a0 + (copy_off << 10) # xvld xr0, a1, copy_off
    .word 0x2cc00080 + (copy_off << 10) # xvst xr0, a0, copy_off
    .set copy_off, copy_off + 32
    .endr
    addi.d $a1, $a1, 1024
    addi.d $a0, $a0, 1024
    beqz $a2, .Ldone
.Lcopy_tail:
    # Remainder is 32..992 bytes, in whole vectors. Each 32-byte
    # transfer takes eight bytes of code. Enter that suffix and use
    # signed offsets -a2 through -32 relative to the checked ends.
    add.d $a1, $a1, $a2
    add.d $a0, $a0, $a2
    srli.d $t2, $a2, 2
    la.pcrel $t1, .Lcopy_tail_done
    sub.d $t1, $t1, $t2
    jirl $zero, $t1, 0
    .set tail_off, 4096 - 992
    .rept 31
    .word 0x2c8000a0 + (tail_off << 10)
    .word 0x2cc00080 + (tail_off << 10)
    .set tail_off, tail_off + 32
    .endr
.Lcopy_tail_done:
    b .Ldone
.Lclear:
    .word 0x75270000 # xvxor.v xr0, xr0, xr0
    srli.d $t2, $a2, 11
    beqz $t2, .Lzero
    andi $a2, $a2, 2047
    ori $t5, $zero, 2048
.Llarge_zero:
    .set big_zero_off, 0
    .rept 64
    .word 0x2cc00080 + (big_zero_off << 10)
    .set big_zero_off, big_zero_off + 32
    .endr
    add.d $a0, $a0, $t5
    addi.d $t2, $t2, -1
    bnez $t2, .Llarge_zero
    beqz $a2, .Ldone
.Lzero:
    srli.d $t2, $a2, 9
    beqz $t2, .Lzero_tail
    andi $a2, $a2, 511
.Lzero_block:
    .set zero_off, 0
    .rept 16
    .word 0x2cc00080 + (zero_off << 10) # xvst xr0, a0, zero_off
    .set zero_off, zero_off + 32
    .endr
    addi.d $a0, $a0, 512
    addi.d $t2, $t2, -1
    bnez $t2, .Lzero_block
    beqz $a2, .Ldone
.Lzero_tail:
    .word 0x2cc00080 # xvst xr0, a0, 0
    addi.d $a0, $a0, 32
    addi.d $a2, $a2, -32
    bnez $a2, .Lzero_tail
.Ldone:
    .word 0x2c8000e0 # xvld xr0, a3, 0
    addi.d $sp, $sp, 64
    csrwr $t0, 2
    csrxchg $t4, $t3, 0
    jr $ra
.size alpha_bulk_la64, .-alpha_bulk_la64

# Compiler generated memcpy. Keep the destination in a0 and use only GPRs.
# Do not assume that unaligned doublewords can be accessed.
.balign 16
.global memcpy
.type memcpy, @function
memcpy:
.Lmc_start:
    beqz $a2, .Lmc_done
    move $a3, $a0
    or $t0, $a0, $a1
    andi $t0, $t0, 7
    bnez $t0, .Lmc_misaligned
.Lmc_aligned:
    ori $t0, $zero, 256
    bltu $a2, $t0, .Lmc_words
.Lmc_blocks:
    .set mc_off, 0
    .rept 32
    ld.d $t1, $a1, mc_off
    st.d $t1, $a3, mc_off
    .set mc_off, mc_off+8
    .endr
    addi.d $a1, $a1, 256
    addi.d $a3, $a3, 256
    addi.d $a2, $a2, -256
    bgeu $a2, $t0, .Lmc_blocks
    beqz $a2, .Lmc_done
.Lmc_words:
    .irp size,128,64,32,16,8
    andi $t0, $a2, \size
    beqz $t0, 1f
    .set mc_off, 0
    .rept (\size / 8)
    ld.d $t1, $a1, mc_off
    st.d $t1, $a3, mc_off
    .set mc_off, mc_off+8
    .endr
    addi.d $a1, $a1, \size
    addi.d $a3, $a3, \size
1:
    .endr
    andi $a2, $a2, 7
    beqz $a2, .Lmc_done
    andi $t0, $a2, 4
    beqz $t0, 1f
    ld.w $t1, $a1, 0
    st.w $t1, $a3, 0
    addi.d $a1, $a1, 4
    addi.d $a3, $a3, 4
1:
    andi $t0, $a2, 2
    beqz $t0, 1f
    ld.h $t1, $a1, 0
    st.h $t1, $a3, 0
    addi.d $a1, $a1, 2
    addi.d $a3, $a3, 2
1:
    andi $a2, $a2, 1
    beqz $a2, .Lmc_done
.Lmc_bytes:
    ld.bu $t1, $a1, 0
    st.b $t1, $a3, 0
    addi.d $a1, $a1, 1
    addi.d $a3, $a3, 1
    addi.d $a2, $a2, -1
    bnez $a2, .Lmc_bytes
.Lmc_done:
    jr $ra
.Lmc_misaligned:
    # CPUCFG.1.UAL permits ordinary unaligned RAM accesses. The
    # existing word loop never widens either end of the requested span.
    ori $t0, $zero, 1
    cpucfg $t1, $t0
    bstrpick.d $t1, $t1, 20, 20
    bnez $t1, .Lmc_aligned
    xor $t0, $a1, $a3
    andi $t0, $t0, 7
    bnez $t0, .Lmc_shift
.Lmc_peel:
    ld.bu $t1, $a1, 0
    st.b $t1, $a3, 0
    addi.d $a1, $a1, 1
    addi.d $a3, $a3, 1
    addi.d $a2, $a2, -1
    beqz $a2, .Lmc_done
    andi $t0, $a3, 7
    bnez $t0, .Lmc_peel
    b .Lmc_aligned
# Different alignment. Peel 8..15 bytes so rounding the source down
# stays within the input. A 32-byte group reads at most 39 bytes, all
# within the remaining range. Nothing is read beyond either end.
.Lmc_shift:
    ori $t0, $zero, 64
    bltu $a2, $t0, .Lmc_bytes
    sub.d $t0, $zero, $a3
    andi $t0, $t0, 7
    addi.d $t0, $t0, 8
    sub.d $a2, $a2, $t0
.Lmc_begin:
    ld.bu $t1, $a1, 0
    st.b $t1, $a3, 0
    addi.d $a1, $a1, 1
    addi.d $a3, $a3, 1
    addi.d $t0, $t0, -1
    bnez $t0, .Lmc_begin
    andi $t0, $a1, 7
    sub.d $a1, $a1, $t0
    slli.d $t2, $t0, 3
    sub.d $t3, $zero, $t2
    ld.d $t1, $a1, 0
    ori $a4, $zero, 40
    ori $a5, $zero, 16
.Lmc_shift32:
    bltu $a2, $a4, .Lmc_shift8
    ld.d $t4, $a1, 8
    srl.d $t1, $t1, $t2
    sll.d $t5, $t4, $t3
    or $t1, $t1, $t5
    st.d $t1, $a3, 0
    ld.d $t1, $a1, 16
    srl.d $t4, $t4, $t2
    sll.d $t5, $t1, $t3
    or $t4, $t4, $t5
    st.d $t4, $a3, 8
    ld.d $t4, $a1, 24
    srl.d $t1, $t1, $t2
    sll.d $t5, $t4, $t3
    or $t1, $t1, $t5
    st.d $t1, $a3, 16
    ld.d $t1, $a1, 32
    srl.d $t4, $t4, $t2
    sll.d $t5, $t1, $t3
    or $t4, $t4, $t5
    st.d $t4, $a3, 24
    addi.d $a1, $a1, 32
    addi.d $a3, $a3, 32
    addi.d $a2, $a2, -32
    b .Lmc_shift32
.Lmc_shift8:
    bltu $a2, $a5, .Lmc_shift_tail
    ld.d $t4, $a1, 8
    srl.d $t1, $t1, $t2
    sll.d $t5, $t4, $t3
    or $t1, $t1, $t5
    st.d $t1, $a3, 0
    move $t1, $t4
    addi.d $a1, $a1, 8
    addi.d $a3, $a3, 8
    addi.d $a2, $a2, -8
    b .Lmc_shift8
.Lmc_shift_tail:
    add.d $a1, $a1, $t0
    b .Lmc_bytes
.size memcpy, .-memcpy

# C ABI memmove for overlapping kernel structures. The existing forward
# loop copies low addresses first. Reverse only for dst inside src above it.
.balign 16
.global memmove
.type memmove, @function
memmove:
    beq $a0, $a1, .Lmm_done
    sub.d $t0, $a0, $a1
    bgeu $t0, $a2, .Lmc_start
    add.d $a3, $a0, $a2
    add.d $a4, $a1, $a2
    andi $t0, $t0, 7
    beqz $t0, .Lmm_align
    ori $t0, $zero, 1
    cpucfg $t1, $t0
    bstrpick.d $t1, $t1, 20, 20
    bnez $t1, .Lmm_blocks
    b .Lmm_bytes
.Lmm_align:
    andi $t0, $a3, 7
    beqz $t0, .Lmm_blocks
    ld.bu $t1, $a4, -1
    st.b $t1, $a3, -1
    addi.d $a3, $a3, -1
    addi.d $a4, $a4, -1
    addi.d $a2, $a2, -1
    bnez $a2, .Lmm_align
    jr $ra
.Lmm_blocks:
    ori $t0, $zero, 64
    bltu $a2, $t0, .Lmm_tail
.Lmm_large:
    .set mm_off, -8
    .rept 8
    ld.d $t1, $a4, mm_off
    st.d $t1, $a3, mm_off
    .set mm_off, mm_off-8
    .endr
    addi.d $a3, $a3, -64
    addi.d $a4, $a4, -64
    addi.d $a2, $a2, -64
    bgeu $a2, $t0, .Lmm_large
.Lmm_tail:
    ori $t0, $zero, 8
    bltu $a2, $t0, .Lmm_partial
.Lmm_word:
    ld.d $t1, $a4, -8
    st.d $t1, $a3, -8
    addi.d $a3, $a3, -8
    addi.d $a4, $a4, -8
    addi.d $a2, $a2, -8
    bgeu $a2, $t0, .Lmm_word
.Lmm_partial:
    beqz $a2, .Lmm_done
.Lmm_bytes:
    ld.bu $t1, $a4, -1
    st.b $t1, $a3, -1
    addi.d $a3, $a3, -1
    addi.d $a4, $a4, -1
    addi.d $a2, $a2, -1
    bnez $a2, .Lmm_bytes
.Lmm_done:
    jr $ra
.size memmove, .-memmove

# C ABI memset. Use only general registers, including during early
# boot and interrupt handling. No stores outside [a0,a0+a2).
.balign 16
.global memset
.type memset, @function
memset:
    beqz $a2, .Lms_done
    move $a3, $a0
    andi $t0, $a3, 7
    bnez $t0, .Lms_peel
.Lms_aligned:
    andi $a1, $a1, 255
    beqz $a1, .Lms_blocks
    bstrins.d $a1, $a1, 15, 8
    bstrins.d $a1, $a1, 31, 16
    bstrins.d $a1, $a1, 63, 32
.Lms_blocks:
    ori $t0, $zero, 128
    bltu $a2, $t0, .Lms_words
.Lms_loop:
    .set ms_off, 0
    .rept 16
    st.d $a1, $a3, ms_off
    .set ms_off, ms_off+8
    .endr
    addi.d $a2, $a2, -128
    addi.d $a3, $a3, 128
    bgeu $a2, $t0, .Lms_loop
    beqz $a2, .Lms_done
.Lms_words:
    .irp size,64,32,16,8
    andi $t0, $a2, \size
    beqz $t0, 1f
    .set ms_off, 0
    .rept (\size / 8)
    st.d $a1, $a3, ms_off
    .set ms_off, ms_off+8
    .endr
    addi.d $a3, $a3, \size
1:
    .endr
    andi $a2, $a2, 7
    beqz $a2, .Lms_done
.Lms_peel:
    st.b $a1, $a3, 0
    addi.d $a3, $a3, 1
    addi.d $a2, $a2, -1
    beqz $a2, .Lms_done
    andi $t0, $a3, 7
    bnez $t0, .Lms_peel
    b .Lms_aligned
.Lms_done:
    jr $ra
.size memset, .-memset

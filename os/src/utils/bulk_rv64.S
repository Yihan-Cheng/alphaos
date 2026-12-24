# RV64GC only. Both ranges are aligned, checked, non-overlapping, and
# have a positive length divisible by 512. Use only caller-saved GPRs.
.text
.balign 4
.global alpha_copy_rv64
.type alpha_copy_rv64, @function
alpha_copy_rv64:
.Lrv_copy:
    .set off, 0
    .rept 8
    ld t0, off(a1)
    ld t1, off+8(a1)
    ld t2, off+16(a1)
    ld t3, off+24(a1)
    ld t4, off+32(a1)
    ld t5, off+40(a1)
    ld t6, off+48(a1)
    ld a3, off+56(a1)
    sd t0, off(a0)
    sd t1, off+8(a0)
    sd t2, off+16(a0)
    sd t3, off+24(a0)
    sd t4, off+32(a0)
    sd t5, off+40(a0)
    sd t6, off+48(a0)
    sd a3, off+56(a0)
    .set off, off+64
    .endr
    addi a0, a0, 512
    addi a1, a1, 512
    addi a2, a2, -512
    bnez a2, .Lrv_copy
    ret
.size alpha_copy_rv64, .-alpha_copy_rv64

# C ABI memcpy for compiler-generated structure copies. No FP/vector state,
# overread, or out-of-range stores. The original destination stays in a0.
.balign 4
.global memcpy
.type memcpy, @function
memcpy:
    beqz a2, .Lmc_done
    mv a3, a0
    or t0, a0, a1
    andi t0, t0, 7
    bnez t0, .Lmc_misaligned
.Lmc_aligned:
    li t0, 64
    bltu a2, t0, .Lmc_words
.Lmc_blocks:
    .set mc_off, 0
    .rept 8
    ld t1, mc_off(a1)
    sd t1, mc_off(a3)
    .set mc_off, mc_off+8
    .endr
    addi a1, a1, 64
    addi a3, a3, 64
    addi a2, a2, -64
    bgeu a2, t0, .Lmc_blocks
.Lmc_words:
    # A 32/16/8 byte tail accounts for many small struct copies.
    .irp size,32,16,8
    andi t0, a2, \size
    beqz t0, 1f
    .set mc_off, 0
    .rept (\size / 8)
    ld t1, mc_off(a1)
    sd t1, mc_off(a3)
    .set mc_off, mc_off+8
    .endr
    addi a1, a1, \size
    addi a3, a3, \size
1:
    .endr
    andi a2, a2, 7
    beqz a2, .Lmc_done
.Lmc_bytes:
    lbu t1, 0(a1)
    sb t1, 0(a3)
    addi a1, a1, 1
    addi a3, a3, 1
    addi a2, a2, -1
    bnez a2, .Lmc_bytes
.Lmc_done:
    ret
.Lmc_misaligned:
    xor t0, a1, a3
    andi t0, t0, 7
    bnez t0, .Lmc_bytes
.Lmc_peel:
    lbu t1, 0(a1)
    sb t1, 0(a3)
    addi a1, a1, 1
    addi a3, a3, 1
    addi a2, a2, -1
    beqz a2, .Lmc_done
    andi t0, a3, 7
    bnez t0, .Lmc_peel
    j .Lmc_aligned
.size memcpy, .-memcpy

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

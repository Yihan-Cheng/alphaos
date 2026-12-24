# a0 = dst, a1 = src (zero for memset), a2 = positive multiple of 512.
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
    # in the signed 12-bit immediate range. Keep the original 512 B tail.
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
    .set copy_off, 0
    .rept 16
    .word 0x2c8000a0 + (copy_off << 10) # xvld xr0, a1, copy_off
    .word 0x2cc00080 + (copy_off << 10) # xvst xr0, a0, copy_off
    .set copy_off, copy_off + 32
    .endr
    addi.d $a1, $a1, 512
    addi.d $a0, $a0, 512
    addi.d $a2, $a2, -512
    bnez $a2, .Lcopy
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
    .set zero_off, 0
    .rept 16
    .word 0x2cc00080 + (zero_off << 10) # xvst xr0, a0, zero_off
    .set zero_off, zero_off + 32
    .endr
    addi.d $a0, $a0, 512
    addi.d $a2, $a2, -512
    bnez $a2, .Lzero
.Ldone:
    .word 0x2c8000e0 # xvld xr0, a3, 0
    addi.d $sp, $sp, 64
    csrwr $t0, 2
    csrxchg $t4, $t3, 0
    jr $ra
.size alpha_bulk_la64, .-alpha_bulk_la64

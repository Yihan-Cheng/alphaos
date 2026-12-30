# Checked non-overlapping RAM ranges, both aligned or Zicclsm present.
# Length is a positive multiple of 8. Use only caller-saved GPRs.
.text
.balign 4
.global alpha_copy_rv64
.type alpha_copy_rv64, @function
alpha_copy_rv64:
    # Keep the hot path for exact KiB multiples short. Also copy
    # residual whole words here when ordinary unaligned RAM is supported.
    li a4, 1024
    bltu a2, a4, .Lrv_tail
.Lrv_copy:
    .set off, 0
    .rept 16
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
    addi a0, a0, 1024
    addi a1, a1, 1024
    addi a2, a2, -1024
    bgeu a2, a4, .Lrv_copy
    beqz a2, .Lrv_done
.Lrv_tail:
    # a2 is now 8..1016, in whole words. Each ld/sd pair is exactly
    # eight code bytes. Enter the suffix matching a2 and address its
    # words relative to the two ends, from -a2 up to -8 inclusive.
    add a1, a1, a2
    add a0, a0, a2
    lla t0, .Lrv_done
    sub t0, t0, a2
    jr t0
    .option push
    .option norvc
    .set tail_off, -1016
    .rept 127
    ld t1, tail_off(a1)
    sd t1, tail_off(a0)
    .set tail_off, tail_off+8
    .endr
    .option pop
.Lrv_done:
    ret
.size alpha_copy_rv64, .-alpha_copy_rv64

# Private RAM capability, zero even before BSS is initialized.
.pushsection .data
.global alpha_ram_ual
.hidden alpha_ram_ual
.type alpha_ram_ual, @object
alpha_ram_ual:
    .byte 0
.size alpha_ram_ual, .-alpha_ram_ual
.popsection

# C ABI memcpy for compiler-generated structure copies. No FP/vector state,
# overread, or out-of-range stores. The original destination stays in a0.
.balign 4
.global memcpy
.type memcpy, @function
memcpy:
.Lmc_start:
    beqz a2, .Lmc_done
    mv a3, a0
    or t0, a0, a1
    andi t0, t0, 7
    bnez t0, .Lmc_misaligned
.Lmc_aligned:
    li t0, 256
    bltu a2, t0, .Lmc_words
.Lmc_blocks:
    .set mc_off, 0
    .rept 32
    ld t1, mc_off(a1)
    sd t1, mc_off(a3)
    .set mc_off, mc_off+8
    .endr
    addi a1, a1, 256
    addi a3, a3, 256
    addi a2, a2, -256
    bgeu a2, t0, .Lmc_blocks
    beqz a2, .Lmc_done
.Lmc_words:
    # A 32/16/8 byte tail accounts for many small struct copies.
    .irp size,128,64,32,16,8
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
    # Word loop only entered on aligned or UAL-capable RAM.
    andi t0, a2, 4
    beqz t0, 1f
    lw t1, 0(a1)
    sw t1, 0(a3)
    addi a1, a1, 4
    addi a3, a3, 4
1:
    andi t0, a2, 2
    beqz t0, 1f
    lh t1, 0(a1)
    sh t1, 0(a3)
    addi a1, a1, 2
    addi a3, a3, 2
1:
    andi a2, a2, 1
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
    # The UP device-tree probe enables native unaligned RAM operations.
    # Boot, SMP and other CPUs keep the alignment-safe fallback.
    lla t0, alpha_ram_ual
    lbu t0, 0(t0)
    bnez t0, .Lmc_aligned
    xor t0, a1, a3
    andi t0, t0, 7
    bnez t0, .Lmc_shift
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
# Different alignment. Peel 8..15 bytes so rounding the source down
# stays within the input. A 32-byte group reads at most 39 bytes, all
# within the remaining range. Nothing is read beyond either end.
.Lmc_shift:
    li t0, 64
    bltu a2, t0, .Lmc_bytes
    sub t0, zero, a3
    andi t0, t0, 7
    addi t0, t0, 8
    sub a2, a2, t0
.Lmc_begin:
    lbu t1, 0(a1)
    sb t1, 0(a3)
    addi a1, a1, 1
    addi a3, a3, 1
    addi t0, t0, -1
    bnez t0, .Lmc_begin
    andi t0, a1, 7
    sub a1, a1, t0
    slli t2, t0, 3
    sub t3, zero, t2
    ld t1, 0(a1)
    li a4, 40
    li a5, 16
.Lmc_shift32:
    bltu a2, a4, .Lmc_shift8
    ld t4, 8(a1)
    srl t1, t1, t2
    sll t5, t4, t3
    or t1, t1, t5
    sd t1, 0(a3)
    ld t1, 16(a1)
    srl t4, t4, t2
    sll t5, t1, t3
    or t4, t4, t5
    sd t4, 8(a3)
    ld t4, 24(a1)
    srl t1, t1, t2
    sll t5, t4, t3
    or t1, t1, t5
    sd t1, 16(a3)
    ld t1, 32(a1)
    srl t4, t4, t2
    sll t5, t1, t3
    or t4, t4, t5
    sd t4, 24(a3)
    addi a1, a1, 32
    addi a3, a3, 32
    addi a2, a2, -32
    j .Lmc_shift32
.Lmc_shift8:
    bltu a2, a5, .Lmc_shift_tail
    ld t4, 8(a1)
    srl t1, t1, t2
    sll t5, t4, t3
    or t1, t1, t5
    sd t1, 0(a3)
    mv t1, t4
    addi a1, a1, 8
    addi a3, a3, 8
    addi a2, a2, -8
    j .Lmc_shift8
.Lmc_shift_tail:
    add a1, a1, t0
    j .Lmc_bytes
.size memcpy, .-memcpy

# C ABI memmove for overlapping kernel structures. The existing forward
# loop copies low addresses first. Reverse only for dst inside src above it.
.balign 4
.global memmove
.type memmove, @function
memmove:
    beq a0, a1, .Lmm_done
    sub t0, a0, a1
    bgeu t0, a2, .Lmc_start
    add a3, a0, a2
    add a4, a1, a2
    andi t0, t0, 7
    beqz t0, .Lmm_align
    lla t0, alpha_ram_ual
    lbu t0, 0(t0)
    bnez t0, .Lmm_blocks
    j .Lmm_bytes
.Lmm_align:
    andi t0, a3, 7
    beqz t0, .Lmm_blocks
    lbu t1, -1(a4)
    sb t1, -1(a3)
    addi a3, a3, -1
    addi a4, a4, -1
    addi a2, a2, -1
    bnez a2, .Lmm_align
    ret
.Lmm_blocks:
    li t0, 64
    bltu a2, t0, .Lmm_tail
.Lmm_large:
    .set mm_off, -8
    .rept 8
    ld t1, mm_off(a4)
    sd t1, mm_off(a3)
    .set mm_off, mm_off-8
    .endr
    addi a3, a3, -64
    addi a4, a4, -64
    addi a2, a2, -64
    bgeu a2, t0, .Lmm_large
.Lmm_tail:
    li t0, 8
    bltu a2, t0, .Lmm_partial
.Lmm_word:
    ld t1, -8(a4)
    sd t1, -8(a3)
    addi a3, a3, -8
    addi a4, a4, -8
    addi a2, a2, -8
    bgeu a2, t0, .Lmm_word
.Lmm_partial:
    beqz a2, .Lmm_done
.Lmm_bytes:
    lbu t1, -1(a4)
    sb t1, -1(a3)
    addi a3, a3, -1
    addi a4, a4, -1
    addi a2, a2, -1
    bnez a2, .Lmm_bytes
.Lmm_done:
    ret
.size memmove, .-memmove

# C ABI memset. Keep the original pointer in a0. Only aligned words
# use wide stores, including on CPUs without misaligned access support.
.balign 4
.global memset
.type memset, @function
memset:
    beqz a2, .Lms_done
    mv a3, a0
    andi t0, a3, 7
    bnez t0, .Lms_peel
.Lms_aligned:
    andi a1, a1, 255
    beqz a1, .Lms_blocks
    slli t0, a1, 8
    or a1, a1, t0
    slli t0, a1, 16
    or a1, a1, t0
    slli t0, a1, 32
    or a1, a1, t0
.Lms_blocks:
    li t0, 128
    bltu a2, t0, .Lms_words
.Lms_loop:
    .set ms_off, 0
    .rept 16
    sd a1, ms_off(a3)
    .set ms_off, ms_off+8
    .endr
    addi a2, a2, -128
    addi a3, a3, 128
    bgeu a2, t0, .Lms_loop
    beqz a2, .Lms_done
.Lms_words:
    .irp size,64,32,16,8
    andi t0, a2, \size
    beqz t0, 1f
    .set ms_off, 0
    .rept (\size / 8)
    sd a1, ms_off(a3)
    .set ms_off, ms_off+8
    .endr
    addi a3, a3, \size
1:
    .endr
    andi a2, a2, 7
    beqz a2, .Lms_done
.Lms_peel:
    sb a1, 0(a3)
    addi a3, a3, 1
    addi a2, a2, -1
    beqz a2, .Lms_done
    andi t0, a3, 7
    bnez t0, .Lms_peel
    j .Lms_aligned
.Lms_done:
    ret
.size memset, .-memset

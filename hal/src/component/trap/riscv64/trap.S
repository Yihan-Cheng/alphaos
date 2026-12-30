# Source: Chronix, https://github.com/THRAI/chronix @ 413b2c0f774c. See THIRD_PARTY.md.
.altmacro
.macro SAVE_GP n
    sd x\n, \n*8(sp)
.endm
.macro LOAD_GP n
    ld x\n, \n*8(sp)
.endm
    .section .text
    # Armed for one uninterrupted single-core user slice, only after a
    # synchronous identity syscall. An IRQ, fault or different syscall
    # immediately takes the full vector. The saved a0/a7 pair belongs
    # to this task and can only be written by the kernel.
    .globl __trap_repeat_identity
    .balign 4
__trap_repeat_identity:
    csrrw sp, sscratch, sp
    sd t0, 5*8(sp)
    sd t1, 6*8(sp)
    csrr t0, scause
    li t1, 8
    bne t0, t1, .Lidentity_miss
    ld t0, 17*8(sp)
    bne t0, a7, .Lidentity_miss
    ld a0, 10*8(sp)
    csrr t0, sepc
    addi t0, t0, 4
    csrw sepc, t0
    ld t0, 5*8(sp)
    ld t1, 6*8(sp)
    csrrw sp, sscratch, sp
    sret
.Lidentity_miss:
    ld t0, 5*8(sp)
    ld t1, 6*8(sp)
    csrrw sp, sscratch, sp
    j __trap_from_user

    # The full handler has checked every argument and installed the same
    # task's direct-map addresses. No change of mm, fd table, CPU owner
    # or signal table can intervene without leaving this vector first.
    .globl __trap_repeat_checked
    .balign 4
__trap_repeat_checked:
    csrrw sp, sscratch, sp
    sd t0, 5*8(sp)
    sd t1, 6*8(sp)
    csrr t0, scause
    li t1, 8
    bne t0, t1, .Lidentity_miss
    ld t0, 17*8(sp)
    bne t0, a7, .Lidentity_miss
    addi t1, sp, {recipe}
    ld t0, 0(t1)
    bne a0, t0, .Lidentity_miss
    ld t0, 11*8(sp)
    bne a1, t0, .Lidentity_miss
    ld t0, 8(t1)
    addi t0, t0, -{direct}
    beqz t0, .Lcopy_attr
    ld t0, 12*8(sp)
    bne a2, t0, .Lidentity_miss
    ld t0, 8(t1)
    addi t0, t0, -{discard}
    beqz t0, .Lchecked_done
    addi t0, t0, {discard}-{zero_fill}
    bnez t0, .Lchecked_record
    # Zero-fill one scalar, retaining the shared open-file position.
    ld t0, 16(t1)
    sb zero, 0(t0)
    ld t1, 24(t1)
    ld t0, 0(t1)
    addi t0, t0, 1
    sd t0, 0(t1)
    j .Lchecked_done
.Lchecked_record:
    ld t0, 13*8(sp)
    bne a3, t0, .Lidentity_miss
    ld t0, 8(t1)
    addi t0, t0, -{attr}
    beqz t0, .Lattr_name
    addi t0, t0, {attr}-{extended}
    beqz t0, .Lextended_attr
    addi t0, t0, {extended}-{ready_set}
    beqz t0, .Lchecked_select
    j .Lchecked_action
.Lextended_attr:
    ld t0, 14*8(sp)
    bne a4, t0, .Lidentity_miss
    ld t0, 24(t1)
    lbu t0, 0(t0)
    bnez t0, .Lidentity_miss
    ld t0, 16(t1)
    .set rep_off, 128
    .rept 16
        sd zero, rep_off(t0)
        .set rep_off, rep_off+8
    .endr
    j .Lcopy_attr
.Lattr_name:
    ld t0, 24(t1)
    lbu t0, 0(t0)
    bnez t0, .Lidentity_miss
.Lcopy_attr:
    ld t0, 16(t1)
    .set rep_off, 0
    .rept 16
        ld t1, {recipe}+32+rep_off(sp)
        sd t1, rep_off(t0)
        .set rep_off, rep_off+8
    .endr
    j .Lchecked_done
.Lchecked_action:
    ld t0, 8(t1)
    addi t0, t0, -{action}
    bnez t0, .Lidentity_miss
    sd t2, 7*8(sp)
    ld t0, 24(t1)
    .set rep_off, 0
    .rept 3
        ld t2, rep_off(t0)
        ld t1, {recipe}+32+rep_off(sp)
        bne t2, t1, .Laction_miss
        .set rep_off, rep_off+8
    .endr
    ld t1, {recipe}+64(sp)
    beqz t1, .Laction_copy
    ld t2, 24(t0)
    ld t1, {recipe}+56(sp)
    bne t2, t1, .Laction_miss
    ld t0, {recipe}+16(sp)
    sd t1, 24(t0)
.Laction_copy:
    ld t0, {recipe}+16(sp)
    .set rep_off, 0
    .rept 3
        ld t1, {recipe}+32+rep_off(sp)
        sd t1, rep_off(t0)
        .set rep_off, rep_off+8
    .endr
    ld t2, 7*8(sp)
.Lchecked_done:
    ld a0, 10*8(sp)
    csrr t0, sepc
    addi t0, t0, 4
    csrw sepc, t0
    ld t0, 5*8(sp)
    ld t1, 6*8(sp)
    csrrw sp, sscratch, sp
    sret
.Laction_miss:
    ld t2, 7*8(sp)
    j .Lidentity_miss


    # Nonempty pselect over an unchanged, fully ready descriptor set.
    # The caller has checked a0..a3. Check timeout and optional mask
    # addresses and reread their contents before inspecting the set.
    # The ordinary path clears unused high bits of the last word.
    # Do this only after all comparisons have succeeded.
.Lchecked_select:
    ld t0, 14*8(sp)
    bne a4, t0, .Lidentity_miss
    ld t0, 15*8(sp)
    bne a5, t0, .Lidentity_miss
    ld t0, 24(t1)
    ld t1, 0(t0)
    bnez t1, .Lidentity_miss
    ld t0, 8(t0)
    bnez t0, .Lidentity_miss
    ld t0, {recipe}+64(sp)
    beqz t0, .Lselect_bits
    ld t0, 0(t0)
    bnez t0, .Lidentity_miss
.Lselect_bits:
    sd t2, 7*8(sp)
    ld t2, {recipe}+72(sp)
    ld t0, {recipe}+16(sp)
    ld t0, 0(t0)
    ld t1, {recipe}+32(sp)
    bne t0, t1, .Laction_miss
    addi t2, t2, -1
    beqz t2, .Lselect_last
    ld t0, {recipe}+16(sp)
    ld t0, 8(t0)
    ld t1, {recipe}+40(sp)
    bne t0, t1, .Laction_miss
    addi t2, t2, -1
    beqz t2, .Lselect_last
    ld t0, {recipe}+16(sp)
    ld t0, 16(t0)
    ld t1, {recipe}+48(sp)
    bne t0, t1, .Laction_miss
.Lselect_last:
    ld t0, {recipe}+88(sp)
    ld t2, 0(t0)
    ld t1, {recipe}+80(sp)
    and t2, t2, t1
    ld t1, {recipe}+96(sp)
    bne t2, t1, .Laction_miss
    sd t2, 0(t0)
    ld t2, 7*8(sp)
    j .Lchecked_done

    # Use the same user ABI for each bounded kernel callback.
    .macro RESIDENT_SAVE
    sd s0, 8*8(sp)
    sd x1, 1*8(sp)
    sd x4, 4*8(sp)
    sd x7, 7*8(sp)
    sd x10, 10*8(sp)
    sd x11, 11*8(sp)
    sd x12, 12*8(sp)
    sd x13, 13*8(sp)
    sd x14, 14*8(sp)
    sd x15, 15*8(sp)
    sd x16, 16*8(sp)
    sd x17, 17*8(sp)
    sd x28, 28*8(sp)
    sd x29, 29*8(sp)
    sd x30, 30*8(sp)
    sd x31, 31*8(sp)
    mv s0, sp
    ld tp, 49*8(sp)
    ld sp, 34*8(sp)
    mv a4, a7
    # The callback runs on the kernel stack. Route a synchronous
    # exception there too, keeping user return CSRs in the outer frame.
    lla t0, __trap_from_kernel
    csrw stvec, t0
    csrr t0, sepc
    sd t0, 33*8(s0)
    csrr t0, sstatus
    sd t0, 32*8(s0)
    # The user a5 is saved above and restored on both exits.
    # Only the kernel trap-frame base supplies this pointer.
    addi a5, s0, {recipe}
    .endm
    # IRQs and faults always take the full entry. A resident operation
    # cannot sleep, fault in user pages, schedule or enable interrupts.
    # Keep the interrupted sp in the scratch CSR and the trap frame
    # pointer in a callee-saved register. The kernel continuation saved
    # in this frame by __restore is not consumed on a hit.
    .globl __trap_resident
    .balign 4
__trap_resident:
    csrrw sp, sscratch, sp
    sd t0, 5*8(sp)
    sd t1, 6*8(sp)
    csrr t0, scause
    li t1, 8
    bne t0, t1, .Lidentity_miss
    li t0, 35
    beq a7, t0, .Lresident_unlink
    li t0, 56
    beq a7, t0, .Lresident_call
    li t0, 57
    beq a7, t0, .Lclose_created
    # lseek/read/write and positional read/write
    addi t0, a7, -62
    beqz t0, .Lfile_seek
    # Only 63/64 and 67/68. Leave readv (65) to Rust.
    addi t0, a7, -63
    andi t0, t0, -5
    li t1, 2
    bltu t0, t1, .Lfile_cached
    li t0, 65
    beq a7, t0, .Lresident_call
    li t0, 66
    beq a7, t0, .Lresident_call
    # sendto/recvfrom. The callback checks all six saved arguments.
    addi t0, a7, -206
    bltu t0, t1, .Lresident_socket
    li t0, 214
    bne a7, t0, .Lidentity_miss
.Lresident_call:
    RESIDENT_SAVE
    call __alpha_resident_io
.Lresident_restore:
    ld t0, 32*8(s0)
    csrw sstatus, t0
    ld t1, 33*8(s0)
    lla t0, __trap_resident
    csrw stvec, t0
    mv sp, s0
    ld s0, 8*8(sp)
    ld x1, 1*8(sp)
    ld x4, 4*8(sp)
    ld x7, 7*8(sp)
    ld x11, 11*8(sp)
    ld x12, 12*8(sp)
    ld x13, 13*8(sp)
    ld x14, 14*8(sp)
    ld x15, 15*8(sp)
    ld x16, 16*8(sp)
    ld x17, 17*8(sp)
    ld x28, 28*8(sp)
    ld x29, 29*8(sp)
    ld x30, 30*8(sp)
    ld x31, 31*8(sp)
    bltz a0, .Lresident_miss
    addi t1, t1, 4
    csrw sepc, t1
    ld t0, 5*8(sp)
    ld t1, 6*8(sp)
    csrrw sp, sscratch, sp
    sret
.Lresident_miss:
    csrw sepc, t1
    ld a0, 10*8(sp)
    j .Lidentity_miss

.Lresident_unlink:
    RESIDENT_SAVE
    call __alpha_resident_unlink
    j .Lresident_restore

# Pass the last two syscall arguments from the saved frame. RESIDENT_SAVE
# uses their original registers for the syscall number and kernel recipe.
.Lresident_socket:
    RESIDENT_SAVE
    ld a6, 14*8(s0)
    ld a7, 15*8(s0)
    call __alpha_resident_socket
    j .Lresident_restore
    .purgem RESIDENT_SAVE

# Only the current single-owner staged fd can close without dismantling
# an installed file. Any other fd must first publish the staged one.
.Lclose_created:
    ld t0, {recipe}+8(sp)
    li t1, {tmp_open}
    bne t0, t1, .Lresident_call
    ld t0, {recipe}+{tmp_fd}(sp)
    bne a0, t0, .Lidentity_miss
    sd zero, {recipe}+8(sp)
    mv a0, zero
    j .Lfile_done

# SEEK_SET/SEEK_CUR on the same pinned description. No other syscall that can
# replace it is admitted by the FILE_IO entry. Do not cache the position.
.Lfile_seek:
    ld t0, {recipe}+8(sp)
    li t1, {file_io}
    bne t0, t1, .Lresident_call
    ld t0, {recipe}(sp)
    bne a0, t0, .Lidentity_miss
    ld t1, {recipe}+48(sp)
    mv t0, a1
    beqz a2, .Lseek_store
    addi t0, a2, -1
    bnez t0, .Lidentity_miss
    # SEEK_CUR with a non-negative current position. Negative sums
    # include all possible signed overflows. Keep original args on miss.
    ld t0, 0(t1)
    bltz t0, .Lidentity_miss
    add t0, t0, a1
.Lseek_store:
    bltz t0, .Lidentity_miss
    sd t0, 0(t1)
    mv a0, t0
.Lfile_done:
    csrr t0, sepc
    addi t0, t0, 4
    csrw sepc, t0
    ld t0, 5*8(sp)
    ld t1, 6*8(sp)
    csrrw sp, sscratch, sp
    sret

    # Only the uninterrupted UP scalar FILE_IO recipe can pin these
    # disjoint user and file frames. For writes Rust must first check
    # the mount and flags, dirty the page and publish its data and EOF
    # addresses. Page changes, aliases and holes go through Rust.
.Lfile_cached:
    ld t0, {recipe}+8(sp)
    li t1, {file_io}
    bne t0, t1, .Lresident_call
    ld t0, {recipe}+40(sp)
    addi t1, a7, -63
    andi t1, t1, 1
    bne t0, t1, .Lresident_call
    ld t0, {recipe}+72(sp)
    beqz t0, .Lresident_call
    ld t0, {recipe}(sp)
    bne t0, a0, .Lresident_call
    ld t0, {recipe}+16(sp)
    bne t0, a1, .Lresident_call
    ld t0, {recipe}+32(sp)
    bne t0, a2, .Lresident_call
    andi t0, a2, 255
    bnez t0, .Lresident_call
    beqz a2, .Lresident_call
    li t0, 67
    bltu a7, t0, .Lfile_current
    ld t0, {recipe}+64(sp)
    bnez t0, .Lresident_call         # read-only cache permits read, not pread
    mv t0, a3
    j .Lfile_position
.Lfile_current:
    ld t0, {recipe}+48(sp)
    ld t0, 0(t0)
.Lfile_position:
    add t1, t0, a2
    bltz t1, .Lresident_call         # signed offset overflow
    andi t1, a7, 1
    beqz t1, .Lfile_write
    ld t1, {recipe}+80(sp)
    sub t0, t0, t1
    ld t1, {recipe}+88(sp)
    bltu t1, a2, .Lresident_call
    sub t1, t1, a2
    bltu t1, t0, .Lresident_call
    or t1, t0, a1
    andi t1, t1, 7
    bnez t1, .Lresident_call
    ld t1, {recipe}+72(sp)
    add t0, t0, t1
    ld t1, {recipe}+24(sp)
    j .Lfile_copy
.Lfile_write:
    ld t1, {recipe}+88(sp)
    bltu t1, t0, .Lresident_call     # absolute EOF, no holes
    ld t1, {recipe}+80(sp)
    sub t0, t0, t1
    li t1, 4096
    sub t1, t1, a2                  # armed length in 1..=PAGE_SIZE
    bltu t1, t0, .Lresident_call
    or t1, t0, a1
    andi t1, t1, 7
    bnez t1, .Lresident_call
    ld t1, {recipe}+96(sp)
    add t1, t0, t1
    ld t0, {recipe}+24(sp)
.Lfile_copy:
    sd t2, 7*8(sp)
    sd t3, 28*8(sp)
    add t3, t1, a2
    # Length is a positive multiple of 256. Whole KiB spans only
    # need one pointer update and branch per four 256-byte chunks.
    andi t2, a2, 1023
    beqz t2, .Lread_kib
.Lread_run:
    .set rd_off, 0
    .rept 32
    ld t2, rd_off(t0)
    sd t2, rd_off(t1)
    .set rd_off, rd_off + 8
    .endr
    addi t0, t0, 256
    addi t1, t1, 256
    bne t1, t3, .Lread_run
    j .Lread_finish
.Lread_kib:
    .set rd_off, 0
    .rept 128
    ld t2, rd_off(t0)
    sd t2, rd_off(t1)
    .set rd_off, rd_off + 8
    .endr
    addi t0, t0, 1024
    addi t1, t1, 1024
    bne t1, t3, .Lread_kib
.Lread_finish:
    ld t2, 7*8(sp)
    ld t3, 28*8(sp)
    li t0, 67
    bgeu a7, t0, .Lfile_positioned
    ld t0, {recipe}+48(sp)
    ld t1, 0(t0)
    add t1, t1, a2
    sd t1, 0(t0)
    j .Lfile_size
.Lfile_positioned:
    add t1, a3, a2                  # leave open-file offset untouched
.Lfile_size:
    andi t0, a7, 1
    bnez t0, .Lfile_complete
    ld t0, {recipe}+88(sp)
    bgeu t0, t1, .Lfile_complete
    sd t1, {recipe}+88(sp)
    ld t0, {recipe}+104(sp)
    fence rw, w
    sd t1, 0(t0)
.Lfile_complete:
    mv a0, a2
    j .Lfile_done

    .globl __trap_from_user
    .globl __restore
    .globl __trap_from_kernel
    .globl __user_rw_exception_entry
    .globl __user_rw_trap_vector
    .align 2
__trap_from_user:
    csrrw sp, sscratch, sp
    # now sp->TrapContext, sscratch->user stack
    # save other general purpose registers
    sd x1, 1*8(sp)
    # skipp /x $ sp(x2), we will save it later
    
    # save x3~x31 (x4 is tp)
    .set n, 3
    .rept 29
        SAVE_GP %n
        .set n, n+1
    .endr
    # we can use t0/t1/t2 freely, because they have been saved in TrapContext
    csrr t0, sstatus
    csrr t1, sepc
    sd t0, 32*8(sp)
    sd t1, 33*8(sp)
    # read user stack from sscratch and save it in TrapContext
    csrr t2, sscratch
    sd t2, 2*8(sp)
    # move to kernel_sp
    # Load callee-saved registers (s0-s11)
    ld ra, 35*8(sp)
    ld s0, 36*8(sp)
    ld s1, 37*8(sp)
    ld s2, 38*8(sp)
    ld s3, 39*8(sp)
    ld s4, 40*8(sp)
    ld s5, 41*8(sp)
    ld s6, 42*8(sp)
    ld s7, 43*8(sp)
    ld s8, 44*8(sp)
    ld s9, 45*8(sp)
    ld s10, 46*8(sp)
    ld s11, 47*8(sp)
    # fp aliases s0, restored above
    ld tp, 49*8(sp)
    # set kernel_sp
    ld sp, 34*8(sp)
    # jump to trap_handler
    # a0 is still the trapped argument, also saved in the frame above.
    # It is the return value of the kernel call to __restore.
    ret 

__restore:
    # a0: *TrapContext in user space(Constant); a1: user space token
    csrw sscratch, a0
    # save kernel callee-saved regs
    sd sp, 34*8(a0)
    sd ra, 35*8(a0)
    sd s0, 36*8(a0)
    sd s1, 37*8(a0)
    sd s2, 38*8(a0)
    sd s3, 39*8(a0)
    sd s4, 40*8(a0)
    sd s5, 41*8(a0)
    sd s6, 42*8(a0)
    sd s7, 43*8(a0)
    sd s8, 44*8(a0)
    sd s9, 45*8(a0)
    sd s10, 46*8(a0)
    sd s11, 47*8(a0)
    # fp aliases s0, saved above
    sd tp, 49*8(a0)
    mv sp, a0
    # restore sstatus/sepc
    ld t0, 32*8(sp)
    ld t1, 33*8(sp)
    csrw sstatus, t0
    csrw sepc, t1
    # restore general purpose registers except x0/sp/tp
    ld x1, 1*8(sp)
    .set n, 3
    .rept 29
        LOAD_GP %n
        .set n, n+1
    .endr
    # back to user stack
    ld sp, 2*8(sp)
    sret

    # stvec reserves bits 1:0 for MODE even with compressed instructions.
    .balign 4
__trap_from_kernel:
    # need to save caller-saved regs
    sd  t0, -17*8(sp)
    sd  t1, -16*8(sp)
    csrr t0, sepc
    csrr t1, sstatus
    sd  t0, -19*8(sp)
    sd  t1, -18*8(sp)
    sd  t2, -15*8(sp)
    sd  t3, -14*8(sp)
    sd  t4, -13*8(sp)
    sd  t5, -12*8(sp)
    sd  t6, -11*8(sp)
    sd  a0, -10*8(sp)
    sd  a1, -9*8(sp)
    sd  a2, -8*8(sp)
    sd  a3, -7*8(sp)
    sd  a4, -6*8(sp)
    sd  a5, -5*8(sp)
    sd  a6, -4*8(sp)
    sd  a7, -3*8(sp)
    # save fp for backtrace
    sd  fp, -2*8(sp)
    sd  ra, -1*8(sp)
    mv  fp, sp
    # sp must align to 16
    addi sp, sp, -20*8
    call kernel_trap_handler
    ld  t0,  1*8(sp)
    ld  t1,  2*8(sp)
    csrw sepc,    t0
    csrw sstatus, t1
    ld  t0,  3*8(sp)
    ld  t1,  4*8(sp)
    ld  t2,  5*8(sp)
    ld  t3,  6*8(sp)
    ld  t4,  7*8(sp)
    ld  t5,  8*8(sp)
    ld  t6,  9*8(sp)
    ld  a0, 10*8(sp)
    ld  a1, 11*8(sp)
    ld  a2, 12*8(sp)
    ld  a3, 13*8(sp)
    ld  a4, 14*8(sp)
    ld  a5, 15*8(sp)
    ld  a6, 16*8(sp)
    ld  a7, 17*8(sp)
    ld  fp, 18*8(sp)
    ld  ra, 19*8(sp)
    addi sp, sp, 20*8
    sret

__user_rw_exception_entry:
    csrr a0, sepc
    addi a0, a0, 4
    csrw sepc, a0
    mv   a0, zero
    csrr a1, scause
    sret

# When MODE=Vectored, all synchronous exceptions into supervisor mode 
# cause the pc to be set to the address in the BASE field, whereas
# interrupts cause the pc to be set to the address in the BASE field 
# plus four times the interrupt cause number.
    .align 8
__user_rw_trap_vector:
    j __user_rw_exception_entry
    .rept 16
    .align 2
    j __trap_from_kernel
    .endr
    unimp

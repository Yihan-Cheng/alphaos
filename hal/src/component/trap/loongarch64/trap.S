# Source: Chronix, https://github.com/THRAI/chronix @ 413b2c0f774c. See THIRD_PARTY.md.
.altmacro

.equ CRMD,  0x0
.equ PRMD,  0x1
.equ ESTAT, 0x5
.equ ERA,   0x6
.equ BADV,  0x7
.equ BADI,  0x8
.equ KSAVE_CTX,  0x30

.macro SAVE_GP n
    st.d $r\n, $sp, \n*8
.endm
.macro LOAD_GP n
    ld.d $r\n, $sp, \n*8
.endm
    .section .text
    # Same one-slice contract as RV64. Preserve all scratch registers
    # on both exits. Only ecode 0xb can advance ERA on the short path.
    .globl __trap_repeat_identity
    .align 12
__trap_repeat_identity:
    csrwr $sp, KSAVE_CTX
    st.d $t0, $sp, 12*8
    st.d $t1, $sp, 13*8
    csrrd $t0, ESTAT
    bstrpick.d $t0, $t0, 21, 16
    ori $t1, $zero, 11
    bne $t0, $t1, .Lidentity_miss
    ld.d $t0, $sp, 11*8
    bne $t0, $a7, .Lidentity_miss
    ld.d $a0, $sp, 4*8
    csrrd $t0, ERA
    addi.d $t0, $t0, 4
    csrwr $t0, ERA
    ld.d $t0, $sp, 12*8
    ld.d $t1, $sp, 13*8
    csrwr $sp, KSAVE_CTX
    ertn
.Lidentity_miss:
    ld.d $t0, $sp, 12*8
    ld.d $t1, $sp, 13*8
    csrwr $sp, KSAVE_CTX
    b __trap_from_user

    # The full handler has checked every argument and installed the same
    # task's direct-map addresses. No change of mm, fd table, CPU owner
    # or signal table can intervene without leaving this vector first.
    .globl __trap_repeat_checked
    .align 12
__trap_repeat_checked:
    csrwr $sp, KSAVE_CTX
    st.d $t0, $sp, 12*8
    st.d $t1, $sp, 13*8
    csrrd $t0, ESTAT
    bstrpick.d $t0, $t0, 21, 16
    ori $t1, $zero, 11
    bne $t0, $t1, .Lidentity_miss
    ld.d $t0, $sp, 11*8
    bne $t0, $a7, .Lidentity_miss
    addi.d $t1, $sp, {recipe}
    ld.d $t0, $t1, 0
    bne $a0, $t0, .Lidentity_miss
    ld.d $t0, $sp, 5*8
    bne $a1, $t0, .Lidentity_miss
    ld.d $t0, $t1, 8
    addi.d $t0, $t0, -{direct}
    beqz $t0, .Lcopy_attr
    ld.d $t0, $sp, 6*8
    bne $a2, $t0, .Lidentity_miss
    ld.d $t0, $t1, 8
    addi.d $t0, $t0, -{discard}
    beqz $t0, .Lchecked_done
    addi.d $t0, $t0, {discard}-{zero_fill}
    bnez $t0, .Lchecked_record
    # Zero-fill one scalar, retaining the shared open-file position.
    ld.d $t0, $t1, 16
    st.b $zero, $t0, 0
    ld.d $t1, $t1, 24
    ld.d $t0, $t1, 0
    addi.d $t0, $t0, 1
    st.d $t0, $t1, 0
    b .Lchecked_done
.Lchecked_record:
    ld.d $t0, $sp, 7*8
    bne $a3, $t0, .Lidentity_miss
    ld.d $t0, $t1, 8
    addi.d $t0, $t0, -{attr}
    beqz $t0, .Lattr_name
    addi.d $t0, $t0, {attr}-{extended}
    beqz $t0, .Lextended_attr
    addi.d $t0, $t0, {extended}-{ready_set}
    beqz $t0, .Lchecked_select
    b .Lchecked_action
.Lextended_attr:
    ld.d $t0, $sp, 8*8
    bne $a4, $t0, .Lidentity_miss
    ld.d $t0, $t1, 24
    ld.bu $t0, $t0, 0
    bnez $t0, .Lidentity_miss
    ld.d $t0, $t1, 16
    .set rep_off, 128
    .rept 16
        st.d $zero, $t0, rep_off
        .set rep_off, rep_off+8
    .endr
    b .Lcopy_attr
.Lattr_name:
    ld.d $t0, $t1, 24
    ld.bu $t0, $t0, 0
    bnez $t0, .Lidentity_miss
.Lcopy_attr:
    ld.d $t0, $t1, 16
    .set rep_off, 0
    .rept 16
        ld.d $t1, $sp, {recipe}+32+rep_off
        st.d $t1, $t0, rep_off
        .set rep_off, rep_off+8
    .endr
    b .Lchecked_done
.Lchecked_action:
    ld.d $t0, $t1, 8
    addi.d $t0, $t0, -{action}
    bnez $t0, .Lidentity_miss
    st.d $t2, $sp, 14*8
    ld.d $t0, $t1, 24
    .set rep_off, 0
    .rept 3
        ld.d $t2, $t0, rep_off
        ld.d $t1, $sp, {recipe}+32+rep_off
        bne $t2, $t1, .Laction_miss
        .set rep_off, rep_off+8
    .endr
    ld.d $t1, $sp, {recipe}+64
    beqz $t1, .Laction_copy
    ld.d $t2, $t0, 24
    ld.d $t1, $sp, {recipe}+56
    bne $t2, $t1, .Laction_miss
    ld.d $t0, $sp, {recipe}+16
    st.d $t1, $t0, 24
.Laction_copy:
    ld.d $t0, $sp, {recipe}+16
    .set rep_off, 0
    .rept 3
        ld.d $t1, $sp, {recipe}+32+rep_off
        st.d $t1, $t0, rep_off
        .set rep_off, rep_off+8
    .endr
    ld.d $t2, $sp, 14*8
.Lchecked_done:
    ld.d $a0, $sp, 4*8
    csrrd $t0, ERA
    addi.d $t0, $t0, 4
    csrwr $t0, ERA
    ld.d $t0, $sp, 12*8
    ld.d $t1, $sp, 13*8
    csrwr $sp, KSAVE_CTX
    ertn
.Laction_miss:
    ld.d $t2, $sp, 14*8
    b .Lidentity_miss


    # Nonempty pselect over an unchanged, fully ready descriptor set.
    # The caller has checked a0..a3. Check timeout and optional mask
    # addresses and reread their contents before inspecting the set.
    # The ordinary path clears unused high bits of the last word.
    # Do this only after all comparisons have succeeded.
.Lchecked_select:
    ld.d $t0, $sp, 8*8
    bne $a4, $t0, .Lidentity_miss
    ld.d $t0, $sp, 9*8
    bne $a5, $t0, .Lidentity_miss
    ld.d $t0, $t1, 24
    ld.d $t1, $t0, 0
    bnez $t1, .Lidentity_miss
    ld.d $t0, $t0, 8
    bnez $t0, .Lidentity_miss
    ld.d $t0, $sp, {recipe}+64
    beqz $t0, .Lselect_bits
    ld.d $t0, $t0, 0
    bnez $t0, .Lidentity_miss
.Lselect_bits:
    st.d $t2, $sp, 14*8
    ld.d $t2, $sp, {recipe}+72
    ld.d $t0, $sp, {recipe}+16
    ld.d $t0, $t0, 0
    ld.d $t1, $sp, {recipe}+32
    bne $t0, $t1, .Laction_miss
    addi.d $t2, $t2, -1
    beqz $t2, .Lselect_last
    ld.d $t0, $sp, {recipe}+16
    ld.d $t0, $t0, 8
    ld.d $t1, $sp, {recipe}+40
    bne $t0, $t1, .Laction_miss
    addi.d $t2, $t2, -1
    beqz $t2, .Lselect_last
    ld.d $t0, $sp, {recipe}+16
    ld.d $t0, $t0, 16
    ld.d $t1, $sp, {recipe}+48
    bne $t0, $t1, .Laction_miss
.Lselect_last:
    ld.d $t0, $sp, {recipe}+88
    ld.d $t2, $t0, 0
    ld.d $t1, $sp, {recipe}+80
    and $t2, $t2, $t1
    ld.d $t1, $sp, {recipe}+96
    bne $t2, $t1, .Laction_miss
    st.d $t2, $t0, 0
    ld.d $t2, $sp, 14*8
    b .Lchecked_done

    # Use the same user ABI for each bounded kernel callback.
    .macro RESIDENT_SAVE
    st.d $s0, $sp, 23*8
    st.d $r1, $sp, 1*8
    st.d $r2, $sp, 2*8
    st.d $r4, $sp, 4*8
    st.d $r5, $sp, 5*8
    st.d $r6, $sp, 6*8
    st.d $r7, $sp, 7*8
    st.d $r8, $sp, 8*8
    st.d $r9, $sp, 9*8
    st.d $r10, $sp, 10*8
    st.d $r11, $sp, 11*8
    st.d $r14, $sp, 14*8
    st.d $r15, $sp, 15*8
    st.d $r16, $sp, 16*8
    st.d $r17, $sp, 17*8
    st.d $r18, $sp, 18*8
    st.d $r19, $sp, 19*8
    st.d $r20, $sp, 20*8
    move $s0, $sp
    ld.d $tp, $sp, 46*8
    ld.d $sp, $sp, 34*8
    move $a4, $a7
    # Keep the outer exception state independent of the kernel
    # vector throughout the bounded Rust callback.
    la.pcrel $t0, __trap_from_kernel
    csrwr $t0, 0xc
    csrrd $t0, ERA
    st.d $t0, $s0, 33*8
    csrrd $t0, PRMD
    st.d $t0, $s0, 32*8
    # The user a5 is saved above and restored on both exits.
    # Only the kernel trap-frame base supplies this pointer.
    addi.d $a5, $s0, {recipe}
    .endm
    # IRQs and faults always take the full entry. A resident operation
    # cannot sleep, fault in user pages, schedule or enable interrupts.
    # Keep the interrupted sp in the scratch CSR and the trap frame
    # pointer in a callee-saved register. The kernel continuation saved
    # in this frame by __restore is not consumed on a hit.
    .globl __trap_resident
    .align 12
__trap_resident:
    csrwr $sp, KSAVE_CTX
    st.d $t0, $sp, 12*8
    st.d $t1, $sp, 13*8
    csrrd $t0, ESTAT
    bstrpick.d $t0, $t0, 21, 16
    ori $t1, $zero, 11
    bne $t0, $t1, .Lidentity_miss
    ori $t0, $zero, 35
    beq $a7, $t0, .Lresident_unlink
    ori $t0, $zero, 56
    beq $a7, $t0, .Lresident_call
    ori $t0, $zero, 57
    beq $a7, $t0, .Lclose_created
    # lseek/read/write and positional read/write
    addi.d $t0, $a7, -62
    beqz $t0, .Lfile_seek
    # Only 63/64 and 67/68. Leave readv (65) to Rust.
    addi.d $t0, $a7, -63
    bstrins.d $t0, $zero, 2, 2
    ori $t1, $zero, 2
    bltu $t0, $t1, .Lfile_cached
    ori $t0, $zero, 65
    beq $a7, $t0, .Lresident_call
    ori $t0, $zero, 66
    beq $a7, $t0, .Lresident_call
    # sendto/recvfrom. The callback checks all six saved arguments.
    addi.d $t0, $a7, -206
    bltu $t0, $t1, .Lresident_socket
    ori $t0, $zero, 214
    bne $a7, $t0, .Lidentity_miss
.Lresident_call:
    RESIDENT_SAVE
    bl __alpha_resident_io
.Lresident_restore:
    ld.d $t0, $s0, 32*8
    csrwr $t0, PRMD
    ld.d $t1, $s0, 33*8
    la.pcrel $t0, __trap_resident
    csrwr $t0, 0xc
    move $sp, $s0
    ld.d $s0, $sp, 23*8
    ld.d $r1, $sp, 1*8
    ld.d $r2, $sp, 2*8
    ld.d $r5, $sp, 5*8
    ld.d $r6, $sp, 6*8
    ld.d $r7, $sp, 7*8
    ld.d $r8, $sp, 8*8
    ld.d $r9, $sp, 9*8
    ld.d $r10, $sp, 10*8
    ld.d $r11, $sp, 11*8
    ld.d $r14, $sp, 14*8
    ld.d $r15, $sp, 15*8
    ld.d $r16, $sp, 16*8
    ld.d $r17, $sp, 17*8
    ld.d $r18, $sp, 18*8
    ld.d $r19, $sp, 19*8
    ld.d $r20, $sp, 20*8
    bltz $a0, .Lresident_miss
    addi.d $t1, $t1, 4
    csrwr $t1, ERA
    ld.d $t0, $sp, 12*8
    ld.d $t1, $sp, 13*8
    csrwr $sp, KSAVE_CTX
    ertn
.Lresident_miss:
    csrwr $t1, ERA
    ld.d $a0, $sp, 4*8
    b .Lidentity_miss

.Lresident_unlink:
    RESIDENT_SAVE
    bl __alpha_resident_unlink
    b .Lresident_restore

# Pass the last two syscall arguments from the saved frame. RESIDENT_SAVE
# uses their original registers for the syscall number and kernel recipe.
.Lresident_socket:
    RESIDENT_SAVE
    ld.d $a6, $s0, 8*8
    ld.d $a7, $s0, 9*8
    bl __alpha_resident_socket
    b .Lresident_restore
    .purgem RESIDENT_SAVE

# The same staged close as RV64. Preserve a0 on every miss.
.Lclose_created:
    ld.d $t0, $sp, {recipe}+8
    ori $t1, $zero, {tmp_open}
    bne $t0, $t1, .Lresident_call
    ld.d $t0, $sp, {recipe}+{tmp_fd}
    bne $a0, $t0, .Lidentity_miss
    st.d $zero, $sp, {recipe}+8
    move $a0, $zero
    b .Lfile_done

# Only an uninterrupted FILE_IO slice can own this offset address.
.Lfile_seek:
    ld.d $t0, $sp, {recipe}+8
    ori $t1, $zero, {file_io}
    bne $t0, $t1, .Lresident_call
    ld.d $t0, $sp, {recipe}
    bne $a0, $t0, .Lidentity_miss
    ld.d $t1, $sp, {recipe}+48
    move $t0, $a1
    beqz $a2, .Lseek_store
    addi.d $t0, $a2, -1
    bnez $t0, .Lidentity_miss
    # SEEK_CUR. Check the current position and sum before storing.
    ld.d $t0, $t1, 0
    bltz $t0, .Lidentity_miss
    add.d $t0, $t0, $a1
.Lseek_store:
    bltz $t0, .Lidentity_miss
    st.d $t0, $t1, 0
    move $a0, $t0
.Lfile_done:
    csrrd $t0, ERA
    addi.d $t0, $t0, 4
    csrwr $t0, ERA
    ld.d $t0, $sp, 12*8
    ld.d $t1, $sp, 13*8
    csrwr $sp, KSAVE_CTX
    ertn

    # Only the uninterrupted UP scalar FILE_IO recipe can pin these
    # disjoint user and file frames. For writes Rust must first check
    # the mount and flags, dirty the page and publish its data and EOF
    # addresses. Page changes, aliases and holes go through Rust.
.Lfile_cached:
    ld.d $t0, $sp, {recipe}+8
    ori $t1, $zero, {file_io}
    bne $t0, $t1, .Lresident_call
    ld.d $t0, $sp, {recipe}+40
    addi.d $t1, $a7, -63
    andi $t1, $t1, 1
    bne $t0, $t1, .Lresident_call
    ld.d $t0, $sp, {recipe}+72
    beqz $t0, .Lresident_call
    ld.d $t0, $sp, {recipe}
    bne $t0, $a0, .Lresident_call
    ld.d $t0, $sp, {recipe}+16
    bne $t0, $a1, .Lresident_call
    ld.d $t0, $sp, {recipe}+32
    bne $t0, $a2, .Lresident_call
    andi $t0, $a2, 255
    bnez $t0, .Lresident_call
    beqz $a2, .Lresident_call
    ori $t0, $zero, 2
    cpucfg $t0, $t0
    andi $t0, $t0, 0xc0
    ori $t1, $zero, 0xc0
    bne $t0, $t1, .Lresident_call
    ori $t0, $zero, 67
    bltu $a7, $t0, .Lfile_current
    ld.d $t0, $sp, {recipe}+64
    bnez $t0, .Lresident_call         # read-only cache permits read, not pread
    move $t0, $a3
    b .Lfile_position
.Lfile_current:
    ld.d $t0, $sp, {recipe}+48
    ld.d $t0, $t0, 0
.Lfile_position:
    add.d $t1, $t0, $a2
    bltz $t1, .Lresident_call         # signed offset overflow
    andi $t1, $a7, 1
    beqz $t1, .Lfile_write
    ld.d $t1, $sp, {recipe}+80
    sub.d $t0, $t0, $t1
    ld.d $t1, $sp, {recipe}+88
    bltu $t1, $a2, .Lresident_call
    sub.d $t1, $t1, $a2
    bltu $t1, $t0, .Lresident_call
    or $t1, $t0, $a1
    andi $t1, $t1, 31
    bnez $t1, .Lresident_call
    ld.d $t1, $sp, {recipe}+72
    add.d $t0, $t0, $t1
    ld.d $t1, $sp, {recipe}+24
    b .Lfile_copy
.Lfile_write:
    ld.d $t1, $sp, {recipe}+88
    bltu $t1, $t0, .Lresident_call     # absolute EOF, no holes
    ld.d $t1, $sp, {recipe}+80
    sub.d $t0, $t0, $t1
    lu12i.w $t1, 1
    sub.d $t1, $t1, $a2                  # armed length in 1..=PAGE_SIZE
    bltu $t1, $t0, .Lresident_call
    or $t1, $t0, $a1
    andi $t1, $t1, 31
    bnez $t1, .Lresident_call
    ld.d $t1, $sp, {recipe}+96
    add.d $t1, $t0, $t1
    ld.d $t0, $sp, {recipe}+24
.Lfile_copy:
    # Save all 256 bits of xr0 (including f0) in unused space below
    # the saved kernel stack pointer, aligned down. Never use user sp.
    st.d $t2, $sp, 14*8
    st.d $t3, $sp, 15*8
    st.d $t4, $sp, 16*8
    ld.d $t3, $sp, 34*8
    addi.d $t3, $t3, -32
    bstrins.d $t3, $zero, 4, 0
    csrrd $t2, 2
    ori $t4, $t2, 7
    csrwr $t4, 2
    .word 0x2cc001e0 # xvst xr0, t3, 0
    # As on RV64 the length is a checked, nonzero multiple of 256.
    # Do not widen an incomplete KiB or use an additional vector register.
    andi $t4, $a2, 1023
    beqz $t4, .Lread_kib_start
    add.d $t4, $t1, $a2
.Lread_run:
    .set rd_off, 0
    .rept 8
    .word 0x2c800180 + (rd_off << 10) # xvld xr0, t0, rd_off
    .word 0x2cc001a0 + (rd_off << 10) # xvst xr0, t1, rd_off
    .set rd_off, rd_off + 32
    .endr
    addi.d $t0, $t0, 256
    addi.d $t1, $t1, 256
    bne $t1, $t4, .Lread_run
    b .Lread_finish
.Lread_kib_start:
    add.d $t4, $t1, $a2
.Lread_kib:
    .set rd_off, 0
    .rept 32
    .word 0x2c800180 + (rd_off << 10) # xvld xr0, t0, rd_off
    .word 0x2cc001a0 + (rd_off << 10) # xvst xr0, t1, rd_off
    .set rd_off, rd_off + 32
    .endr
    addi.d $t0, $t0, 1024
    addi.d $t1, $t1, 1024
    bne $t1, $t4, .Lread_kib
.Lread_finish:
    .word 0x2c8001e0 # xvld xr0, t3, 0
    csrwr $t2, 2
    ld.d $t2, $sp, 14*8
    ld.d $t3, $sp, 15*8
    ld.d $t4, $sp, 16*8
    ori $t0, $zero, 67
    bgeu $a7, $t0, .Lfile_positioned
    ld.d $t0, $sp, {recipe}+48
    ld.d $t1, $t0, 0
    add.d $t1, $t1, $a2
    st.d $t1, $t0, 0
    b .Lfile_size
.Lfile_positioned:
    add.d $t1, $a3, $a2                  # leave open-file offset untouched
.Lfile_size:
    andi $t0, $a7, 1
    bnez $t0, .Lfile_complete
    ld.d $t0, $sp, {recipe}+88
    bgeu $t0, $t1, .Lfile_complete
    st.d $t1, $sp, {recipe}+88
    ld.d $t0, $sp, {recipe}+104
    dbar 0
    st.d $t1, $t0, 0
.Lfile_complete:
    move $a0, $a2
    b .Lfile_done

    .globl __trap_from_user
    .globl __restore
    .globl __trap_from_kernel
    .globl __user_rw_exception_entry
    .globl __user_rw_trap_vector
    .align 12
__trap_from_user:
    csrwr $sp, KSAVE_CTX
    # now sp->*TrapContext in user space, KSAVE_CTX->user stack
    # save other general purpose registers

    # save ra
    st.d $r1, $sp, 1*8
    # save tp
    st.d $r2, $sp, 2*8

    # skip sp(r3), we will save it later

    # save r4~r31
    .set n, 4
    .rept 28
        SAVE_GP %n
        .set n, n+1
    .endr

    # we can use t0/t1/t2 freely, because they have been saved in TrapContext
    csrrd $t0, PRMD
    csrrd $t1, ERA
    st.d $t0, $sp, 32*8
    st.d $t1, $sp, 33*8
    # read user stack from KSAVE_CTX and save it in TrapContext
    csrrd $t2, KSAVE_CTX
    st.d $t2, $sp, 3*8

    # move to kernel_sp
    # Load callee-saved registers (s0-s11)
    ld.d $ra, $sp, 35*8
    ld.d $s0, $sp, 36*8
    ld.d $s1, $sp, 37*8
    ld.d $s2, $sp, 38*8
    ld.d $s3, $sp, 39*8
    ld.d $s4, $sp, 40*8
    ld.d $s5, $sp, 41*8
    ld.d $s6, $sp, 42*8
    ld.d $s7, $sp, 43*8
    ld.d $s8, $sp, 44*8
    ld.d $fp, $sp, 45*8
    ld.d $tp, $sp, 46*8

    # set kernel_sp
    ld.d $sp, $sp, 34*8
    # jump to trap_handler
    # a0 is still the trapped argument, also saved in the frame above.
    # It is the return value of the kernel call to __restore.
    ret

__restore:
    # a0: *TrapContext in user space(Constant); a1: user space token
    csrwr $a0, KSAVE_CTX
    # csrwr will exchange $a0 and KSAVE_CTX, need to read back
    csrrd $a0, KSAVE_CTX
    # save kernel callee-saved regs
    st.d $sp, $a0, 34*8
    st.d $ra, $a0, 35*8
    st.d $s0, $a0, 36*8
    st.d $s1, $a0, 37*8
    st.d $s2, $a0, 38*8
    st.d $s3, $a0, 39*8
    st.d $s4, $a0, 40*8
    st.d $s5, $a0, 41*8
    st.d $s6, $a0, 42*8
    st.d $s7, $a0, 43*8
    st.d $s8, $a0, 44*8
    st.d $fp, $a0, 45*8
    st.d $tp, $a0, 46*8
    move $sp, $a0

    # restore prmd/era
    ld.d $t0, $sp, 32*8
    ld.d $t1, $sp, 33*8
    csrwr $t0, PRMD
    csrwr $t1, ERA

    # restore general purpose registers except x0/sp/tp
    # load ra
    ld.d $r1, $sp, 1*8
    # load tp
    ld.d $r2, $sp, 2*8

    # load r4~r31
    .set n, 4
    .rept 28
        LOAD_GP %n
        .set n, n+1
    .endr

    # back to user stack
    ld.d $sp, $sp, 3*8
    ertn

    .align 12
__trap_from_kernel:
    # need to save caller-saved regs
    st.d $t0, $sp, -11*8
    st.d $t1, $sp, -10*8
    csrrd $t0, PRMD
    csrrd $t1, ERA
    st.d $t0, $sp, -23*8
    st.d $t1, $sp, -22*8
    st.d $r21, $sp, -21*8
    st.d $tp, $sp, -20*8
    st.d $a0, $sp, -19*8
    st.d $a1, $sp, -18*8
    st.d $a2, $sp, -17*8
    st.d $a3, $sp, -16*8
    st.d $a4, $sp, -15*8
    st.d $a5, $sp, -14*8
    st.d $a6, $sp, -13*8
    st.d $a7, $sp, -12*8
    st.d $t2, $sp, -9*8
    st.d $t3, $sp, -8*8
    st.d $t4, $sp, -7*8
    st.d $t5, $sp, -6*8
    st.d $t6, $sp, -5*8
    st.d $t7, $sp, -4*8
    st.d $t8, $sp, -3*8
    # save fp for backtrace
    st.d $fp, $sp, -2*8
    st.d $ra, $sp, -1*8
    move $fp, $sp
    addi.d $sp, $sp, -24*8
    bl kernel_trap_handler
    ld.d $t0, $sp, 1*8
    ld.d $t1, $sp, 2*8
    csrwr $t0, PRMD
    csrwr $t1, ERA
    ld.d $r21, $sp, 3*8
    ld.d $tp, $sp, 4*8
    ld.d $a0, $sp, 5*8
    ld.d $a1, $sp, 6*8
    ld.d $a2, $sp, 7*8
    ld.d $a3, $sp, 8*8
    ld.d $a4, $sp, 9*8
    ld.d $a5, $sp, 10*8
    ld.d $a6, $sp, 11*8
    ld.d $a7, $sp, 12*8
    ld.d $t0, $sp, 13*8
    ld.d $t1, $sp, 14*8
    ld.d $t2, $sp, 15*8
    ld.d $t3, $sp, 16*8
    ld.d $t4, $sp, 17*8
    ld.d $t5, $sp, 18*8
    ld.d $t6, $sp, 19*8
    ld.d $t7, $sp, 20*8
    ld.d $t8, $sp, 21*8
    ld.d $fp, $sp, 22*8
    ld.d $ra, $sp, 23*8
    addi.d $sp, $sp, 24*8
    ertn


__user_rw_exception_entry:
    csrrd   $a0, ERA
    addi.d  $a0, $a0, 4
    csrwr   $a0, ERA
    csrrd   $a1, ESTAT
    srli.d  $a1, $a1, 16
    andi    $a1, $a1, 0x3f
    move    $a0, $zero
    ertn

# 在计算中断的例外入口时，中断对应的例外号是中断号+64
    .align 12
__user_rw_trap_vector:
    nop
    nop
    b __user_rw_exception_entry
    nop
    b __user_rw_exception_entry
    nop
    b __trap_from_kernel
    nop
    b __user_rw_exception_entry
    nop
    .rept 123
        b __trap_from_kernel
        nop
    .endr

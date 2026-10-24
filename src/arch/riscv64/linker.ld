OUTPUT_ARCH(riscv)
ENTRY(_start)
SECTIONS {
    . = 0x80200000;
    .text : { KEEP(*(.text.entry)) *(.text .text.*) }
    . = ALIGN(4096);
    .rodata : { *(.rodata .rodata.*) }
    . = ALIGN(4096);
    .data : { *(.data .data.*) *(.sdata .sdata.*) }
    . = ALIGN(4096);
    .bss (NOLOAD) : {
        sbss = .;
        *(.bss .bss.*) *(.sbss .sbss.*) *(COMMON)
        ebss = .;
    }
    .stack (NOLOAD) : {
        . = ALIGN(16);
        . += 65536;
        stack_top = .;
    }
    /DISCARD/ : { *(.eh_frame*) }
}

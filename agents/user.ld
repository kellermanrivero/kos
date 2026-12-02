/* Linker script común de los agentes del sistema: binarios estáticos
 * enlazados en 0x40_0000, con _start primero. La pila la pone el kernel
 * bajo 0x8000_0000. */
ENTRY(_start)
SECTIONS
{
    . = 0x400000;
    .text : { *(.text._start) *(.text*) }
    .rodata : { *(.rodata*) }
    .data : ALIGN(4096) { *(.data*) }
    .bss : ALIGN(16) { *(.bss*) *(COMMON) }
    /DISCARD/ : { *(.comment) *(.gnu*) *(.note*) *(.eh_frame*) }
}

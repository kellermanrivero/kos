/*
 * K OS — linker script del kernel (etapa pre-MMU).
 *
 * La RAM de la máquina virt de QEMU empieza en 0x4000_0000. QEMU coloca el
 * DTB al principio de la RAM, así que enlazamos el kernel a partir de
 * 0x4008_0000 (el mismo hueco de 512 KB que usa Linux) para no pisarlo.
 */
ENTRY(_start)

/* La mitad alta: el kernel se enlaza en VA = PA + KERNEL_BASE. El código de
 * arranque corre en físico hasta encender el MMU (ver boot.s). */
KERNEL_BASE = 0xffff000000000000;

SECTIONS
{
    . = KERNEL_BASE + 0x40080000;
    __kernel_start = .;

    .text : {
        KEEP(*(.text.boot))   /* _start debe ir primero */
        *(.text*)
    }

    .rodata : ALIGN(4096) { *(.rodata*) }

    .data : ALIGN(4096) { *(.data*) }

    .bss : ALIGN(4096) {
        __bss_start = .;
        *(.bss*)
        *(COMMON)
        /* Tablas de páginas de arranque: dentro de .bss para que boot.s
         * las deje en cero junto con todo lo demás. */
        . = ALIGN(4096);
        __boot_pt_l1 = .;
        . += 0x1000;
        __boot_pt_l0_lo = .;
        . += 0x1000;
        __boot_pt_l0_hi = .;
        . += 0x1000;
        . = ALIGN(16);
        __bss_end = .;
    }

    /* Pila de arranque: 512 KB, crece hacia abajo desde __stack_top */
    . = ALIGN(4096);
    __stack_bottom = .;
    . += 0x80000;
    __stack_top = .;

    __kernel_end = .;
    __image_size = __kernel_end - __kernel_start;

    /DISCARD/ : { *(.comment) *(.gnu*) *(.note*) *(.eh_frame*) }
}

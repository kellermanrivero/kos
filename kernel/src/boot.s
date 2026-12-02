// K OS — código de arranque.
//
// QEMU (-kernel) nos entrega el control con:
//   x0 = dirección física del DTB  (¡hay que preservarla hasta kmain!)
//   EL = normalmente EL1 en la máquina virt; EL2 si virtualization=on.
//
// Tareas: aparcar los cores secundarios, bajar de EL2 a EL1 si hace falta,
// limpiar .bss, montar la pila y saltar a kmain(x0).

.section ".text.boot"
.global _start

// Cabecera de arranque "Image" de Linux AArch64 (64 bytes).
// Con ella QEMU nos trata como a un kernel Linux: carga la imagen en
// RAM_BASE + text_offset, coloca el DTB al principio de la RAM (con el
// initrd anotado en /chosen) y entra con x0 = DTB. Un ELF pelado no
// recibe nada de eso.
_start:
    b       .Lentry                 // code0: saltar sobre la cabecera
    .long   0                       // code1
    .quad   0x80000                 // text_offset: offset desde la base de RAM
    .quad   __image_size            // image_size (incluye .bss y pila)
    .quad   2                       // flags: little-endian, páginas de 4K
    .quad   0, 0, 0                 // reservados
    .ascii  "ARM\x64"               // magic
    .long   0                       // reservado

.Lentry:
    // --- Solo el core 0 sigue; los demás, a dormir -----------------------
    mrs     x1, mpidr_el1
    and     x1, x1, #0xff
    cbz     x1, .Lprimary
.Lpark:
    wfe
    b       .Lpark

.Lprimary:
    // --- ¿En qué nivel de excepción estamos? -----------------------------
    mrs     x1, CurrentEL
    lsr     x1, x1, #2
    cmp     x1, #2
    b.ne    .Lel1                   // ya estamos en EL1

    // --- Estamos en EL2: configurar y bajar a EL1 ------------------------
    mov     x2, #(1 << 31)          // HCR_EL2.RW = 1: EL1 ejecuta AArch64
    msr     hcr_el2, x2

    mov     x2, #0x0800             // SCTLR_EL1: valor seguro (RES1, MMU off)
    movk    x2, #0x30d0, lsl #16
    msr     sctlr_el1, x2

    mrs     x2, cnthctl_el2         // dejar que EL1 use el timer físico
    orr     x2, x2, #3              // EL1PCEN | EL1PCTEN
    msr     cnthctl_el2, x2
    msr     cntvoff_el2, xzr

    mov     x2, #0x3c5              // SPSR: EL1h, interrupciones enmascaradas
    msr     spsr_el2, x2
    adr     x2, .Lel1
    msr     elr_el2, x2
    eret

.Lel1:
    // --- Limpiar .bss (el ELF no la trae; Rust asume que es cero) --------
    ldr     x1, =__bss_start
    ldr     x2, =__bss_end
.Lbss_loop:
    cmp     x1, x2
    b.hs    .Lbss_done
    str     xzr, [x1], #8
    b       .Lbss_loop
.Lbss_done:

    // --- Pila y salto a Rust ---------------------------------------------
    ldr     x1, =__stack_top
    mov     sp, x1
    bl      kmain                   // kmain(x0 = DTB) — no retorna

.Lhang:
    wfe
    b       .Lhang

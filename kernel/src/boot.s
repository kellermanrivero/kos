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

// A partir del Stage 4 el kernel vive en la mitad alta: está ENLAZADO en
// 0xffff_0000_4008_0000 pero CARGADO en el físico 0x4008_0000. Hasta que el
// MMU arranque, toda dirección absoluta (ldr =sym) trae los 16 bits altos de
// más: se los quitamos con una máscara. PA = VA & 0x0000_ffff_ffff_ffff.
.macro phys_addr reg, sym
    ldr     \reg, =\sym
    and     \reg, \reg, #0x0000ffffffffffff
.endm

.Lel1:
    // El contador genérico, legible desde EL0 (cap. 27): los agentes
    // miden RTTs sin molestar al kernel.
    mov     x1, #3                  // EL0PCTEN | EL0VCTEN
    msr     cntkctl_el1, x1

    // FP/SIMD accesible desde EL0/EL1 (CPACR.FPEN = 0b11): musl usa NEON
    // en memcpy desde la primera instrucción. El kernel sigue siendo
    // softfloat; el estado FP se salva solo al cambiar de agente.
    mov     x1, #(3 << 20)
    msr     cpacr_el1, x1

    // --- Limpiar .bss (incluye las tablas de páginas de arranque) --------
    phys_addr x1, __bss_start
    phys_addr x2, __bss_end
.Lbss_loop:
    cmp     x1, x2
    b.hs    .Lbss_done
    str     xzr, [x1], #8
    b       .Lbss_loop
.Lbss_done:

    // --- Tablas de páginas de arranque -----------------------------------
    // Mapa idéntico (TTBR0) y mitad alta (TTBR1), ambos con los mismos
    // bloques de 1 GB a través de UNA L1 compartida:
    //   L1[0] = PA 0x0000_0000, Device  (toda la zona MMIO de la virt)
    //   L1[1] = PA 0x4000_0000, Normal  (la RAM)
    phys_addr x1, __boot_pt_l1

    ldr     x2, =0x0060000000000401 // Device-nGnRnE: AttrIdx=0, AF, UXN+PXN
    str     x2, [x1, #0]

    ldr     x2, =0x0040000000000705 // Normal WB: AttrIdx=1, AF, SH=inner, UXN
    mov     x3, #0x40000000
    orr     x2, x2, x3
    str     x2, [x1, #8]

    // L0 de cada mitad: una única entrada que apunta a la L1 compartida.
    orr     x2, x1, #3              // tipo: tabla
    phys_addr x3, __boot_pt_l0_lo
    str     x2, [x3]
    phys_addr x4, __boot_pt_l0_hi
    str     x2, [x4]

    // --- Programar el MMU -------------------------------------------------
    msr     ttbr0_el1, x3
    msr     ttbr1_el1, x4

    ldr     x2, =0xff00             // MAIR: attr0 = Device-nGnRnE, attr1 = Normal WB
    msr     mair_el1, x2

    // TCR: VA de 48 bits en ambas mitades (T0SZ=T1SZ=16), gránulo de 4K,
    // walks cacheables write-back, shareable, PA de 40 bits.
    ldr     x2, =0x2B5103510
    msr     tcr_el1, x2

    dsb     sy
    tlbi    vmalle1
    dsb     sy
    isb

    mrs     x2, sctlr_el1
    orr     x2, x2, #1              // M: MMU on
    orr     x2, x2, #(1 << 2)       // C: cache de datos
    orr     x2, x2, #(1 << 12)      // I: cache de instrucciones
    msr     sctlr_el1, x2
    isb

    // Seguimos ejecutando en direcciones físicas (válidas gracias al mapa
    // idéntico). Saltar a la mitad alta con una dirección absoluta:
    ldr     x2, =.Lhigh
    br      x2

.Lhigh:
    // --- Pila (ya en VA alta) y salto a Rust ------------------------------
    ldr     x1, =__stack_top
    mov     sp, x1
    bl      kmain                   // kmain(x0 = DTB físico) — no retorna

.Lhang:
    wfe
    b       .Lhang

// --- Arranque de cores secundarios (cap. 19) ----------------------------
// PSCI CPU_ON nos trae aquí: EL1, MMU apagado, x0 = context_id — que
// usamos para pasar el TOPE FÍSICO de la pila de este core. Las tablas
// de arranque ya las construyó el core 0: solo hay que cargarlas y
// encender el MMU con la misma receta.
.global secondary_entry
secondary_entry:
    mov     x20, x0                 // tope de pila (física)

    mov     x1, #3                  // contador visible en EL0 (cap. 27)
    msr     cntkctl_el1, x1
    mov     x1, #(3 << 20)          // FP/SIMD para EL0/EL1
    msr     cpacr_el1, x1

    phys_addr x3, __boot_pt_l0_lo
    phys_addr x4, __boot_pt_l0_hi
    msr     ttbr0_el1, x3
    msr     ttbr1_el1, x4
    ldr     x2, =0xff00
    msr     mair_el1, x2
    ldr     x2, =0x2B5103510
    msr     tcr_el1, x2
    dsb     sy
    tlbi    vmalle1
    dsb     sy
    isb
    mrs     x2, sctlr_el1
    orr     x2, x2, #1
    orr     x2, x2, #(1 << 2)
    orr     x2, x2, #(1 << 12)
    msr     sctlr_el1, x2
    isb
    ldr     x2, =.Lsec_high
    br      x2
.Lsec_high:
    ldr     x1, =0xffff000000000000 // la misma pila, vista en la mitad alta
    add     sp, x20, x1
    mrs     x0, mpidr_el1
    and     x0, x0, #0xff
    bl      secondary_main          // no retorna
1:  wfe
    b       1b

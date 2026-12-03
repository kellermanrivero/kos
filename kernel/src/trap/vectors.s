// K OS — tabla de vectores de excepción de EL1.
//
// AArch64 exige una tabla de 16 entradas de 128 bytes (0x80), alineada a
// 2 KB, organizada en 4 grupos de 4 (sync, irq, fiq, serror):
//
//   grupo 0: excepción desde EL1 usando SP_EL0   (no la usamos)
//   grupo 1: excepción desde EL1 usando SP_EL1   (el kernel se interrumpe)
//   grupo 2: excepción desde EL0 en AArch64      (syscalls, faults de agentes)
//   grupo 3: excepción desde EL0 en AArch32      (no soportado)
//
// Cada entrada salva el contexto completo (TrapFrame) y llama a
// trap_handler(frame, clase) en Rust.

// --- Salvar/restaurar el TrapFrame (debe cuadrar con trap/mod.rs) --------
// Layout (offsets):
//   0..240   x0-x29 (15 pares)
//   240      x30
//   248      sp_el0
//   256      elr_el1
//   264      spsr_el1
// Total: 272 bytes, múltiplo de 16.

.macro kernel_entry
    sub     sp, sp, #272
    stp     x0, x1,   [sp, #16 * 0]
    stp     x2, x3,   [sp, #16 * 1]
    stp     x4, x5,   [sp, #16 * 2]
    stp     x6, x7,   [sp, #16 * 3]
    stp     x8, x9,   [sp, #16 * 4]
    stp     x10, x11, [sp, #16 * 5]
    stp     x12, x13, [sp, #16 * 6]
    stp     x14, x15, [sp, #16 * 7]
    stp     x16, x17, [sp, #16 * 8]
    stp     x18, x19, [sp, #16 * 9]
    stp     x20, x21, [sp, #16 * 10]
    stp     x22, x23, [sp, #16 * 11]
    stp     x24, x25, [sp, #16 * 12]
    stp     x26, x27, [sp, #16 * 13]
    stp     x28, x29, [sp, #16 * 14]
    mrs     x21, sp_el0
    stp     x30, x21, [sp, #16 * 15]
    mrs     x22, elr_el1
    mrs     x23, spsr_el1
    stp     x22, x23, [sp, #16 * 16]
.endm

.macro kernel_exit
    ldp     x22, x23, [sp, #16 * 16]
    msr     elr_el1, x22
    msr     spsr_el1, x23
    ldp     x30, x21, [sp, #16 * 15]
    msr     sp_el0, x21
    ldp     x28, x29, [sp, #16 * 14]
    ldp     x26, x27, [sp, #16 * 13]
    ldp     x24, x25, [sp, #16 * 12]
    ldp     x22, x23, [sp, #16 * 11]
    ldp     x20, x21, [sp, #16 * 10]
    ldp     x18, x19, [sp, #16 * 9]
    ldp     x16, x17, [sp, #16 * 8]
    ldp     x14, x15, [sp, #16 * 7]
    ldp     x12, x13, [sp, #16 * 6]
    ldp     x10, x11, [sp, #16 * 5]
    ldp     x8, x9,   [sp, #16 * 4]
    ldp     x6, x7,   [sp, #16 * 3]
    ldp     x4, x5,   [sp, #16 * 2]
    ldp     x2, x3,   [sp, #16 * 1]
    ldp     x0, x1,   [sp, #16 * 0]
    add     sp, sp, #272
    eret
.endm

// Cada entrada de la tabla mide 128 bytes y el contexto completo no cabe:
// la entrada es un salto, y el cuerpo (stub) vive después de la tabla.
.macro vector_entry stub
.align 7
    b       \stub
.endm

.macro vector_stub name, kind
\name:
    kernel_entry
    mov     x0, sp          // &mut TrapFrame
    mov     x1, #\kind
    bl      trap_handler
    kernel_exit
.endm

.section ".text"
.align 11
.global __vectors
__vectors:
    // Grupo 0: desde EL1 con SP_EL0 — nunca debería pasar.
    vector_entry v_el1t_sync
    vector_entry v_el1t_irq
    vector_entry v_fiq
    vector_entry v_serror

    // Grupo 1: desde EL1 con SP_EL1 — el kernel interrumpido.
    vector_entry v_el1h_sync
    vector_entry v_el1h_irq
    vector_entry v_fiq
    vector_entry v_serror

    // Grupo 2: desde EL0 (AArch64) — agentes: syscalls, faults, IRQs.
    vector_entry v_el0_sync
    vector_entry v_el0_irq
    vector_entry v_fiq
    vector_entry v_serror

    // Grupo 3: desde EL0 (AArch32) — no soportado.
    vector_entry v_el0_32
    vector_entry v_el0_32
    vector_entry v_el0_32
    vector_entry v_el0_32

// Los cuerpos, ya sin restricción de tamaño:
vector_stub v_el1h_sync, 0
vector_stub v_el1h_irq,  1
vector_stub v_el0_sync,  2
vector_stub v_el0_irq,   3
vector_stub v_el1t_sync, 4
vector_stub v_el1t_irq,  5
vector_stub v_fiq,       6
vector_stub v_serror,    7
vector_stub v_el0_32,    8

// ---------------------------------------------------------------------------
// Cambio de contexto entre agentes (lado kernel).
//
// cpu_switch_to(prev: &mut Context, next: &Context)
//
// Solo callee-saved: el resto ya está salvo en el TrapFrame del agente (si
// venía de una excepción) o no importa (convención de llamada). El layout
// debe cuadrar con task::Context.
.global cpu_switch_to
cpu_switch_to:
    stp     x19, x20, [x0, #0]
    stp     x21, x22, [x0, #16]
    stp     x23, x24, [x0, #32]
    stp     x25, x26, [x0, #48]
    stp     x27, x28, [x0, #64]
    stp     x29, x30, [x0, #80]
    mov     x2, sp
    str     x2, [x0, #96]

    ldp     x19, x20, [x1, #0]
    ldp     x21, x22, [x1, #16]
    ldp     x23, x24, [x1, #32]
    ldp     x25, x26, [x1, #48]
    ldp     x27, x28, [x1, #64]
    ldp     x29, x30, [x1, #80]
    ldr     x2, [x1, #96]
    mov     sp, x2
    ret                             // "retorna" a la vida del siguiente

// Primer despegue de un agente nuevo: su Context apunta aquí con sp sobre
// un TrapFrame fabricado a mano. Lo "restauramos" y eret nos deja en EL0.
.global ret_to_user
ret_to_user:
    kernel_exit

// Variante para el PRIMER despegue bajo SMP (cap. 19): un contexto nuevo
// no pasa por el final de trap_handler, así que debe soltar el Big
// Kernel Lock él mismo antes de saltar a EL0.
.global first_ret_to_user
first_ret_to_user:
    bl      bkl_release_c
    b       ret_to_user

// Estado FP/SIMD de EL0 (el kernel, softfloat, nunca toca estos registros,
// así que solo cambian de dueño en el cambio de contexto).
// fp_save(x0 = *mut FpState) / fp_restore(x0 = *const FpState)
//
// El target softfloat le prohíbe al COMPILADOR usar FP; estas dos rutinas
// son la única excepción, escrita a mano, y hay que decírselo al
// ensamblador explícitamente:
.arch armv8-a+fp+simd
.global fp_save
fp_save:
    stp     q0, q1,   [x0, #32 * 0]
    stp     q2, q3,   [x0, #32 * 1]
    stp     q4, q5,   [x0, #32 * 2]
    stp     q6, q7,   [x0, #32 * 3]
    stp     q8, q9,   [x0, #32 * 4]
    stp     q10, q11, [x0, #32 * 5]
    stp     q12, q13, [x0, #32 * 6]
    stp     q14, q15, [x0, #32 * 7]
    stp     q16, q17, [x0, #32 * 8]
    stp     q18, q19, [x0, #32 * 9]
    stp     q20, q21, [x0, #32 * 10]
    stp     q22, q23, [x0, #32 * 11]
    stp     q24, q25, [x0, #32 * 12]
    stp     q26, q27, [x0, #32 * 13]
    stp     q28, q29, [x0, #32 * 14]
    stp     q30, q31, [x0, #32 * 15]
    mrs     x1, fpsr
    mrs     x2, fpcr
    add     x3, x0, #512
    stp     x1, x2, [x3]
    ret

.global fp_restore
fp_restore:
    ldp     q0, q1,   [x0, #32 * 0]
    ldp     q2, q3,   [x0, #32 * 1]
    ldp     q4, q5,   [x0, #32 * 2]
    ldp     q6, q7,   [x0, #32 * 3]
    ldp     q8, q9,   [x0, #32 * 4]
    ldp     q10, q11, [x0, #32 * 5]
    ldp     q12, q13, [x0, #32 * 6]
    ldp     q14, q15, [x0, #32 * 7]
    ldp     q16, q17, [x0, #32 * 8]
    ldp     q18, q19, [x0, #32 * 9]
    ldp     q20, q21, [x0, #32 * 10]
    ldp     q22, q23, [x0, #32 * 11]
    ldp     q24, q25, [x0, #32 * 12]
    ldp     q26, q27, [x0, #32 * 13]
    ldp     q28, q29, [x0, #32 * 14]
    ldp     q30, q31, [x0, #32 * 15]
    add     x3, x0, #512
    ldp     x1, x2, [x3]
    msr     fpsr, x1
    msr     fpcr, x2
    ret

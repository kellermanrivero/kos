//! K OS — punto de entrada del microkernel.

#![no_std]
#![no_main]

extern crate alloc;

#[macro_use]
pub mod uart;

pub mod abi;
pub mod aspace;
pub mod bootimg;
pub mod cpu;
pub mod gic;
pub mod grant;
pub mod heap;
pub mod ipc;
pub mod parking;
pub mod signal;
pub mod sync;
pub mod task;
pub mod timer;
pub mod trap;

use core::panic::PanicInfo;
use kernel::mm::{self, frames::FrameAllocator};
use kernel::{fdt::Fdt, hw::Hardware};

/// El allocator de marcos físicos de todo el sistema.
pub static FRAMES: sync::SpinLock<FrameAllocator> =
    sync::SpinLock::new(FrameAllocator::empty());

/// El Big Kernel Lock (cap. 19): UN lock para todo el kernel, al estilo
/// del Linux 2.0. Se adquiere al entrar por una excepción y se suelta al
/// SALIR a EL0 — y como un cambio de contexto puede hacer que entre un
/// contexto y salga OTRO, la propiedad no puede vivir en un guard de
/// pila: es un flag global con puntos de liberación explícitos (el final
/// de trap_handler, el trampolín first_ret_to_user de los contextos
/// recién nacidos, y el idle). Burdo, histórico y correcto.
static BKL_OWNER: core::sync::atomic::AtomicUsize =
    core::sync::atomic::AtomicUsize::new(usize::MAX);

pub fn bkl_acquire() {
    use core::sync::atomic::Ordering;
    cpu::disable_irqs();
    let me = cpu::cpu_id();
    if BKL_OWNER.load(Ordering::Relaxed) == me {
        return; // re-entrada: solo ocurre camino de un pánico del kernel
    }
    while BKL_OWNER
        .compare_exchange_weak(usize::MAX, me, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        core::hint::spin_loop();
    }
}

pub fn bkl_release() {
    BKL_OWNER.store(usize::MAX, core::sync::atomic::Ordering::Release);
}

/// El eslabón que faltaba: un agente recién nacido entra a EL0 por aquí
/// (no por el final de trap_handler), así que suelta el lock él mismo.
#[no_mangle]
extern "C" fn bkl_release_c() {
    bkl_release();
}

// El código de arranque en ensamblador (ver Cap. 1 del libro).
core::arch::global_asm!(include_str!("boot.s"));

/// Primer código Rust que se ejecuta. Llega desde boot.s con el MMU apagado,
/// la pila montada, .bss en cero y `dtb` apuntando al Device Tree que nos
/// dejó QEMU al principio de la RAM.
#[no_mangle]
pub extern "C" fn kmain(dtb_pa: *const u8) -> ! {
    uart::init();
    println!();
    println!("K OS — microkernel de agentes (AArch64, QEMU virt)");
    println!("por Kellerman Rivero");
    println!();
    println!("[kernel] MMU activo; kernel en la mitad alta ({:p})", kmain as *const ());
    println!("[kernel] DTB físico en {:p}", dtb_pa);

    // SAFETY: x0 trae el DTB que QEMU dejó en RAM; vive para siempre.
    // Lo vemos a través del mapa lineal del kernel.
    let dtb = mm::pa_to_va(dtb_pa as u64) as *const u8;
    let fdt = unsafe { Fdt::from_raw(dtb) }.expect("DTB inválido en x0");
    let hw = Hardware::discover(&fdt);

    // La hora del mundo (cap. 40): el PL031 de virt cuenta segundos UNIX.
    // Una sola lectura al arrancar — como leer el DTB, no un driver; el
    // agente rtc de verdad (alarmas, ajuste) queda de ejercicio.
    let rtc = unsafe { core::ptr::read_volatile(kernel::mm::pa_to_va(0x0901_0000) as *const u32) };
    abi::RTC_EPOCH.store(rtc as u64, core::sync::atomic::Ordering::Relaxed);

    println!("[kernel] inventario de hardware (según el Device Tree):");
    println!("[kernel]   RAM    {:#x} + {} MB", hw.ram_base, hw.ram_size >> 20);
    println!("[kernel]   UART   {:#x} (irq {})", hw.uart_base, hw.uart_irq);
    println!("[kernel]   GICD   {:#x}  GICC {:#x}", hw.gicd_base, hw.gicc_base);
    println!("[kernel]   timer  irq {}", hw.timer_irq);
    println!("[kernel]   virtio {} slots mmio, el primero en {:#x}",
        hw.virtio_count,
        hw.virtio_slots().first().map(|s| s.base).unwrap_or(0));
    if let Some((s, e)) = hw.initrd {
        println!("[kernel]   initrd {:#x}..{:#x}", s, e);
    }
    if let Some(args) = hw.bootargs {
        println!("[kernel]   bootargs \"{}\"", args);
    }
    for (addr, size) in fdt.reserved_regions() {
        println!("[kernel]   reservado {:#x} + {:#x}", addr, size);
    }

    // Excepciones e interrupciones: vectores, GIC y el metrónomo.
    trap::init();
    gic::init(mm::pa_to_va(hw.gicd_base), mm::pa_to_va(hw.gicc_base));
    gic::enable(hw.timer_irq);
    timer::init(hw.timer_irq);
    cpu::enable_irqs();
    println!("[kernel] interrupciones activas; timer a {} Hz", timer::HZ);

    // Memoria física: todo libre menos kernel, DTB (y el initrd si lo hay).
    extern "C" {
        static __kernel_start: u8;
        static __kernel_end: u8;
    }
    let kstart = mm::va_to_pa(unsafe { &__kernel_start as *const _ as u64 });
    let kend = mm::va_to_pa(unsafe { &__kernel_end as *const _ as u64 });
    {
        let mut fa = FRAMES.lock();
        fa.init(hw.ram_base, hw.ram_size);
        fa.reserve(kstart, kend);
        let dtb_base = dtb_pa as u64;
        fa.reserve(dtb_base, dtb_base + fdt.total_size() as u64);
        if let Some((s, e)) = hw.initrd {
            fa.reserve(s, e);
        }
        println!(
            "[kernel] marcos físicos: {} libres de {} ({} MB gestionados)",
            fa.free_count(),
            hw.ram_size / mm::PAGE_SIZE,
            hw.ram_size >> 20
        );
    }

    // El heap del kernel: un rango contiguo del allocator de marcos.
    let heap_pa = FRAMES
        .lock()
        .alloc_contiguous(heap::HEAP_SIZE / mm::PAGE_SIZE as usize)
        .expect("sin memoria para el heap del kernel");
    unsafe { heap::init(mm::pa_to_va(heap_pa) as usize, heap::HEAP_SIZE) };

    // Prueba de humo: el kernel ya habla Vec, Box y String.
    {
        use alloc::{boxed::Box, string::String, vec::Vec};
        let mut v: Vec<u64> = Vec::new();
        for i in 0..1024 {
            v.push(i * i);
        }
        let b = Box::new(0xC0FFEEu64);
        let mut s = String::from("heap del kernel");
        s.push_str(" operativo");
        println!(
            "[kernel] {} (vec[1023]={}, box={:#x}, libres {} KB)",
            s,
            v[1023],
            *b,
            heap::free_bytes() / 1024
        );
    }

    // La sociedad de agentes: los del boot image, y el primer programa
    // POSIX que les hablará sin saberlo.
    task::init_idle();
    match bootimg::initrd_slice(hw.initrd) {
        Some(initrd) => {
            // QEMU asigna los slots en orden inverso a la línea de
            // comandos: hd0 es el último blk del DTB (cicatriz cap. 29).
            let nblk = bootimg::count_virtio(&hw, 2);
            let blk = if nblk >= 1 { bootimg::probe_virtio_nth(&hw, 2, nblk - 1) } else { None };
            match blk {
                Some((base, irq)) => {
                    println!("[kernel] disco virtio-blk en {:#x} (irq {})", base, irq)
                }
                None => println!("[kernel] sin disco virtio-blk"),
            }
            let blk2 = if nblk >= 2 { bootimg::probe_virtio_nth(&hw, 2, nblk - 2) } else { None };
            if blk2.is_some() {
                println!("[kernel] segundo disco virtio-blk detectado");
            }
            let net = bootimg::probe_virtio(&hw, 1);
            match net {
                Some((base, irq)) => {
                    println!("[kernel] red virtio-net en {:#x} (irq {})", base, irq)
                }
                None => println!("[kernel] sin red virtio-net"),
            }
            let rng = bootimg::probe_virtio(&hw, 4);
            if rng.is_some() {
                println!("[kernel] entropía virtio-rng detectada");
            }
            let input = bootimg::probe_virtio(&hw, 18);
            if input.is_some() {
                println!("[kernel] teclado virtio-input detectado");
            }
            let gpu = bootimg::probe_virtio(&hw, 16);
            if gpu.is_some() {
                println!("[kernel] pantalla virtio-gpu detectada");
            }
            let ninep = bootimg::probe_virtio(&hw, 9);
            if ninep.is_some() {
                println!("[kernel] carpeta compartida virtio-9p detectada");
            }
            bootimg::load_boot_agents(
                initrd,
                hw.uart_base,
                hw.initrd.unwrap().0,
                blk,
                blk2,
                net,
                rng,
                input,
                gpu,
                ninep,
            );
            match bootimg::spawn_posix(initrd, "bin/init", &["/bin/init"]) {
                Some(id) => println!("[kernel] /bin/init cargado como agente {}", id),
                None => println!("[kernel] (sin bin/init en el initramfs)"),
            }
        }
        None => {
            println!("[kernel] sin initramfs: arrancando la demo ping-pong");
            let (ping, pong) = task::spawn_pingpong();
            println!("[kernel] ping={} pong={}; un punto = 16384 ida-y-vueltas", ping, pong);
        }
    }
    println!();

    // Despertar los otros cores — lo ÚLTIMO: a partir de aquí la tabla de
    // agentes es territorio compartido y manda el BKL.
    start_secondaries();

    task::idle_loop()
}

/// PSCI CPU_ON (0xC4000003) por el conducto HVC: QEMU hace de firmware.
fn psci_cpu_on(target: u64, entry_pa: u64, context: u64) -> i64 {
    let ret: i64;
    unsafe {
        core::arch::asm!(
            "hvc #0",
            inlateout("x0") 0xC400_0003u64 => ret,
            in("x1") target,
            in("x2") entry_pa,
            in("x3") context,
        );
    }
    ret
}

/// Enciende los cores 1..MAX_CPUS: a cada uno, una pila de kernel nueva y
/// la dirección FÍSICA de secondary_entry (arrancan con el MMU apagado).
fn start_secondaries() {
    extern "C" {
        fn secondary_entry();
    }
    let entry_pa = (secondary_entry as usize as u64) & 0x0000_ffff_ffff_ffff;
    for cpu in 1..task::MAX_CPUS as u64 {
        let Some(stack_pa) = FRAMES.lock().alloc_contiguous(4) else {
            println!("[kernel] sin memoria para la pila del core {}", cpu);
            continue;
        };
        let stack_top = stack_pa + 4 * mm::PAGE_SIZE;
        let r = psci_cpu_on(cpu, entry_pa, stack_top);
        if r != 0 {
            println!("[kernel] core {} no disponible (PSCI {})", cpu, r);
        }
    }
}

/// Aquí aterriza cada core secundario, ya en la mitad alta y con pila.
#[no_mangle]
extern "C" fn secondary_main(cpu: u64) -> ! {
    trap::init(); // su VBAR
    gic::init_cpu(); // su cpu interface (banqueada)
    timer::init_cpu(); // su timer y su banco de la PPI 30
    bkl_acquire();
    println!("[kernel] core {} en marcha", cpu);
    bkl_release();
    task::idle_loop()
}

fn wfe_forever() -> ! {
    loop {
        unsafe { core::arch::asm!("wfe") };
    }
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    println!();
    println!("[kernel] *** PANIC ***");
    if let Some(loc) = info.location() {
        println!("[kernel] en {}:{}", loc.file(), loc.line());
    }
    println!("[kernel] {}", info.message());
    wfe_forever()
}

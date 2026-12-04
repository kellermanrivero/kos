//! El boot image: cómo nacen los agentes del sistema.
//!
//! El initramfs (un cpio que QEMU deja en RAM y anuncia en /chosen) trae
//! los binarios de los agentes bajo boot/. El kernel sabe el mínimo
//! imprescindible: parsear el cpio, cargar ELFs y crear agentes en sus
//! slots bien conocidos. Qué *significan* esos archivos ya es asunto del
//! espacio de usuario.

use crate::aspace::{AddrSpace, Perms};
use crate::{println, task};
use kernel::elf::{Elf, PF_W, PF_X};
use kernel::mm::{pa_to_va, PAGE_SIZE};
use kernel::{cpio, ustack};

/// Dónde ponemos la pila de cada agente/programa (crece hacia abajo).
pub const STACK_TOP: u64 = 0x8000_0000;
const STACK_PAGES: u64 = 128; // 512 KB: BFD recursa, coreutils apila (cap. 40)

/// El manifiesto: qué agente va en qué slot, y de qué archivo sale.
const MANIFEST: &[(&str, usize)] = &[
    ("boot/pea", kos_abi::agents::PEA as usize),
    ("boot/vfs", kos_abi::agents::VFS as usize),
    ("boot/tty", kos_abi::agents::TTY as usize),
    ("boot/ramfs", kos_abi::agents::RAMFS as usize),
    ("boot/silo", kos_abi::agents::SILO as usize),
    ("boot/blk", kos_abi::agents::BLK as usize),
    ("boot/ext2", kos_abi::agents::EXT2 as usize),
    ("boot/net", kos_abi::agents::NET as usize),
    ("boot/gdir", kos_abi::agents::GDIR as usize),
    ("boot/rng", kos_abi::agents::RNG as usize),
    ("boot/input", kos_abi::agents::INPUT as usize),
    ("boot/gpu", kos_abi::agents::GPU as usize),
    ("boot/ninep", kos_abi::agents::NINEP as usize),
];

/// Busca un dispositivo virtio concreto (2=blk, 1=net) entre los slots
/// virtio-mmio del DTB.
pub fn probe_virtio(hw: &kernel::hw::Hardware, device_id: u32) -> Option<(u64, u32)> {
    probe_virtio_nth(hw, device_id, 0)
}

/// Cuenta cuántos dispositivos virtio de este tipo hay.
pub fn count_virtio(hw: &kernel::hw::Hardware, device_id: u32) -> usize {
    let mut n = 0;
    while probe_virtio_nth(hw, device_id, n).is_some() {
        n += 1;
    }
    n
}

/// Como probe_virtio, pero la `nth` aparición (0, 1...): con dos discos
/// virtio-blk (cap. 29) ya no basta con "el primero que aparezca".
/// OJO (cicatriz del cap. 29): QEMU puebla los slots virtio-mmio en
/// orden INVERSO a la línea de comandos — el disco hd0 es el ÚLTIMO
/// slot, no el primero. Cuenta desde el final para mapear hdN.
pub fn probe_virtio_nth(
    hw: &kernel::hw::Hardware,
    device_id: u32,
    nth: usize,
) -> Option<(u64, u32)> {
    let mut seen = 0usize;
    for slot in hw.virtio_slots() {
        let base = pa_to_va(slot.base);
        // SAFETY: región MMIO anunciada por el DTB, mapeada como Device.
        let magic = unsafe { core::ptr::read_volatile(base as *const u32) };
        let device = unsafe { core::ptr::read_volatile((base + 8) as *const u32) };
        if magic == 0x7472_6976 && device == device_id {
            if seen == nth {
                return Some((slot.base, slot.irq));
            }
            seen += 1;
        }
    }
    None
}

/// Dónde ve el agente ramfs el initramfs dentro de su dominio.
const RAMFS_WIN: u64 = 0x1000_0000;

/// Construye un AddrSpace con los segmentos de un ELF + una pila.
/// Devuelve (aspace, entry, fin_de_imagen) o None si el ELF está mal.
///
/// Dos segmentos pueden compartir página (el .text RX y el .rodata R de
/// un binario pequeño suelen hacerlo): mapear por segmento pisaría la
/// página dos veces. Por eso primero se calcula la UNIÓN de permisos de
/// cada página, se mapea una sola vez, y después se vuelcan los datos.
pub fn build_image(elf_bytes: &[u8]) -> Option<(AddrSpace, u64, u64)> {
    use alloc::collections::BTreeMap;

    let elf = Elf::parse(elf_bytes).ok()?;
    let mut asp = AddrSpace::new();
    let mut image_end = 0u64;

    let mut pages: BTreeMap<u64, u32> = BTreeMap::new();
    for seg in elf.load_segments() {
        if seg.memsz == 0 {
            continue;
        }
        let start = seg.vaddr & !(PAGE_SIZE - 1);
        let end = (seg.vaddr + seg.memsz + PAGE_SIZE - 1) & !(PAGE_SIZE - 1);
        let mut p = start;
        while p < end {
            *pages.entry(p).or_insert(0) |= seg.flags;
            p += PAGE_SIZE;
        }
        image_end = image_end.max(seg.vaddr + seg.memsz);
    }

    for (&page, &flags) in &pages {
        let perms = if flags & PF_X != 0 {
            assert!(flags & PF_W == 0, "segmento W+X: no en esta casa");
            Perms::UserCode
        } else if flags & PF_W != 0 {
            Perms::UserData
        } else {
            Perms::UserRo
        };
        assert!(asp.alloc_map(page, PAGE_SIZE, perms), "sin marcos en el arranque");
    }

    for seg in elf.load_segments() {
        asp.write(seg.vaddr, elf.segment_data(&seg)?);
    }

    assert!(asp.alloc_map(STACK_TOP - STACK_PAGES * PAGE_SIZE, STACK_PAGES * PAGE_SIZE, Perms::UserData), "sin marcos en el arranque");

    // La sigpage: el trampolín de retorno de señal, idéntico y compartido
    // para todo el mundo (cap. 14). AArch64 no tiene SA_RESTORER — Linux
    // pone esto en el vdso; nosotros, en una pagina RO+X de 8 bytes útiles.
    asp.map(crate::aspace::SIGPAGE_VA, sigpage_pa(), Perms::UserCode);
    Some((asp, elf.entry, image_end))
}

/// El marco físico (único, global) de la sigpage, creado al primer uso:
///   mov x8, #139   (rt_sigreturn)
///   svc #0
pub fn sigpage_pa() -> u64 {
    use core::sync::atomic::{AtomicU64, Ordering};
    static PA: AtomicU64 = AtomicU64::new(0);
    let mut pa = PA.load(Ordering::Relaxed);
    if pa == 0 {
        pa = crate::FRAMES.lock().alloc().expect("sin marco para la sigpage");
        let p = pa_to_va(pa) as *mut u8;
        unsafe {
            core::ptr::write_bytes(p, 0, PAGE_SIZE as usize);
            // movz x8,#139 = 0xd2801168 ; svc #0 = 0xd4000001 (little-endian)
            let code: [u8; 8] = [0x68, 0x11, 0x80, 0xd2, 0x01, 0x00, 0x00, 0xd4];
            core::ptr::copy_nonoverlapping(code.as_ptr(), p, 8);
        }
        PA.store(pa, Ordering::Relaxed);
    }
    pa
}

/// Carga y arranca los agentes del sistema del manifiesto.
/// Al tty le llega la física de la UART en x0; al ramfs, su ventana al
/// initramfs en (x0, x1).
pub fn load_boot_agents(
    initrd: &[u8],
    uart_pa: u64,
    initrd_pa: u64,
    blk: Option<(u64, u32)>,
    blk2: Option<(u64, u32)>,
    net: Option<(u64, u32)>,
    rng: Option<(u64, u32)>,
    input: Option<(u64, u32)>,
    gpu: Option<(u64, u32)>,
    ninep: Option<(u64, u32)>,
) {
    for &(path, slot) in MANIFEST {
        // Sin el dispositivo virtio, su driver (y acompañantes) sobran.
        let is_disk = slot == kos_abi::agents::BLK as usize
            || slot == kos_abi::agents::EXT2 as usize;
        let is_net = slot == kos_abi::agents::NET as usize;
        // Los drivers "uno a uno" (cap. 33+): slot ↔ su virtio opcional.
        let dev = match slot {
            s if s == kos_abi::agents::NET as usize => Some(&net),
            s if s == kos_abi::agents::RNG as usize => Some(&rng),
            s if s == kos_abi::agents::INPUT as usize => Some(&input),
            s if s == kos_abi::agents::GPU as usize => Some(&gpu),
            s if s == kos_abi::agents::NINEP as usize => Some(&ninep),
            _ => None,
        };
        if (is_disk && blk.is_none()) || dev.map_or(false, |d| d.is_none()) {
            continue;
        }
        let Some(entry) = cpio::find(initrd, path) else {
            if is_disk || dev.is_some() {
                continue; // initramfs antiguo sin ese driver: seguir sin él
            }
            panic!("boot image sin {path}");
        };
        let (mut asp, entry_va, _) =
            build_image(entry.data).unwrap_or_else(|| panic!("{path}: ELF inválido"));

        let (mut x0, mut x1) = (0u64, 0u64);
        if slot == kos_abi::agents::TTY as usize {
            x0 = uart_pa;
        }
        if slot == kos_abi::agents::BLK as usize {
            let (base, irq) = blk.unwrap();
            x0 = base;
            x1 = irq as u64;
        }
        if let Some(d) = dev {
            let (base, irq) = d.unwrap();
            x0 = base;
            x1 = irq as u64;
        }
        if slot == kos_abi::agents::EXT2 as usize {
            // Desde el cap. 29 el ext2 es parametrizable: x0 = su driver.
            x0 = kos_abi::agents::BLK as u64;
        }
        if slot == kos_abi::agents::RAMFS as usize {
            // Mapear el cpio (solo lectura) en su dominio, sin copiarlo.
            let base = initrd_pa & !(PAGE_SIZE - 1);
            let end = (initrd_pa + initrd.len() as u64 + PAGE_SIZE - 1) & !(PAGE_SIZE - 1);
            let mut off = 0;
            while base + off < end {
                asp.map(RAMFS_WIN + off, base + off, Perms::UserRo);
                off += PAGE_SIZE;
            }
            x0 = RAMFS_WIN + (initrd_pa - base);
            x1 = initrd.len() as u64;
        }
        task::spawn_at(slot, asp, entry_va, STACK_TOP, x0, x1, 0, true);
        println!("[kernel] agente {} cargado de {} ({} bytes)", slot, path, entry.data.len());
    }

    // El segundo silo (cap. 30): otra instancia más del mismo binario;
    // x0 = 2 le dice que su almacén es silo2.store.
    if let Some(entry) = cpio::find(initrd, "boot/silo") {
        if let Some((asp, entry_va, _)) = build_image(entry.data) {
            task::spawn_at(
                kos_abi::agents::SILO2 as usize,
                asp,
                entry_va,
                STACK_TOP,
                2,
                0,
                0,
                true,
            );
            println!("[kernel] agente {} cargado de boot/silo (segundo silo)", kos_abi::agents::SILO2);
        }
    }

    // El segundo disco (cap. 29): los MISMOS binarios, otra instancia.
    // Esa es la gracia del modelo: un driver es un agente, y un agente
    // se instancia las veces que haga falta.
    if let Some((base, irq)) = blk2 {
        let pairs = [
            ("boot/blk", kos_abi::agents::BLK2 as usize, base, irq as u64),
            ("boot/ext2", kos_abi::agents::EXT2B as usize, kos_abi::agents::BLK2 as u64, 0),
        ];
        for (path, slot, x0, x1) in pairs {
            let Some(entry) = cpio::find(initrd, path) else { continue };
            let (asp, entry_va, _) =
                build_image(entry.data).unwrap_or_else(|| panic!("{path}: ELF inválido"));
            task::spawn_at(slot, asp, entry_va, STACK_TOP, x0, x1, 0, true);
            println!("[kernel] agente {} cargado de {} (segundo disco)", slot, path);
        }
    }
}

/// Carga un binario POSIX (musl estático) con su pila argc/argv/auxv.
pub fn spawn_posix(initrd: &[u8], path: &str, args: &[&str]) -> Option<task::AgentId> {
    let file = cpio::find(initrd, path)?;
    let (mut asp, entry, image_end) = build_image(file.data)?;

    // AT_PHDR para el musl estático (cap. 42): sin esto, init y sh
    // arrancan con el TLS a ceros y nadie se entera... hasta que un
    // `__thread int x = 23` jura que vale 0.
    let phdr = {
        let elf = Elf::parse(file.data).ok()?;
        let (phoff, phnum) = elf.phdr_info();
        let mut va = 0u64;
        for seg in elf.load_segments() {
            if seg.offset <= phoff && phoff < seg.offset + seg.filesz {
                va = seg.vaddr + (phoff - seg.offset);
                break;
            }
        }
        (va, phnum)
    };

    // La pila inicial que musl espera, con bytes "aleatorios" del timer.
    let seed = crate::cpu::read_sysreg!(cntpct_el0);
    let mut random = [0u8; 16];
    random[..8].copy_from_slice(&seed.to_le_bytes());
    random[8..].copy_from_slice(&(seed ^ 0xa5a5_a5a5_5a5a_5a5a).to_le_bytes());
    let (stack_img, sp) = ustack::build(args, &["TERM=vt100"], &random, STACK_TOP, phdr);
    asp.write(sp, &stack_img);

    let id = task::spawn(asp, entry, sp, 0, 0);
    // El heap POSIX (brk) empieza donde acaba la imagen, a página.
    let table = task::agents();
    table[id].as_mut().unwrap().brk = (image_end + PAGE_SIZE - 1) & !(PAGE_SIZE - 1);
    Some(id)
}

/// El initramfs según /chosen, visto por el mapa lineal del kernel.
pub fn initrd_slice(initrd: Option<(u64, u64)>) -> Option<&'static [u8]> {
    let (start, end) = initrd?;
    if end <= start {
        return None;
    }
    // SAFETY: rango físico válido anunciado por QEMU; reservado en frames.
    Some(unsafe {
        core::slice::from_raw_parts(pa_to_va(start) as *const u8, (end - start) as usize)
    })
}

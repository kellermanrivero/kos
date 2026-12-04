//! Lector de ELF64 estáticos para AArch64: lo justo para cargar agentes
//! y binarios musl. Sin relocaciones, sin dinámica: segmentos PT_LOAD,
//! el entry point, y nada más.

pub const PF_X: u32 = 1;
pub const PF_W: u32 = 2;
pub const PF_R: u32 = 4;

#[derive(Debug, Clone, Copy)]
pub struct Segment {
    /// Dónde quiere vivir en el espacio del agente.
    pub vaddr: u64,
    /// Offset de sus bytes dentro del archivo.
    pub offset: u64,
    /// Bytes que vienen del archivo...
    pub filesz: u64,
    /// ...y tamaño total en memoria (el resto es .bss: ceros).
    pub memsz: u64,
    /// PF_R | PF_W | PF_X.
    pub flags: u32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ElfError {
    BadMagic,
    NotExec64Aarch64,
    Truncated,
}

pub struct Elf<'a> {
    pub entry: u64,
    data: &'a [u8],
    phoff: usize,
    phnum: usize,
    phentsize: usize,
}

fn u16le(d: &[u8], o: usize) -> Option<u16> {
    Some(u16::from_le_bytes(d.get(o..o + 2)?.try_into().ok()?))
}
fn u32le(d: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_le_bytes(d.get(o..o + 4)?.try_into().ok()?))
}
fn u64le(d: &[u8], o: usize) -> Option<u64> {
    Some(u64::from_le_bytes(d.get(o..o + 8)?.try_into().ok()?))
}

impl<'a> Elf<'a> {
    pub fn parse(data: &'a [u8]) -> Result<Elf<'a>, ElfError> {
        if data.len() < 64 {
            return Err(ElfError::Truncated);
        }
        if &data[0..4] != b"\x7fELF" {
            return Err(ElfError::BadMagic);
        }
        // 64 bits, little-endian, tipo EXEC (2) o DYN-sin-interp no (v1),
        // máquina AArch64 (183).
        let is64 = data[4] == 2;
        let le = data[5] == 1;
        let etype = u16le(data, 16).ok_or(ElfError::Truncated)?;
        let machine = u16le(data, 18).ok_or(ElfError::Truncated)?;
        if !is64 || !le || etype != 2 || machine != 183 {
            return Err(ElfError::NotExec64Aarch64);
        }
        let entry = u64le(data, 24).ok_or(ElfError::Truncated)?;
        let phoff = u64le(data, 32).ok_or(ElfError::Truncated)? as usize;
        let phentsize = u16le(data, 54).ok_or(ElfError::Truncated)? as usize;
        let phnum = u16le(data, 56).ok_or(ElfError::Truncated)? as usize;
        if phoff + phnum * phentsize > data.len() {
            return Err(ElfError::Truncated);
        }
        Ok(Elf { entry, data, phoff, phnum, phentsize })
    }

    /// Los segmentos PT_LOAD, en orden de aparición.
    /// (e_phoff, e_phnum): para que el cargador publique AT_PHDR —
    /// el musl estático localiza su PT_TLS con eso (cap. 42).
    pub fn phdr_info(&self) -> (u64, u64) {
        (self.phoff as u64, self.phnum as u64)
    }

    pub fn load_segments(&self) -> impl Iterator<Item = Segment> + '_ {
        (0..self.phnum).filter_map(move |i| {
            let o = self.phoff + i * self.phentsize;
            let ptype = u32le(self.data, o)?;
            if ptype != 1 {
                return None; // solo PT_LOAD
            }
            Some(Segment {
                flags: u32le(self.data, o + 4)?,
                offset: u64le(self.data, o + 8)?,
                vaddr: u64le(self.data, o + 16)?,
                filesz: u64le(self.data, o + 32)?,
                memsz: u64le(self.data, o + 40)?,
            })
        })
    }

    /// Los bytes de archivo de un segmento.
    pub fn segment_data(&self, seg: &Segment) -> Option<&'a [u8]> {
        self.data.get(seg.offset as usize..(seg.offset + seg.filesz) as usize)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ELF64 mínimo construido a mano: un PT_LOAD con 8 bytes de código.
    fn tiny_elf() -> Vec<u8> {
        let mut f = vec![0u8; 64 + 56 + 8];
        f[0..4].copy_from_slice(b"\x7fELF");
        f[4] = 2; // 64-bit
        f[5] = 1; // little-endian
        f[16..18].copy_from_slice(&2u16.to_le_bytes()); // EXEC
        f[18..20].copy_from_slice(&183u16.to_le_bytes()); // AArch64
        f[24..32].copy_from_slice(&0x40_0000u64.to_le_bytes()); // entry
        f[32..40].copy_from_slice(&64u64.to_le_bytes()); // phoff
        f[54..56].copy_from_slice(&56u16.to_le_bytes()); // phentsize
        f[56..58].copy_from_slice(&1u16.to_le_bytes()); // phnum
        // Program header en offset 64:
        f[64..68].copy_from_slice(&1u32.to_le_bytes()); // PT_LOAD
        f[68..72].copy_from_slice(&(PF_R | PF_X).to_le_bytes());
        f[72..80].copy_from_slice(&120u64.to_le_bytes()); // offset
        f[80..88].copy_from_slice(&0x40_0000u64.to_le_bytes()); // vaddr
        f[96..104].copy_from_slice(&8u64.to_le_bytes()); // filesz
        f[104..112].copy_from_slice(&16u64.to_le_bytes()); // memsz (8 de bss)
        f[120..128].copy_from_slice(&0xD4000001_D503201Fu64.to_le_bytes());
        f
    }

    #[test]
    fn parses_tiny_elf() {
        let f = tiny_elf();
        let elf = Elf::parse(&f).unwrap();
        assert_eq!(elf.entry, 0x40_0000);
        let segs: Vec<_> = elf.load_segments().collect();
        assert_eq!(segs.len(), 1);
        assert_eq!(segs[0].vaddr, 0x40_0000);
        assert_eq!(segs[0].filesz, 8);
        assert_eq!(segs[0].memsz, 16);
        assert_eq!(elf.segment_data(&segs[0]).unwrap().len(), 8);
    }

    #[test]
    fn rejects_non_elf() {
        assert!(matches!(Elf::parse(b"MZ un exe de windows, no"), Err(ElfError::Truncated)));
        let mut f = tiny_elf();
        f[18] = 0x3e; // x86_64
        assert!(matches!(Elf::parse(&f), Err(ElfError::NotExec64Aarch64)));
    }
}

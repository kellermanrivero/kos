//! Parser de solo lectura del Flattened Device Tree (FDT / DTB).
//!
//! El DTB que nos deja QEMU describe todo el hardware de la máquina. Sus
//! valores son big-endian; este parser los convierte *al leerlos*, sin tocar
//! el blob — a diferencia del Stage0 en C, que "arreglaba" el endianness
//! mutando el árbol in situ y lo dejaba inservible para una segunda pasada.
//!
//! Sin heap: todo son slices prestados del blob (`&'a [u8]`), así que el
//! módulo funciona antes de que exista un allocator y se testea en el host.

const FDT_MAGIC: u32 = 0xd00d_feed;

const FDT_BEGIN_NODE: u32 = 0x1;
const FDT_END_NODE: u32 = 0x2;
const FDT_PROP: u32 = 0x3;
const FDT_NOP: u32 = 0x4;
const FDT_END: u32 = 0x9;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FdtError {
    /// El magic no es 0xd00dfeed: eso no es un DTB.
    BadMagic,
    /// El blob dice ser más grande que lo que tenemos, o los offsets se salen.
    Truncated,
    /// Versión anterior a la 16 (nunca con QEMU; por completitud).
    UnsupportedVersion,
}

#[inline]
fn be32(data: &[u8], off: usize) -> Option<u32> {
    let b = data.get(off..off + 4)?;
    Some(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

#[inline]
fn be64(data: &[u8], off: usize) -> Option<u64> {
    let hi = be32(data, off)? as u64;
    let lo = be32(data, off + 4)? as u64;
    Some(hi << 32 | lo)
}

#[inline]
fn align4(x: usize) -> usize {
    (x + 3) & !3
}

/// Lee la cadena NUL-terminada que empieza en `off`.
fn cstr(data: &[u8], off: usize) -> Option<&str> {
    let tail = data.get(off..)?;
    let len = tail.iter().position(|&b| b == 0)?;
    core::str::from_utf8(&tail[..len]).ok()
}

/// Un Device Tree aplanado, listo para recorrer. Copiable y barato: solo
/// guarda el slice del blob y los offsets del header.
#[derive(Clone, Copy)]
pub struct Fdt<'a> {
    data: &'a [u8],
    off_struct: usize,
    size_struct: usize,
    off_strings: usize,
    off_rsvmap: usize,
}

impl<'a> Fdt<'a> {
    pub fn new(data: &'a [u8]) -> Result<Fdt<'a>, FdtError> {
        if be32(data, 0).ok_or(FdtError::Truncated)? != FDT_MAGIC {
            return Err(FdtError::BadMagic);
        }
        let totalsize = be32(data, 4).ok_or(FdtError::Truncated)? as usize;
        if totalsize > data.len() {
            return Err(FdtError::Truncated);
        }
        let off_struct = be32(data, 8).ok_or(FdtError::Truncated)? as usize;
        let off_strings = be32(data, 12).ok_or(FdtError::Truncated)? as usize;
        let off_rsvmap = be32(data, 16).ok_or(FdtError::Truncated)? as usize;
        let version = be32(data, 20).ok_or(FdtError::Truncated)?;
        let size_struct = be32(data, 36).ok_or(FdtError::Truncated)? as usize;
        if version < 16 {
            return Err(FdtError::UnsupportedVersion);
        }
        if off_struct + size_struct > totalsize || off_strings > totalsize {
            return Err(FdtError::Truncated);
        }
        Ok(Fdt { data: &data[..totalsize], off_struct, size_struct, off_strings, off_rsvmap })
    }

    /// Construye el parser desde el puntero crudo que llegó en `x0`.
    ///
    /// # Safety
    /// `ptr` debe apuntar a un DTB válido y accesible durante toda la vida
    /// del kernel (QEMU lo deja en RAM y nadie lo libera jamás).
    pub unsafe fn from_raw(ptr: *const u8) -> Result<Fdt<'static>, FdtError> {
        let header = core::slice::from_raw_parts(ptr, 8);
        if be32(header, 0) != Some(FDT_MAGIC) {
            return Err(FdtError::BadMagic);
        }
        let totalsize = be32(header, 4).unwrap() as usize;
        Fdt::new(core::slice::from_raw_parts(ptr, totalsize))
    }

    pub fn total_size(&self) -> usize {
        self.data.len()
    }

    fn struct_block(&self) -> &'a [u8] {
        &self.data[self.off_struct..self.off_struct + self.size_struct]
    }

    /// Nombre de propiedad: vive en el bloque de strings.
    fn prop_name(&self, nameoff: usize) -> Option<&'a str> {
        cstr(self.data, self.off_strings + nameoff)
    }

    /// Regiones del memory reservation block (pares dirección/tamaño,
    /// terminados por una entrada 0/0).
    pub fn reserved_regions(&self) -> impl Iterator<Item = (u64, u64)> + 'a {
        let data = self.data;
        let mut off = self.off_rsvmap;
        core::iter::from_fn(move || {
            let addr = be64(data, off)?;
            let size = be64(data, off + 8)?;
            off += 16;
            if addr == 0 && size == 0 {
                None
            } else {
                Some((addr, size))
            }
        })
    }

    /// Recorrido en profundidad de todos los nodos del árbol.
    pub fn nodes(&self) -> NodeIter<'a> {
        NodeIter { fdt: *self, pos: 0, depth: 0, done: false }
    }

    /// El nodo raíz (nombre vacío, profundidad 0).
    pub fn root(&self) -> Option<Node<'a>> {
        self.nodes().next()
    }
}

/// Un nodo del árbol. `depth` 0 es la raíz; los hijos de la raíz (memoria,
/// UART, virtio...) tienen `depth` 1.
#[derive(Clone, Copy)]
pub struct Node<'a> {
    pub name: &'a str,
    pub depth: usize,
    fdt: Fdt<'a>,
    /// Offset (en el struct block) del primer token tras el nombre.
    body: usize,
}

impl<'a> Node<'a> {
    /// Nombre sin la unidad de dirección: `virtio_mmio@a000000` → `virtio_mmio`.
    pub fn base_name(&self) -> &'a str {
        self.name.split('@').next().unwrap_or(self.name)
    }

    pub fn properties(&self) -> PropIter<'a> {
        PropIter { fdt: self.fdt, pos: self.body }
    }

    pub fn prop(&self, name: &str) -> Option<Prop<'a>> {
        self.properties().find(|p| p.name == name)
    }

    /// ¿La lista `compatible` incluye esta cadena?
    pub fn is_compatible(&self, what: &str) -> bool {
        self.prop("compatible")
            .map(|p| p.strings().any(|s| s == what))
            .unwrap_or(false)
    }
}

/// Una propiedad: nombre + bytes crudos, con descodificadores a demanda.
#[derive(Clone, Copy)]
pub struct Prop<'a> {
    pub name: &'a str,
    pub value: &'a [u8],
}

impl<'a> Prop<'a> {
    pub fn as_u32(&self) -> Option<u32> {
        be32(self.value, 0)
    }

    pub fn as_u64(&self) -> Option<u64> {
        match self.value.len() {
            4 => self.as_u32().map(u64::from),
            8 => be64(self.value, 0),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&'a str> {
        cstr(self.value, 0)
    }

    /// Las propiedades tipo lista son cadenas NUL-terminadas concatenadas.
    pub fn strings(&self) -> impl Iterator<Item = &'a str> + 'a {
        let mut rest = self.value;
        core::iter::from_fn(move || {
            if rest.is_empty() {
                return None;
            }
            let len = rest.iter().position(|&b| b == 0)?;
            let s = core::str::from_utf8(&rest[..len]).ok()?;
            rest = &rest[len + 1..];
            Some(s)
        })
    }

    /// Lee la celda `idx` de `cells` celdas de 32 bits (para `reg` y compañía).
    fn cell(&self, idx: usize, cells: usize) -> Option<u64> {
        match cells {
            1 => be32(self.value, idx * 4).map(u64::from),
            2 => be64(self.value, idx * 4),
            _ => None,
        }
    }

    /// Itera las entradas (dirección, tamaño) de una propiedad `reg`,
    /// según los #address-cells/#size-cells del nodo padre.
    pub fn reg_entries(
        &self,
        addr_cells: usize,
        size_cells: usize,
    ) -> impl Iterator<Item = (u64, u64)> + '_ {
        let stride = addr_cells + size_cells;
        let total = self.value.len() / 4;
        let mut idx = 0;
        core::iter::from_fn(move || {
            if idx + stride > total {
                return None;
            }
            let addr = self.cell(idx, addr_cells)?;
            let size = if size_cells == 0 { 0 } else { self.cell(idx + addr_cells, size_cells)? };
            idx += stride;
            Some((addr, size))
        })
    }
}

pub struct NodeIter<'a> {
    fdt: Fdt<'a>,
    pos: usize,
    depth: usize,
    done: bool,
}

impl<'a> Iterator for NodeIter<'a> {
    type Item = Node<'a>;

    fn next(&mut self) -> Option<Node<'a>> {
        if self.done {
            return None;
        }
        let block = self.fdt.struct_block();
        loop {
            let token = be32(block, self.pos)?;
            match token {
                FDT_BEGIN_NODE => {
                    let name = cstr(block, self.pos + 4)?;
                    let body = align4(self.pos + 4 + name.len() + 1);
                    let node = Node { name, depth: self.depth, fdt: self.fdt, body };
                    self.pos = body;
                    self.depth += 1;
                    return Some(node);
                }
                FDT_END_NODE => {
                    self.depth = self.depth.saturating_sub(1);
                    self.pos += 4;
                }
                FDT_PROP => {
                    let len = be32(block, self.pos + 4)? as usize;
                    self.pos = align4(self.pos + 12 + len);
                }
                FDT_NOP => self.pos += 4,
                FDT_END => {
                    self.done = true;
                    return None;
                }
                _ => {
                    // Token desconocido: árbol corrupto; mejor parar aquí.
                    self.done = true;
                    return None;
                }
            }
        }
    }
}

pub struct PropIter<'a> {
    fdt: Fdt<'a>,
    pos: usize,
}

impl<'a> Iterator for PropIter<'a> {
    type Item = Prop<'a>;

    fn next(&mut self) -> Option<Prop<'a>> {
        let block = self.fdt.struct_block();
        loop {
            match be32(block, self.pos)? {
                FDT_PROP => {
                    let len = be32(block, self.pos + 4)? as usize;
                    let nameoff = be32(block, self.pos + 8)? as usize;
                    let name = self.fdt.prop_name(nameoff)?;
                    let value = block.get(self.pos + 12..self.pos + 12 + len)?;
                    self.pos = align4(self.pos + 12 + len);
                    return Some(Prop { name, value });
                }
                FDT_NOP => self.pos += 4,
                // Las propiedades van siempre antes que los hijos: cualquier
                // otro token significa que este nodo ya no tiene más.
                _ => return None,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VIRT_DTB: &[u8] = include_bytes!("../../testdata/virt.dtb");

    fn fdt() -> Fdt<'static> {
        Fdt::new(VIRT_DTB).expect("DTB de prueba válido")
    }

    #[test]
    fn rejects_garbage() {
        assert!(matches!(Fdt::new(b"no soy un dtb en absoluto...."), Err(FdtError::BadMagic)));
    }

    #[test]
    fn parses_header() {
        assert_eq!(fdt().total_size(), VIRT_DTB.len());
    }

    #[test]
    fn root_is_first_and_compatible() {
        let root = fdt().root().unwrap();
        assert_eq!(root.name, "");
        assert_eq!(root.depth, 0);
        assert!(root.is_compatible("linux,dummy-virt"));
    }

    #[test]
    fn finds_memory_node() {
        let f = fdt();
        let mem = f.nodes().find(|n| n.base_name() == "memory").unwrap();
        let reg = mem.prop("reg").unwrap();
        let (base, size) = reg.reg_entries(2, 2).next().unwrap();
        assert_eq!(base, 0x4000_0000);
        assert_eq!(size, 512 * 1024 * 1024);
    }

    #[test]
    fn finds_uart_by_compatible() {
        let f = fdt();
        let uart = f.nodes().find(|n| n.is_compatible("arm,pl011")).unwrap();
        let (base, _) = uart.prop("reg").unwrap().reg_entries(2, 2).next().unwrap();
        assert_eq!(base, 0x0900_0000);
    }

    #[test]
    fn counts_virtio_mmio_devices() {
        let n = fdt().nodes().filter(|n| n.is_compatible("virtio,mmio")).count();
        assert_eq!(n, 32); // la máquina virt trae 32 slots virtio-mmio
    }

    #[test]
    fn string_lists_iterate() {
        let f = fdt();
        let gic = f.nodes().find(|n| n.base_name() == "intc").unwrap();
        let compat = gic.prop("compatible").unwrap();
        assert!(compat.strings().any(|s| s == "arm,cortex-a15-gic"));
    }
}

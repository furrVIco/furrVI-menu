//! The PE32+ reading and writing the patcher needs. Every read is bounds-checked and returns an
//! error rather than panicking: the input is a file from the user's disk.

use std::fmt;

/// A patcher error, as text for the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error(pub String);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

pub fn fail<T>(msg: impl Into<String>) -> Result<T> {
    Err(Error(msg.into()))
}

fn read<const N: usize>(b: &[u8], at: usize) -> Result<[u8; N]> {
    b.get(at..at.saturating_add(N))
        .and_then(|s| s.try_into().ok())
        .ok_or_else(|| Error(format!("read past the end of the file at {at:#x}")))
}
pub fn u16_at(b: &[u8], at: usize) -> Result<u16> {
    read(b, at).map(u16::from_le_bytes)
}
pub fn u32_at(b: &[u8], at: usize) -> Result<u32> {
    read(b, at).map(u32::from_le_bytes)
}
pub fn u64_at(b: &[u8], at: usize) -> Result<u64> {
    read(b, at).map(u64::from_le_bytes)
}
pub fn put_u16(b: &mut [u8], at: usize, v: u16) {
    b[at..at + 2].copy_from_slice(&v.to_le_bytes());
}
pub fn put_u32(b: &mut [u8], at: usize, v: u32) {
    b[at..at + 4].copy_from_slice(&v.to_le_bytes());
}
pub fn put_u64(b: &mut [u8], at: usize, v: u64) {
    b[at..at + 8].copy_from_slice(&v.to_le_bytes());
}

pub fn align_up(v: u32, a: u32) -> u32 {
    v.div_ceil(a) * a
}

/// Data directory indices.
pub mod dir {
    pub const EXPORT: usize = 0;
    pub const IMPORT: usize = 1;
    pub const EXCEPTION: usize = 3;
    pub const SECURITY: usize = 4;
    pub const BASERELOC: usize = 5;
    pub const TLS: usize = 9;
}

/// Base relocation types the patcher handles.
pub const REL_ABSOLUTE: u16 = 0;
pub const REL_DIR64: u16 = 10;

#[derive(Debug, Clone)]
pub struct Section {
    pub name: [u8; 8],
    pub virtual_size: u32,
    pub virtual_address: u32,
    pub raw_size: u32,
    pub raw_offset: u32,
    pub characteristics: u32,
}

impl Section {
    pub fn name(&self) -> String {
        String::from_utf8_lossy(&self.name).trim_end_matches('\0').to_string()
    }

    /// Bytes of the section backed by the file.
    fn file_len(&self) -> u32 {
        self.raw_size.min(self.virtual_size.max(self.raw_size))
    }

    pub fn contains(&self, rva: u32) -> bool {
        rva >= self.virtual_address && rva < self.virtual_address + self.virtual_size.max(self.raw_size)
    }
}

/// Parsed PE32+ headers (the data stays in the caller's buffer).
#[derive(Debug, Clone)]
pub struct Pe {
    /// File offset of the `PE\0\0` signature.
    pub nt: usize,
    /// File offset of the optional header.
    pub opt: usize,
    pub machine: u16,
    pub timestamp: u32,
    pub entry: u32,
    pub image_base: u64,
    pub section_alignment: u32,
    pub file_alignment: u32,
    pub size_of_image: u32,
    pub size_of_headers: u32,
    pub dir_count: u32,
    /// File offset of the section table.
    pub section_table: usize,
    pub sections: Vec<Section>,
}

pub const MACHINE_AMD64: u16 = 0x8664;

impl Pe {
    pub fn parse(b: &[u8]) -> Result<Self> {
        if u16_at(b, 0)? != 0x5A4D {
            return fail("not an executable (no MZ header)");
        }
        let nt = u32_at(b, 0x3C)? as usize;
        if u32_at(b, nt)? != 0x0000_4550 {
            return fail("not a PE file");
        }
        let section_count = u16_at(b, nt + 6)? as usize;
        let opt = nt + 24;
        if u16_at(b, opt)? != 0x20B {
            return fail("not a 64-bit (PE32+) image");
        }
        let section_table = opt + u16_at(b, nt + 20)? as usize;
        let sections = (0..section_count)
            .map(|i| {
                let h = section_table + 40 * i;
                Ok(Section {
                    name: read(b, h)?,
                    virtual_size: u32_at(b, h + 8)?,
                    virtual_address: u32_at(b, h + 12)?,
                    raw_size: u32_at(b, h + 16)?,
                    raw_offset: u32_at(b, h + 20)?,
                    characteristics: u32_at(b, h + 36)?,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(Self {
            nt,
            opt,
            machine: u16_at(b, nt + 4)?,
            timestamp: u32_at(b, nt + 8)?,
            entry: u32_at(b, opt + 16)?,
            image_base: u64_at(b, opt + 24)?,
            section_alignment: u32_at(b, opt + 32)?,
            file_alignment: u32_at(b, opt + 36)?,
            size_of_image: u32_at(b, opt + 56)?,
            size_of_headers: u32_at(b, opt + 60)?,
            dir_count: u32_at(b, opt + 108)?,
            section_table,
            sections,
        })
    }

    /// File offset of a data directory entry.
    pub fn dir_entry(&self, i: usize) -> usize {
        self.opt + 112 + 8 * i
    }

    /// `(rva, size)` of a data directory (zero if absent).
    pub fn dir(&self, b: &[u8], i: usize) -> Result<(u32, u32)> {
        if i as u32 >= self.dir_count {
            return Ok((0, 0));
        }
        let e = self.dir_entry(i);
        Ok((u32_at(b, e)?, u32_at(b, e + 4)?))
    }

    /// File offset of an RVA backed by file data.
    pub fn offset(&self, rva: u32) -> Result<usize> {
        if rva < self.size_of_headers {
            return Ok(rva as usize);
        }
        self.sections
            .iter()
            .find(|s| rva >= s.virtual_address && rva < s.virtual_address + s.file_len())
            .map(|s| (s.raw_offset + (rva - s.virtual_address)) as usize)
            .ok_or_else(|| Error(format!("RVA {rva:#x} is not backed by file data")))
    }

    /// `len` bytes at an RVA.
    pub fn bytes<'a>(&self, b: &'a [u8], rva: u32, len: usize) -> Result<&'a [u8]> {
        let o = self.offset(rva)?;
        b.get(o..o + len)
            .ok_or_else(|| Error(format!("RVA {rva:#x}+{len:#x} runs past the end of the file")))
    }

    /// A NUL-terminated string at an RVA.
    pub fn cstr(&self, b: &[u8], rva: u32) -> Result<String> {
        let o = self.offset(rva)?;
        let rest = b.get(o..).unwrap_or(&[]);
        let n = rest
            .iter()
            .take(4096)
            .position(|&c| c == 0)
            .ok_or_else(|| Error(format!("unterminated string at RVA {rva:#x}")))?;
        Ok(String::from_utf8_lossy(&rest[..n]).into_owned())
    }

    /// The image as the loader maps it: headers and sections at their RVAs.
    pub fn map(&self, b: &[u8]) -> Result<Vec<u8>> {
        let mut img = vec![0u8; self.size_of_image as usize];
        let h = (self.size_of_headers as usize).min(b.len()).min(img.len());
        img[..h].copy_from_slice(&b[..h]);
        for s in &self.sections {
            let n = s.file_len() as usize;
            let src = b
                .get(s.raw_offset as usize..s.raw_offset as usize + n)
                .ok_or_else(|| Error(format!("section {} runs past the end of the file", s.name())))?;
            let dst = img
                .get_mut(s.virtual_address as usize..s.virtual_address as usize + n)
                .ok_or_else(|| Error(format!("section {} lies outside the image", s.name())))?;
            dst.copy_from_slice(src);
        }
        Ok(img)
    }

    /// `(name, rva)` of every named export.
    pub fn exports(&self, b: &[u8]) -> Result<Vec<(String, u32)>> {
        let (rva, size) = self.dir(b, dir::EXPORT)?;
        if rva == 0 || size == 0 {
            return Ok(Vec::new());
        }
        let d = self.offset(rva)?;
        let names = self.offset(u32_at(b, d + 32)?)?;
        let ordinals = self.offset(u32_at(b, d + 36)?)?;
        let functions = self.offset(u32_at(b, d + 28)?)?;
        (0..u32_at(b, d + 24)? as usize)
            .map(|i| {
                let name = self.cstr(b, u32_at(b, names + 4 * i)?)?;
                let ord = u16_at(b, ordinals + 2 * i)? as usize;
                Ok((name, u32_at(b, functions + 4 * ord)?))
            })
            .collect()
    }

    /// Every import as `(dll, function, IAT slot RVA)`; by-ordinal imports are named `#n`.
    pub fn imports(&self, b: &[u8]) -> Result<Vec<(String, String, u32)>> {
        let (rva, _) = self.dir(b, dir::IMPORT)?;
        let mut out = Vec::new();
        if rva == 0 {
            return Ok(out);
        }
        let mut d = self.offset(rva)?;
        loop {
            let (lookup, name, iat) = (u32_at(b, d)?, u32_at(b, d + 12)?, u32_at(b, d + 16)?);
            if lookup == 0 && name == 0 && iat == 0 {
                return Ok(out);
            }
            let dll = self.cstr(b, name)?;
            let mut t = self.offset(if lookup != 0 { lookup } else { iat })?;
            for i in 0u32.. {
                let e = u64_at(b, t)?;
                if e == 0 {
                    break;
                }
                let f = if e >> 63 != 0 {
                    format!("#{}", e & 0xFFFF)
                } else {
                    self.cstr(b, e as u32 + 2)?
                };
                out.push((dll.clone(), f, iat + 8 * i));
                t += 8;
            }
            d += 20;
        }
    }

    /// `(rva, type)` of every base relocation entry.
    pub fn relocs(&self, b: &[u8]) -> Result<Vec<(u32, u16)>> {
        let (rva, size) = self.dir(b, dir::BASERELOC)?;
        let mut out = Vec::new();
        if rva == 0 || size == 0 {
            return Ok(out);
        }
        let start = self.offset(rva)?;
        let end = start + size as usize;
        let mut o = start;
        while o + 8 <= end {
            let page = u32_at(b, o)?;
            let block = u32_at(b, o + 4)? as usize;
            if block < 8 || o + block > end {
                return fail("malformed base relocation block");
            }
            for k in 0..(block - 8) / 2 {
                let e = u16_at(b, o + 8 + 2 * k)?;
                out.push((page + (e & 0xFFF) as u32, e >> 12));
            }
            o += block;
        }
        Ok(out)
    }
}

/// Base relocation blocks with a DIR64 entry for each RVA.
pub fn encode_relocs(mut rvas: Vec<u32>) -> Vec<u8> {
    rvas.sort_unstable();
    rvas.dedup();
    let mut out = Vec::new();
    for page_rvas in rvas.chunk_by(|a, b| a & !0xFFF == b & !0xFFF) {
        let start = out.len();
        out.extend_from_slice(&(page_rvas[0] & !0xFFF).to_le_bytes());
        out.extend_from_slice(&[0; 4]);
        for r in page_rvas {
            out.extend_from_slice(&((REL_DIR64 << 12) | (r & 0xFFF) as u16).to_le_bytes());
        }
        if page_rvas.len() % 2 == 1 {
            out.extend_from_slice(&REL_ABSOLUTE.to_le_bytes()); // pad the block to 4 bytes
        }
        let size = (out.len() - start) as u32;
        put_u32(&mut out, start + 4, size);
    }
    out
}

/// The PE checksum (`CheckSumMappedFile`'s algorithm), with the checksum field itself read as zero.
pub fn checksum(b: &[u8], field: usize) -> u32 {
    let mut sum: u64 = 0;
    for (i, pair) in b.chunks(2).enumerate() {
        let at = 2 * i;
        let w = if at == field || at == field + 2 {
            0
        } else if pair.len() == 2 {
            u16::from_le_bytes([pair[0], pair[1]]) as u64
        } else {
            pair[0] as u64
        };
        sum += w;
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    sum = (sum & 0xFFFF) + (sum >> 16);
    (sum as u32).wrapping_add(b.len() as u32)
}

/// Hex bytes, for messages.
pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect::<Vec<_>>().join(" ")
}

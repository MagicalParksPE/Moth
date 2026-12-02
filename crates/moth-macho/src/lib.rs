//! `moth-macho` — just enough thin-Mach-O (arm64) reading and editing for the
//! Moth patcher.
//!
//! Scope on purpose: parse the header and load commands of a 64-bit
//! little-endian thin Mach-O, list the dylibs it loads, and inject a new
//! `LC_LOAD_WEAK_DYLIB` into the existing load-command padding **without
//! changing the file size** (the same shape of edit a working Phoenix mod
//! uses to bring in its runtime). Fat/universal binaries are rejected with a
//! clear error; Discord's Phoenix binaries are thin arm64.

pub const MH_MAGIC_64: u32 = 0xfeed_facf;
pub const FAT_MAGIC: u32 = 0xcafe_babe;
pub const FAT_MAGIC_CIGAM: u32 = 0xbebafeca;

pub const LC_REQ_DYLD: u32 = 0x8000_0000;
pub const LC_SEGMENT_64: u32 = 0x19;
pub const LC_LOAD_DYLIB: u32 = 0x0c;
pub const LC_LOAD_WEAK_DYLIB: u32 = 0x18 | LC_REQ_DYLD;

const HEADER_SIZE: usize = 32; // mach_header_64
const SEG64_SECTIONS_OFFSET: usize = 72; // sections follow segment_command_64
const SECTION64_SIZE: usize = 80;
const SECTION64_OFFSET_FIELD: usize = 48; // `offset` (u32) within section_64

#[derive(thiserror::Error, Debug)]
pub enum MachoError {
    #[error("not a 64-bit little-endian thin Mach-O (magic {0:#010x})")]
    NotThin64(u32),
    #[error("fat/universal binary is not supported; extract the arm64 slice first")]
    FatUnsupported,
    #[error("file truncated while reading {0}")]
    Truncated(&'static str),
    #[error("no room in the load-command padding for a {needed}-byte command (have {have})")]
    NoHeadroom { needed: usize, have: usize },
    #[error("refusing to write: {0}")]
    Refused(&'static str),
}

#[derive(Clone, Debug)]
pub struct Dylib {
    pub weak: bool,
    pub name: String,
}

#[derive(Clone, Debug)]
pub struct Segment {
    pub name: String,
    pub vmaddr: u64,
    pub vmsize: u64,
    pub fileoff: u64,
    pub filesize: u64,
}

#[derive(Clone, Debug)]
pub struct MachO {
    pub ncmds: u32,
    pub sizeofcmds: u32,
    /// Lowest non-zero section file offset: the end of usable header padding.
    pub first_section_offset: u64,
    pub dylibs: Vec<Dylib>,
    pub segments: Vec<Segment>,
}

fn rd_u32(b: &[u8], at: usize) -> Result<u32, MachoError> {
    b.get(at..at + 4)
        .map(|s| u32::from_le_bytes(s.try_into().unwrap()))
        .ok_or(MachoError::Truncated("u32"))
}

fn rd_u64(b: &[u8], at: usize) -> Result<u64, MachoError> {
    b.get(at..at + 8)
        .map(|s| u64::from_le_bytes(s.try_into().unwrap()))
        .ok_or(MachoError::Truncated("u64"))
}

/// Read a NUL-padded fixed-width C string (e.g. a 16-byte segname).
fn rd_cstr(b: &[u8], at: usize, max: usize) -> String {
    let raw = b.get(at..at + max).unwrap_or(&[]);
    let end = raw.iter().position(|&c| c == 0).unwrap_or(raw.len());
    String::from_utf8_lossy(&raw[..end]).into_owned()
}

/// Parse the header, load commands and dylib list of a thin arm64 Mach-O.
pub fn parse(bytes: &[u8]) -> Result<MachO, MachoError> {
    let magic = rd_u32(bytes, 0)?;
    if magic == FAT_MAGIC || magic == FAT_MAGIC_CIGAM {
        return Err(MachoError::FatUnsupported);
    }
    if magic != MH_MAGIC_64 {
        return Err(MachoError::NotThin64(magic));
    }
    let ncmds = rd_u32(bytes, 16)?;
    let sizeofcmds = rd_u32(bytes, 20)?;

    let mut dylibs = Vec::new();
    let mut segments = Vec::new();
    let mut first_section_offset = u64::MAX;
    let mut cursor = HEADER_SIZE;
    for _ in 0..ncmds {
        let cmd = rd_u32(bytes, cursor)?;
        let cmdsize = rd_u32(bytes, cursor + 4)? as usize;
        if cmdsize < 8 || cursor + cmdsize > bytes.len() {
            return Err(MachoError::Truncated("load command"));
        }
        match cmd {
            LC_LOAD_DYLIB | LC_LOAD_WEAK_DYLIB => {
                let name_off = rd_u32(bytes, cursor + 8)? as usize;
                let start = cursor + name_off;
                let end = cursor + cmdsize;
                let raw = &bytes[start..end];
                let name = raw.iter().position(|&c| c == 0).map_or_else(
                    || String::from_utf8_lossy(raw).into_owned(),
                    |n| String::from_utf8_lossy(&raw[..n]).into_owned(),
                );
                dylibs.push(Dylib {
                    weak: cmd == LC_LOAD_WEAK_DYLIB,
                    name,
                });
            }
            LC_SEGMENT_64 => {
                segments.push(Segment {
                    name: rd_cstr(bytes, cursor + 8, 16),
                    vmaddr: rd_u64(bytes, cursor + 24)?,
                    vmsize: rd_u64(bytes, cursor + 32)?,
                    fileoff: rd_u64(bytes, cursor + 40)?,
                    filesize: rd_u64(bytes, cursor + 48)?,
                });
                let nsects = rd_u32(bytes, cursor + 64)?;
                for i in 0..nsects as usize {
                    let sec = cursor + SEG64_SECTIONS_OFFSET + i * SECTION64_SIZE;
                    let off = rd_u32(bytes, sec + SECTION64_OFFSET_FIELD)? as u64;
                    if off != 0 && off < first_section_offset {
                        first_section_offset = off;
                    }
                }
            }
            _ => {}
        }
        cursor += cmdsize;
    }
    if first_section_offset == u64::MAX {
        // No section offsets (unusual): fall back to the end of the load cmds.
        first_section_offset = (HEADER_SIZE as u64) + u64::from(sizeofcmds);
    }
    Ok(MachO {
        ncmds,
        sizeofcmds,
        first_section_offset,
        dylibs,
        segments,
    })
}

/// Bytes a `LC_LOAD_WEAK_DYLIB` command for `name` will occupy (8-aligned).
#[must_use]
pub fn weak_dylib_cmdsize(name: &str) -> usize {
    let fixed = 24usize; // cmd, cmdsize, name offset, timestamp, cur ver, compat ver
    let with_name = fixed + name.len() + 1;
    with_name.div_ceil(8) * 8
}

/// Inject a weak dylib load command for `name`, returning a new buffer the
/// same length as `original`. The command is written into the zero padding
/// after the existing load commands; `ncmds`/`sizeofcmds` are bumped. Fails
/// (changing nothing) if there is no padding or the target region is not zero.
pub fn inject_weak_dylib(original: &[u8], name: &str) -> Result<Vec<u8>, MachoError> {
    let macho = parse(original)?;
    if macho.dylibs.iter().any(|d| d.name == name) {
        return Err(MachoError::Refused("dylib already present"));
    }
    let cmdsize = weak_dylib_cmdsize(name);
    let write_at = HEADER_SIZE + macho.sizeofcmds as usize;
    let headroom =
        macho.first_section_offset as usize - write_at.min(macho.first_section_offset as usize);
    if (macho.first_section_offset as usize) < write_at || headroom < cmdsize {
        return Err(MachoError::NoHeadroom {
            needed: cmdsize,
            have: headroom,
        });
    }
    // Safety: the region we are about to write must currently be padding.
    if original[write_at..write_at + cmdsize]
        .iter()
        .any(|&b| b != 0)
    {
        return Err(MachoError::Refused(
            "load-command padding is not zero; aborting to avoid clobbering data",
        ));
    }

    let mut out = original.to_vec();

    // Build the command.
    let mut cmd = Vec::with_capacity(cmdsize);
    cmd.extend_from_slice(&LC_LOAD_WEAK_DYLIB.to_le_bytes());
    cmd.extend_from_slice(&(cmdsize as u32).to_le_bytes());
    cmd.extend_from_slice(&24u32.to_le_bytes()); // name offset
    cmd.extend_from_slice(&2u32.to_le_bytes()); // timestamp
    cmd.extend_from_slice(&0u32.to_le_bytes()); // current_version
    cmd.extend_from_slice(&0u32.to_le_bytes()); // compatibility_version
    cmd.extend_from_slice(name.as_bytes());
    cmd.resize(cmdsize, 0); // null terminator + 8-byte padding
    out[write_at..write_at + cmdsize].copy_from_slice(&cmd);

    // Bump header counts.
    out[16..20].copy_from_slice(&(macho.ncmds + 1).to_le_bytes());
    out[20..24].copy_from_slice(&(macho.sizeofcmds + cmdsize as u32).to_le_bytes());

    debug_assert_eq!(out.len(), original.len());
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A minimal hand-built thin Mach-O: header + one LC_SEGMENT_64 (__TEXT)
    /// with a single section whose data starts at offset 0x200, leaving
    /// padding after the load commands. Enough to exercise inject/parse.
    fn tiny_macho() -> Vec<u8> {
        let mut b = vec![0u8; 0x200];
        b[0..4].copy_from_slice(&MH_MAGIC_64.to_le_bytes());
        b[4..8].copy_from_slice(&0x0100_000c_i32.to_le_bytes()); // cputype arm64
                                                                 // one load command: LC_SEGMENT_64 with 1 section
        let seg_size = (SEG64_SECTIONS_OFFSET + SECTION64_SIZE) as u32;
        b[16..20].copy_from_slice(&1u32.to_le_bytes()); // ncmds
        b[20..24].copy_from_slice(&seg_size.to_le_bytes()); // sizeofcmds
        let c = HEADER_SIZE;
        b[c..c + 4].copy_from_slice(&LC_SEGMENT_64.to_le_bytes());
        b[c + 4..c + 8].copy_from_slice(&seg_size.to_le_bytes());
        b[c + 8..c + 14].copy_from_slice(b"__TEXT");
        b[c + 64..c + 68].copy_from_slice(&1u32.to_le_bytes()); // nsects
        let sec = c + SEG64_SECTIONS_OFFSET;
        b[sec + SECTION64_OFFSET_FIELD..sec + SECTION64_OFFSET_FIELD + 4]
            .copy_from_slice(&0x200u32.to_le_bytes()); // section data at 0x200
        b
    }

    #[test]
    fn parse_and_inject_roundtrip() {
        let base = tiny_macho();
        let m0 = parse(&base).unwrap();
        assert_eq!(m0.ncmds, 1);
        assert_eq!(m0.first_section_offset, 0x200);
        assert!(m0.dylibs.is_empty());
        assert_eq!(m0.segments.len(), 1);
        assert_eq!(m0.segments[0].name, "__TEXT");

        let name = "@executable_path/Frameworks/libmoth.dylib";
        let patched = inject_weak_dylib(&base, name).unwrap();
        assert_eq!(patched.len(), base.len(), "file size must not change");

        let m1 = parse(&patched).unwrap();
        assert_eq!(m1.ncmds, 2);
        assert_eq!(m1.dylibs.len(), 1);
        assert!(m1.dylibs[0].weak);
        assert_eq!(m1.dylibs[0].name, name);

        // Idempotence guard: a second inject refuses.
        assert!(inject_weak_dylib(&patched, name).is_err());
    }

    #[test]
    fn rejects_fat() {
        let mut b = vec![0u8; 32];
        b[0..4].copy_from_slice(&FAT_MAGIC.to_le_bytes());
        assert!(matches!(parse(&b), Err(MachoError::FatUnsupported)));
    }
}

//! Native ELF dynamic-section reads (`object` crate — never `readelf`):
//! the `DT_NEEDED` set of one ELF image, the input of the package-internal
//! NEEDED probe (contract §E, `AGENTS.md` rule 25(b)/(e)).
//!
//! Resolution is the dynamic loader's own truth: the `PT_DYNAMIC` segment's
//! entries with `DT_STRTAB` mapped through the `PT_LOAD` segments — section
//! headers are never required, so a fully section-stripped image still
//! probes correctly.

use gsa_model::abi::ElfClass;
use object::elf;
use object::read::elf::{Dyn, ElfFile, FileHeader, ProgramHeader};
use object::read::StringTable;

/// Single-pass dynamic-section summary of one ELF image.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ElfDynamic {
    pub class: ElfClass,
    pub soname: Option<String>,
    pub needed: Vec<String>,
    /// First `DT_RUNPATH` or `DT_RPATH` entry in `PT_DYNAMIC`.
    pub runpath: Option<String>,
}

/// Read the ELF class, `DT_SONAME`, `DT_NEEDED`, and first
/// `DT_RUNPATH`/`DT_RPATH` in one `PT_DYNAMIC` walk. Non-ELF bytes yield `None`.
pub fn dynamic_info(bytes: &[u8]) -> Option<ElfDynamic> {
    if bytes.len() < 5 || &bytes[..4] != b"\x7fELF" {
        return None;
    }
    match object::File::parse(bytes) {
        Ok(object::File::Elf32(file)) => Some(dynamic_of(&file, ElfClass::X32)),
        Ok(object::File::Elf64(file)) => Some(dynamic_of(&file, ElfClass::X64)),
        _ => None,
    }
}

/// The `DT_NEEDED` sonames of one ELF image, in file order. Non-ELF bytes
/// yield an empty list (a member that is not an ELF has nothing to probe).
pub fn needed_libs(bytes: &[u8]) -> Vec<String> {
    dynamic_info(bytes).map(|d| d.needed).unwrap_or_default()
}

/// The `DT_SONAME` of one ELF image (the shipped soname surface the ABI
/// closure lint compares against the recipe's declared provides). Non-ELF
/// bytes yield `None`.
pub fn soname(bytes: &[u8]) -> Option<String> {
    dynamic_info(bytes).and_then(|d| d.soname)
}

/// Single-pass read of `PT_DYNAMIC` (`DT_STRTAB` mapped through the `PT_LOAD`
/// segments — section headers are never required).
fn dynamic_of<'data, Elf: FileHeader>(
    file: &ElfFile<'data, Elf, &'data [u8]>,
    class: ElfClass,
) -> ElfDynamic {
    let endian = file.endian();
    let data: &'data [u8] = file.data();
    let mut needed = Vec::new();
    let mut soname: Option<String> = None;
    let mut runpath: Option<String> = None;
    let mut rpath: Option<String> = None;
    for segment in file.elf_program_headers() {
        let Ok(Some(dyns)) = segment.dynamic(endian, data) else {
            continue;
        };
        let mut strtab_addr: Option<u64> = None;
        let mut strtab_size: u64 = 0;
        for d in dyns {
            match d.tag32(endian) {
                Some(elf::DT_NULL) => break,
                Some(elf::DT_STRTAB) => strtab_addr = Some(d.d_val(endian).into()),
                Some(elf::DT_STRSZ) => strtab_size = d.d_val(endian).into(),
                _ => {}
            }
        }
        let Some(addr) = strtab_addr else {
            return ElfDynamic {
                class,
                soname,
                needed,
                runpath,
            };
        };
        // Map the string table's virtual address to file offsets through the
        // PT_LOAD segments (the same mapping ld.so performs).
        let mut strtab_range: Option<(u64, u64)> = None;
        for ph in file.elf_program_headers() {
            if ph.p_type(endian) != elf::PT_LOAD {
                continue;
            }
            let vaddr: u64 = ph.p_vaddr(endian).into();
            let filesz: u64 = ph.p_filesz(endian).into();
            let offset: u64 = ph.p_offset(endian).into();
            if (vaddr..vaddr.saturating_add(filesz)).contains(&addr) {
                let start = offset.saturating_add(addr - vaddr);
                let end = start.saturating_add(strtab_size).min(data.len() as u64);
                strtab_range = Some((start, end));
                break;
            }
        }
        let Some((start, end)) = strtab_range else {
            return ElfDynamic {
                class,
                soname,
                needed,
                runpath,
            };
        };
        let strtab = StringTable::new(data, start, end);
        for d in dyns {
            match d.tag32(endian) {
                Some(elf::DT_NULL) => break,
                Some(elf::DT_NEEDED) => {
                    if let Ok(name) = d.string(endian, strtab) {
                        needed.push(String::from_utf8_lossy(name).into_owned());
                    }
                }
                Some(elf::DT_SONAME) => {
                    if let Ok(name) = d.string(endian, strtab) {
                        soname = Some(String::from_utf8_lossy(name).into_owned());
                    }
                }
                Some(elf::DT_RUNPATH) if runpath.is_none() => {
                    if let Ok(name) = d.string(endian, strtab) {
                        let s = String::from_utf8_lossy(name).into_owned();
                        if !s.is_empty() {
                            runpath = Some(s);
                        }
                    }
                }
                Some(elf::DT_RPATH) if rpath.is_none() => {
                    if let Ok(name) = d.string(endian, strtab) {
                        let s = String::from_utf8_lossy(name).into_owned();
                        if !s.is_empty() {
                            rpath = Some(s);
                        }
                    }
                }
                _ => {}
            }
        }
        return ElfDynamic {
            class,
            soname,
            needed,
            runpath: runpath.or(rpath),
        };
    }
    ElfDynamic {
        class,
        soname,
        needed,
        runpath: runpath.or(rpath),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A minimal section-less ELF64 image carrying the given dynamic entries
    /// (`(tag, value)` pairs, terminated with DT_NULL) over the given dynstr.
    /// Layout: ehdr (64) | PT_LOAD phdr (56) | PT_DYNAMIC phdr (56) |
    /// dynamic entries (16 each) | dynstr.
    fn elf64_with(dyn_entries: &[(u64, u64)], dynstr: Vec<u8>) -> Vec<u8> {
        let dynstr_off: u64 = 64 + 56 + 56 + 16 * (dyn_entries.len() as u64 + 1);
        let total = dynstr_off + dynstr.len() as u64;

        let mut out = Vec::new();
        // ELF header
        out.extend_from_slice(&[0x7f, b'E', b'L', b'F', 2, 1, 1, 0]);
        out.extend_from_slice(&[0u8; 8]);
        out.extend_from_slice(&3u16.to_le_bytes()); // ET_DYN
        out.extend_from_slice(&62u16.to_le_bytes()); // EM_X86_64
        out.extend_from_slice(&1u32.to_le_bytes());
        out.extend_from_slice(&0u64.to_le_bytes()); // e_entry
        out.extend_from_slice(&64u64.to_le_bytes()); // e_phoff
        out.extend_from_slice(&0u64.to_le_bytes()); // e_shoff
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&64u16.to_le_bytes());
        out.extend_from_slice(&56u16.to_le_bytes());
        out.extend_from_slice(&2u16.to_le_bytes()); // e_phnum
        out.extend_from_slice(&64u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        // PT_LOAD covering the whole file
        out.extend_from_slice(&1u32.to_le_bytes());
        out.extend_from_slice(&5u32.to_le_bytes());
        out.extend_from_slice(&0u64.to_le_bytes());
        out.extend_from_slice(&0u64.to_le_bytes());
        out.extend_from_slice(&0u64.to_le_bytes());
        out.extend_from_slice(&total.to_le_bytes());
        out.extend_from_slice(&total.to_le_bytes());
        out.extend_from_slice(&0x1000u64.to_le_bytes());
        // PT_DYNAMIC
        out.extend_from_slice(&2u32.to_le_bytes());
        out.extend_from_slice(&6u32.to_le_bytes());
        out.extend_from_slice(&176u64.to_le_bytes());
        out.extend_from_slice(&176u64.to_le_bytes());
        out.extend_from_slice(&176u64.to_le_bytes());
        out.extend_from_slice(&64u64.to_le_bytes());
        out.extend_from_slice(&64u64.to_le_bytes());
        out.extend_from_slice(&8u64.to_le_bytes());
        // Dynamic entries + DT_NULL
        for (tag, val) in dyn_entries {
            out.extend_from_slice(&tag.to_le_bytes());
            out.extend_from_slice(&val.to_le_bytes());
        }
        out.extend_from_slice(&0u64.to_le_bytes());
        out.extend_from_slice(&0u64.to_le_bytes());
        out.extend_from_slice(&dynstr);
        out
    }

    /// One `DT_NEEDED` entry pointing at dynstr offset 1.
    fn elf64_with_needed(needed: &str) -> Vec<u8> {
        let mut dynstr = vec![0u8];
        dynstr.extend_from_slice(needed.as_bytes());
        dynstr.push(0);
        let off = 64 + 56 + 56 + 16 * 4;
        elf64_with(
            &[(1u64, 1u64), (5u64, off), (10u64, dynstr.len() as u64)],
            dynstr,
        )
    }

    /// One `DT_SONAME` entry pointing at dynstr offset 1.
    fn elf64_with_soname(name: &str) -> Vec<u8> {
        let mut dynstr = vec![0u8];
        dynstr.extend_from_slice(name.as_bytes());
        dynstr.push(0);
        let off = 64 + 56 + 56 + 16 * 4;
        elf64_with(
            &[(14u64, 1u64), (5u64, off), (10u64, dynstr.len() as u64)],
            dynstr,
        )
    }

    #[test]
    fn needed_libs_reads_dt_needed() {
        let bytes = elf64_with_needed("libmissing.so.1");
        assert_eq!(needed_libs(&bytes), vec!["libmissing.so.1".to_string()]);
    }

    #[test]
    fn needed_libs_is_empty_for_non_elf() {
        assert!(needed_libs(b"not an elf").is_empty());
        assert!(needed_libs(&[]).is_empty());
    }

    #[test]
    fn soname_reads_dt_soname() {
        let bytes = elf64_with_soname("libx.so.2");
        assert_eq!(soname(&bytes), Some("libx.so.2".to_string()));
    }

    #[test]
    fn soname_is_none_for_non_elf_and_for_missing_dt_soname() {
        assert_eq!(soname(b"not an elf"), None);
        assert_eq!(soname(&elf64_with_needed("libmissing.so.1")), None);
    }

    fn elf32_with(dyn_entries: &[(u32, u32)], dynstr: Vec<u8>) -> Vec<u8> {
        // ehdr (52) | PT_LOAD phdr (32) | PT_DYNAMIC phdr (32) |
        // dynamic entries (8 each) | dynstr
        let dyn_off: u32 = 52 + 32 + 32;
        let dyn_size: u32 = 8 * (dyn_entries.len() as u32 + 1);
        let dynstr_off: u32 = dyn_off + dyn_size;
        let total = dynstr_off + dynstr.len() as u32;

        let mut out = Vec::new();
        // ELF32 header (52 bytes)
        out.extend_from_slice(&[0x7f, b'E', b'L', b'F', 1, 1, 1, 0]);
        out.extend_from_slice(&[0u8; 8]);
        out.extend_from_slice(&3u16.to_le_bytes()); // ET_DYN
        out.extend_from_slice(&3u16.to_le_bytes()); // EM_386
        out.extend_from_slice(&1u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes()); // e_entry
        out.extend_from_slice(&52u32.to_le_bytes()); // e_phoff
        out.extend_from_slice(&0u32.to_le_bytes()); // e_shoff
        out.extend_from_slice(&0u32.to_le_bytes()); // e_flags
        out.extend_from_slice(&52u16.to_le_bytes()); // e_ehsize
        out.extend_from_slice(&32u16.to_le_bytes()); // e_phentsize
        out.extend_from_slice(&2u16.to_le_bytes()); // e_phnum
        out.extend_from_slice(&40u16.to_le_bytes()); // e_shentsize
        out.extend_from_slice(&0u16.to_le_bytes()); // e_shnum
        out.extend_from_slice(&0u16.to_le_bytes()); // e_shstrndx
        // PT_LOAD covering the whole file (32 bytes)
        out.extend_from_slice(&1u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&total.to_le_bytes());
        out.extend_from_slice(&total.to_le_bytes());
        out.extend_from_slice(&5u32.to_le_bytes());
        out.extend_from_slice(&0x1000u32.to_le_bytes());
        // PT_DYNAMIC (32 bytes)
        out.extend_from_slice(&2u32.to_le_bytes());
        out.extend_from_slice(&dyn_off.to_le_bytes());
        out.extend_from_slice(&dyn_off.to_le_bytes());
        out.extend_from_slice(&dyn_off.to_le_bytes());
        out.extend_from_slice(&dyn_size.to_le_bytes());
        out.extend_from_slice(&dyn_size.to_le_bytes());
        out.extend_from_slice(&6u32.to_le_bytes());
        out.extend_from_slice(&4u32.to_le_bytes());
        // Dynamic entries + DT_NULL
        for (tag, val) in dyn_entries {
            out.extend_from_slice(&tag.to_le_bytes());
            out.extend_from_slice(&val.to_le_bytes());
        }
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&dynstr);
        out
    }

    #[test]
    fn dynamic_info_reads_elf64_all_fields_and_first_runpath() {
        let mut dynstr = vec![0u8];
        let son_off = dynstr.len() as u64;
        dynstr.extend_from_slice(b"libdemo.so.1\0");
        let n1_off = dynstr.len() as u64;
        dynstr.extend_from_slice(b"libc.so.6\0");
        let n2_off = dynstr.len() as u64;
        dynstr.extend_from_slice(b"libz.so.1\0");
        let rp1_off = dynstr.len() as u64;
        dynstr.extend_from_slice(b"$ORIGIN/../lib\0");
        let rp2_off = dynstr.len() as u64;
        dynstr.extend_from_slice(b"/ignored/rpath\0");

        let entries = [
            (elf::DT_SONAME as u64, son_off),
            (elf::DT_NEEDED as u64, n1_off),
            (elf::DT_NEEDED as u64, n2_off),
            (elf::DT_RUNPATH as u64, rp1_off),
            (elf::DT_RPATH as u64, rp2_off),
            (elf::DT_STRTAB as u64, 0u64), // placeholder patched below
            (elf::DT_STRSZ as u64, dynstr.len() as u64),
        ];
        let strtab_off = 64 + 56 + 56 + 16 * (entries.len() as u64 + 1);
        let mut patched = entries;
        patched[5].1 = strtab_off;
        // Patch PT_DYNAMIC size inside elf64_with? Wait: elf64_with hardcodes size=64 (4 entries).
        // Build with exact size for >3 entries:
        let mut bytes = elf64_with(&patched, dynstr);
        let dyn_size = 16 * (patched.len() as u64 + 1);
        // PT_DYNAMIC p_filesz at 64 + 56 + 32 = 152, p_memsz at 160
        bytes[152..160].copy_from_slice(&dyn_size.to_le_bytes());
        bytes[160..168].copy_from_slice(&dyn_size.to_le_bytes());

        let info = dynamic_info(&bytes).expect("valid elf64");
        assert_eq!(info.class, ElfClass::X64);
        assert_eq!(info.soname.as_deref(), Some("libdemo.so.1"));
        assert_eq!(info.needed, vec!["libc.so.6", "libz.so.1"]);
        assert_eq!(info.runpath.as_deref(), Some("$ORIGIN/../lib"));
    }

    #[test]
    fn dynamic_info_reads_elf32_rpath() {
        let mut dynstr = vec![0u8];
        let son_off = dynstr.len() as u32;
        dynstr.extend_from_slice(b"lib32demo.so.2\0");
        let n_off = dynstr.len() as u32;
        dynstr.extend_from_slice(b"libm.so.6\0");
        let rpath_off = dynstr.len() as u32;
        dynstr.extend_from_slice(b"/opt/app/lib32\0");

        let dyn_size = 8 * (5 + 1);
        let strtab_off = 52 + 32 + 32 + dyn_size;
        let bytes = elf32_with(
            &[
                (elf::DT_SONAME, son_off),
                (elf::DT_NEEDED, n_off),
                (elf::DT_RPATH, rpath_off),
                (elf::DT_STRTAB, strtab_off),
                (elf::DT_STRSZ, dynstr.len() as u32),
            ],
            dynstr,
        );

        let info = dynamic_info(&bytes).expect("valid elf32");
        assert_eq!(info.class, ElfClass::X32);
        assert_eq!(info.soname.as_deref(), Some("lib32demo.so.2"));
        assert_eq!(info.needed, vec!["libm.so.6"]);
        assert_eq!(info.runpath.as_deref(), Some("/opt/app/lib32"));
    }

    #[test]
    fn dynamic_info_is_none_for_non_elf() {
        assert_eq!(dynamic_info(b"not an elf"), None);
        assert_eq!(dynamic_info(&[]), None);
        assert_eq!(dynamic_info(b"\x7fELF"), None);
    }
}

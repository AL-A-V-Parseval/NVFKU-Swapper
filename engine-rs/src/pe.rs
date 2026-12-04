//! Read-only PE inspection for game discovery. The scanner never loads the executable.
use std::collections::BTreeSet;
use std::fs::File;
use std::io::{self, Read};
use std::os::unix::fs::FileExt;
use std::path::Path;

const STRING_BUDGET: usize = 64 * 1024 * 1024;
const MARKERS: &[&str] = &[
    "d3d12core.dll",
    "d3d12.dll",
    "d3d11.dll",
    "d3d10",
    "d3d9.dll",
    "dxgi.dll",
    "vulkan-1.dll",
    "vulkan-1",
    "VK_ICD_FILENAMES",
    "vkCreateInstance",
    "opengl32.dll",
    "wglCreateContext",
    "nvngx_dlss",
    "NVSDK_NGX",
    "sl.interposer",
    "sl.dlss",
    "DLSS",
    "libEGL.dll",
    "VK_LAYER_",
    "VK_INSTANCE_LAYERS",
];

#[derive(Debug)]
pub struct Image {
    pub bitness: u8,
    pub is_dll: bool,
    pub imports: Vec<String>,
    pub delay_imports: Vec<String>,
    pub strings: BTreeSet<&'static str>,
}

struct Section {
    address: u32,
    virtual_size: u32,
    raw_size: u32,
    raw: u32,
}

fn u16_at(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes(bytes[offset..offset + 2].try_into().unwrap())
}

fn u32_at(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

fn section_bytes(sections: &[Section], rva: u32) -> Option<(u64, usize)> {
    sections.iter().find_map(|section| {
        let relative = rva.checked_sub(section.address)?;
        let length = section.raw_size.checked_sub(relative)?;
        (length != 0 && section.raw != 0).then_some((
            u64::from(section.raw) + u64::from(relative),
            length as usize,
        ))
    })
}

fn read_at(file: &File, bytes: &mut [u8], offset: u64) -> io::Result<bool> {
    match file.read_exact_at(bytes, offset) {
        Ok(()) => Ok(true),
        Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => Ok(false),
        Err(err) => Err(err),
    }
}

fn import_names(
    file: &File,
    sections: &[Section],
    rva: u32,
    delay: bool,
) -> io::Result<Vec<String>> {
    let mut names = Vec::new();
    let Some((start, length)) = (rva != 0).then(|| section_bytes(sections, rva)).flatten() else {
        return Ok(names);
    };
    let stride = if delay { 32 } else { 20 };
    let mut descriptor = [0; 32];
    // An actual game imports far fewer names; cap malformed unterminated tables.
    for index in 0..(length / stride).min(4096) {
        if !read_at(
            file,
            &mut descriptor[..stride],
            start + (index * stride) as u64,
        )? {
            break;
        }
        let name_rva = u32_at(&descriptor, if delay { 4 } else { 12 });
        let is_rva = !delay || u32_at(&descriptor, 0) & 1 == 1;
        if name_rva == 0 && (!delay || !is_rva) {
            break;
        }
        if !is_rva || name_rva == 0 {
            continue;
        }
        if let Some((offset, limit)) = section_bytes(sections, name_rva) {
            let bytes = read_available(file, offset, limit.min(512))?;
            let name = bytes
                .into_iter()
                .take_while(|&byte| byte != 0)
                .map(char::from)
                .collect();
            names.push(name);
        }
    }
    Ok(names)
}

fn read_available(file: &File, offset: u64, limit: usize) -> io::Result<Vec<u8>> {
    use std::io::{Seek, SeekFrom};
    let mut reader = file;
    reader.seek(SeekFrom::Start(offset))?;
    let mut bytes = Vec::new();
    reader.take(limit as u64).read_to_end(&mut bytes)?;
    Ok(bytes)
}

pub fn inspect(path: &Path) -> io::Result<Option<Image>> {
    let file = File::open(path)?;
    let mut dos = [0; 64];
    if !read_at(&file, &mut dos, 0)? || &dos[..2] != b"MZ" {
        return Ok(None);
    }
    let header_offset = u64::from(u32_at(&dos, 0x3c));
    let mut header = [0; 24];
    if !read_at(&file, &mut header, header_offset)? || &header[..4] != b"PE\0\0" {
        return Ok(None);
    }
    let bitness = match u16_at(&header, 4) {
        0x014c => 32,
        0x8664 | 0xaa64 => 64,
        _ => return Ok(None),
    };
    let optional_size = usize::from(u16_at(&header, 20));
    let optional_offset = header_offset + 24;
    let mut optional = vec![0; optional_size];
    if optional_size < 2 || !read_at(&file, &mut optional, optional_offset)? {
        return Ok(None);
    }
    let directory_offset = match u16_at(&optional, 0) {
        0x10b => 96,
        0x20b => 112,
        _ => return Ok(None),
    };
    let directory_rva = |index: usize| {
        let offset = directory_offset + index * 8;
        if offset + 8 <= optional.len() {
            u32_at(&optional, offset)
        } else {
            0
        }
    };
    let section_offset = optional_offset + optional_size as u64;
    let mut sections = Vec::new();
    for index in 0..u64::from(u16_at(&header, 6)) {
        let mut bytes = [0; 40];
        if !read_at(&file, &mut bytes, section_offset + index * 40)? {
            break;
        }
        sections.push(Section {
            virtual_size: u32_at(&bytes, 8),
            address: u32_at(&bytes, 12),
            raw_size: u32_at(&bytes, 16),
            raw: u32_at(&bytes, 20),
        });
    }
    let mut strings = BTreeSet::new();
    let mut remaining = STRING_BUDGET;
    for section in &sections {
        if section.raw == 0 || section.raw_size == 0 {
            continue;
        }
        let length = if section.virtual_size == 0 {
            section.raw_size
        } else {
            section.raw_size.min(section.virtual_size)
        };
        let mut bytes = read_available(
            &file,
            u64::from(section.raw),
            (length as usize).min(remaining),
        )?;
        remaining -= bytes.len();
        bytes.make_ascii_lowercase();
        for &marker in MARKERS {
            if !strings.contains(marker)
                && memchr::memmem::find(&bytes, marker.to_ascii_lowercase().as_bytes()).is_some()
            {
                strings.insert(marker);
            }
        }
        if remaining == 0 {
            break;
        }
    }
    Ok(Some(Image {
        bitness,
        is_dll: u16_at(&header, 22) & 0x2000 != 0,
        imports: import_names(&file, &sections, directory_rva(1), false)?,
        delay_imports: import_names(&file, &sections, directory_rva(13), true)?,
        strings,
    }))
}

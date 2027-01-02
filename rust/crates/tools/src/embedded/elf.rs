//! Sizes and symbols of a 32-bit little-endian ELF image, and the memory of
//! a chip from a linker script or a GNU ld map.

use std::collections::BTreeMap;
use std::sync::OnceLock;

use regex::Regex;

const MACHINE_ARM: u16 = 40;
const SECTION_SYMBOLS: u32 = 2;
const SEGMENT_LOAD: u32 = 1;

#[derive(Debug)]
pub(crate) struct Segment {
    pub(crate) at: u32,
    /// Where it is stored: for `.data`, in flash.
    pub(crate) load: u32,
    pub(crate) stored: u32,
    pub(crate) size: u32,
}

#[derive(Debug)]
pub(crate) struct Symbol {
    pub(crate) name: String,
    pub(crate) at: u32,
    pub(crate) size: u32,
}

#[derive(Debug)]
pub(crate) struct Image {
    pub(crate) arm: bool,
    pub(crate) segments: Vec<Segment>,
    /// Functions and variables, the largest first.
    pub(crate) symbols: Vec<Symbol>,
}

fn half(data: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(
        data.get(at..at.checked_add(2)?)?.try_into().ok()?,
    ))
}

fn word(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        data.get(at..at.checked_add(4)?)?.try_into().ok()?,
    ))
}

fn index(data: &[u8], at: usize) -> Option<usize> {
    usize::try_from(word(data, at)?).ok()
}

pub(crate) fn parse(data: &[u8]) -> Result<Image, String> {
    if data.get(..4) != Some(b"\x7fELF") {
        return Err("not an ELF file (a .bin or .hex has no sections; give the .elf)".to_string());
    }
    if data.get(4..6) != Some(&[1, 1]) {
        return Err("not a 32-bit little-endian image".to_string());
    }
    read(data).ok_or_else(|| "the ELF file is damaged or cut off".to_string())
}

fn read(data: &[u8]) -> Option<Image> {
    let (segments_at, sections_at) = (index(data, 28)?, index(data, 32)?);
    let segment_size = usize::from(half(data, 42)?);
    let section_size = usize::from(half(data, 46)?);
    let mut segments = Vec::new();
    for number in 0..usize::from(half(data, 44)?) {
        let at = segments_at.checked_add(number * segment_size)?;
        if word(data, at)? == SEGMENT_LOAD {
            segments.push(Segment {
                at: word(data, at + 8)?,
                load: word(data, at + 12)?,
                stored: word(data, at + 16)?,
                size: word(data, at + 20)?,
            });
        }
    }
    let section = |number: usize| sections_at.checked_add(number * section_size);
    let mut symbols = Vec::new();
    for number in 0..usize::from(half(data, 48)?) {
        let at = section(number)?;
        if word(data, at + 4)? != SECTION_SYMBOLS {
            continue;
        }
        let (table, length) = (index(data, at + 16)?, index(data, at + 20)?);
        let names = index(data, section(index(data, at + 24)?)? + 16)?;
        for entry in data
            .get(table..table.checked_add(length)?)?
            .as_chunks::<16>()
            .0
        {
            // Objects and functions only.
            if !matches!(entry[12] & 15, 1 | 2) {
                continue;
            }
            let name = data.get(names.checked_add(index(entry, 0)?)?..)?;
            let end = name.iter().position(|byte| *byte == 0)?;
            symbols.push(Symbol {
                name: String::from_utf8_lossy(&name[..end]).into_owned(),
                // Bit 0 of a function's address says Thumb.
                at: word(entry, 4)? & if entry[12] & 15 == 2 { !1 } else { !0 },
                size: word(entry, 8)?,
            });
        }
    }
    symbols.sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.name.cmp(&b.name)));
    Some(Image {
        arm: half(data, 18)? == MACHINE_ARM,
        segments,
        symbols,
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Region {
    pub(crate) name: String,
    pub(crate) start: u64,
    pub(crate) length: u64,
}

/// Bytes `image` needs in `region`: what is stored there, and what lives
/// there while it runs.
pub(crate) fn used(image: &Image, region: &Region) -> u64 {
    let inside = |at: u32| (region.start..region.start + region.length).contains(&u64::from(at));
    image
        .segments
        .iter()
        .map(|segment| {
            if inside(segment.at) {
                u64::from(segment.size)
            } else if inside(segment.load) {
                u64::from(segment.stored)
            } else {
                0
            }
        })
        .sum()
}

fn number(text: &str) -> Option<u64> {
    let text = text.trim();
    let (digits, scale) = match text.strip_suffix(['K', 'k']) {
        Some(digits) => (digits, 1024),
        None => match text.strip_suffix('M') {
            Some(digits) => (digits, 1024 * 1024),
            None => (text, 1),
        },
    };
    let value = match digits.strip_prefix("0x").or(digits.strip_prefix("0X")) {
        Some(hex) => u64::from_str_radix(hex, 16).ok()?,
        None => digits.trim().parse().ok()?,
    };
    value.checked_mul(scale)
}

/// The regions of a linker script's `MEMORY` or a map's "Memory
/// Configuration". A length that is an expression is left out.
pub(crate) fn regions(text: &str) -> Vec<Region> {
    static SCRIPT: OnceLock<Regex> = OnceLock::new();
    static MAP: OnceLock<Regex> = OnceLock::new();
    let (pattern, text) = if let Some(at) = text.find("Memory Configuration") {
        let table = text[at..].split("Linker script and memory map").next();
        let pattern = MAP.get_or_init(|| {
            Regex::new(r"(?m)^(\w+)[ \t]+(0x[0-9a-f]+)[ \t]+(0x[0-9a-f]+)")
                .expect("map region regex")
        });
        (pattern, table.unwrap_or_default())
    } else {
        let pattern = SCRIPT.get_or_init(|| {
            Regex::new(r"(?im)^\s*(\w+)\s*(?:\([^)]*\))?\s*:\s*ORIGIN\s*=\s*(\w+)\s*,\s*LENGTH\s*=\s*(\w+)\s*(?:/\*.*|\}.*)?$")
                .expect("linker script region regex")
        });
        (pattern, text)
    };
    pattern
        .captures_iter(text)
        .filter_map(|found| {
            Some(Region {
                name: found[1].to_string(),
                start: number(&found[2])?,
                length: number(&found[3])?,
            })
        })
        .collect()
}

/// Bytes each object file brought in, by a GNU ld map, the most first, as
/// (object, code and constants and initial values, zeroed data).
pub(crate) fn objects(map: &str) -> Vec<(String, u64, u64)> {
    static LINE: OnceLock<Regex> = OnceLock::new();
    let line = LINE.get_or_init(|| {
        // A long section name has the rest on the next line.
        Regex::new(r"(?m)^ (\.?[\w.$-]+)\s+0x([0-9a-f]+)[ \t]+0x([0-9a-f]+)[ \t]+(\S.*)$")
            .expect("map line regex")
    });
    let Some(at) = map.find("Linker script and memory map") else {
        return Vec::new();
    };
    let mut sizes: BTreeMap<&str, (u64, u64)> = BTreeMap::new();
    for found in line.captures_iter(&map[at..]) {
        let hex = |group: usize| u64::from_str_radix(&found[group], 16).unwrap_or(0);
        // At address 0 are debug information and comments.
        if hex(2) == 0 || hex(3) == 0 {
            continue;
        }
        let object = found.get(4).map_or("", |object| object.as_str().trim());
        let size = sizes.entry(object).or_default();
        if found[1].starts_with(".bss") || &found[1] == "COMMON" {
            size.1 += hex(3);
        } else {
            size.0 += hex(3);
        }
    }
    let mut sizes = sizes
        .into_iter()
        .map(|(object, (kept, zeroed))| (object.to_string(), kept, zeroed))
        .collect::<Vec<_>>();
    sizes.sort_by_key(|(_, kept, zeroed)| std::cmp::Reverse(kept + zeroed));
    sizes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_damaged_image_is_an_error() {
        let whole = include_bytes!("testdata/blinky.elf");
        assert!(parse(whole).is_ok());
        assert!(parse(b"\x7fEL").unwrap_err().contains("not an ELF"));
        for length in 6..whole.len() {
            let _ = parse(&whole[..length]);
        }
        let mut wild = whole.to_vec();
        wild[28..36].fill(0xff);
        assert!(parse(&wild).is_err());
    }

    #[test]
    fn regions_come_from_scripts_and_maps() {
        let script = regions(include_str!("testdata/blinky.ld"));
        let map = regions(include_str!("testdata/blinky.map"));
        assert_eq!(script, map);
        assert_eq!((script.len(), script[1].length), (2, 128 * 1024));
    }

    #[test]
    fn a_map_says_what_each_object_takes() {
        assert_eq!(
            objects(include_str!("testdata/blinky.map")),
            [
                (
                    "/opt/arm/lib/libc_nano.a(libc_a-printf.o)".to_string(),
                    0x168,
                    0
                ),
                ("build/led.o".to_string(), 0x24 + 0x18 + 4, 0),
            ]
        );
    }
}

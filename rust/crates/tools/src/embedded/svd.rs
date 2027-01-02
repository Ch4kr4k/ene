//! Registers of a chip from its CMSIS-SVD file.

use std::collections::BTreeMap;

use quick_xml::events::Event;
use quick_xml::Reader;

/// An XML element; only what an SVD needs.
#[derive(Debug, Default, Clone)]
struct Node {
    name: String,
    derived_from: Option<String>,
    text: String,
    children: Vec<Node>,
}

impl Node {
    fn child(&self, name: &str) -> Option<&Node> {
        self.children.iter().find(|child| child.name == name)
    }

    fn text_of(&self, name: &str) -> Option<&str> {
        self.child(name).map(|child| child.text.trim())
    }

    fn number(&self, name: &str) -> Option<u64> {
        let text = self.text_of(name)?;
        if let Some(hex) = text.strip_prefix("0x").or(text.strip_prefix("0X")) {
            return u64::from_str_radix(hex, 16).ok();
        }
        match text.strip_prefix('#') {
            Some(binary) => u64::from_str_radix(&binary.replace('x', "0"), 2).ok(),
            None => text.parse().ok(),
        }
    }
}

fn tree(text: &str) -> Result<Node, String> {
    let mut reader = Reader::from_str(text);
    let mut open = vec![Node::default()];
    let node = |element: &quick_xml::events::BytesStart<'_>| Node {
        name: String::from_utf8_lossy(element.local_name().as_ref()).into_owned(),
        derived_from: element
            .attributes()
            .flatten()
            .find(|attribute| attribute.key.as_ref() == b"derivedFrom")
            .map(|attribute| String::from_utf8_lossy(&attribute.value).into_owned()),
        ..Node::default()
    };
    loop {
        match reader.read_event().map_err(|error| error.to_string())? {
            Event::Start(element) => open.push(node(&element)),
            Event::Empty(element) => {
                if let Some(parent) = open.last_mut() {
                    parent.children.push(node(&element));
                }
            }
            Event::Text(text) => {
                if let Some(parent) = open.last_mut() {
                    parent.text.push_str(&String::from_utf8_lossy(&text));
                }
            }
            Event::End(_) => {
                let done = open.pop().unwrap_or_default();
                open.last_mut()
                    .ok_or("the SVD's elements do not match")?
                    .children
                    .push(done);
            }
            Event::Eof if open.len() == 1 => return Ok(open.remove(0)),
            Event::Eof => return Err("the SVD is cut off".to_string()),
            _ => {}
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Field {
    pub(crate) name: String,
    pub(crate) low: u32,
    pub(crate) width: u32,
    pub(crate) description: String,
    pub(crate) values: BTreeMap<u64, String>,
    reads_change: bool,
}

impl Field {
    pub(crate) fn of(&self, value: u64) -> u64 {
        let mask = 1u64.checked_shl(self.width).map_or(u64::MAX, |bit| bit - 1);
        value.checked_shr(self.low).unwrap_or(0) & mask
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Register {
    /// `GPIOA.MODER`.
    pub(crate) name: String,
    pub(crate) at: u64,
    pub(crate) access: String,
    pub(crate) reset: Option<u64>,
    pub(crate) description: String,
    pub(crate) fields: Vec<Field>,
    /// Reading it changes something (clears a flag, takes a byte).
    pub(crate) reads_change: bool,
}

#[derive(Debug)]
pub(crate) struct Device {
    pub(crate) name: String,
    /// Names with their base addresses.
    pub(crate) peripherals: Vec<(String, u64)>,
    pub(crate) registers: Vec<Register>,
}

pub(crate) fn parse(text: &str) -> Result<Device, String> {
    let root = tree(text)?;
    let device = root.child("device").ok_or("not an SVD file: no <device>")?;
    let all = device
        .child("peripherals")
        .map(|node| node.children.as_slice())
        .unwrap_or_default();
    let mut found = Device {
        name: device.text_of("name").unwrap_or("?").to_string(),
        peripherals: Vec::new(),
        registers: Vec::new(),
    };
    let access = device.text_of("access").unwrap_or("read-write");
    for peripheral in all {
        let (Some(name), Some(base)) =
            (peripheral.text_of("name"), peripheral.number("baseAddress"))
        else {
            continue;
        };
        let parent = peripheral
            .derived_from
            .as_deref()
            .and_then(|from| all.iter().find(|other| other.text_of("name") == Some(from)));
        let registers = peripheral
            .child("registers")
            .or_else(|| parent.and_then(|parent| parent.child("registers")));
        found.peripherals.push((name.to_string(), base));
        if let Some(registers) = registers {
            collect(registers, name, base, access, &mut found.registers);
        }
    }
    Ok(found)
}

/// The names and offsets a `dim` element stands for.
fn copies(node: &Node) -> Vec<(String, u64)> {
    let name = node.text_of("name").unwrap_or("?");
    let Some(count) = node.number("dim") else {
        return vec![(name.to_string(), 0)];
    };
    let step = node.number("dimIncrement").unwrap_or(0);
    let listed = node
        .text_of("dimIndex")
        .filter(|list| list.contains(','))
        .map(|list| list.split(',').map(str::trim).collect::<Vec<_>>());
    (0..count.min(1024))
        .map(|number| {
            let index = listed
                .as_ref()
                .and_then(|list| list.get(usize::try_from(number).ok()?))
                .map_or_else(|| number.to_string(), ToString::to_string);
            (
                name.replace("[%s]", &index).replace("%s", &index),
                number * step,
            )
        })
        .collect()
}

fn collect(registers: &Node, prefix: &str, base: u64, access: &str, out: &mut Vec<Register>) {
    for node in &registers.children {
        let at = base.wrapping_add(node.number("addressOffset").unwrap_or(0));
        if node.name == "cluster" {
            for (name, offset) in copies(node) {
                collect(
                    node,
                    &format!("{prefix}.{name}"),
                    at.wrapping_add(offset),
                    access,
                    out,
                );
            }
            continue;
        }
        if node.name != "register" {
            continue;
        }
        // One made from another register has its fields unless it has its own.
        let parent = node.derived_from.as_deref().and_then(|from| {
            registers
                .children
                .iter()
                .find(|other| other.text_of("name") == Some(from))
        });
        let text = |key: &str| {
            node.text_of(key)
                .or_else(|| parent.and_then(|parent| parent.text_of(key)))
        };
        let fields = node
            .child("fields")
            .or_else(|| parent.and_then(|parent| parent.child("fields")))
            .map(|fields| fields.children.iter().filter_map(field).collect::<Vec<_>>())
            .unwrap_or_default();
        let reads_change =
            text("readAction").is_some() || fields.iter().any(|field| field.reads_change);
        for (name, offset) in copies(node) {
            out.push(Register {
                name: format!("{prefix}.{name}"),
                at: at.wrapping_add(offset),
                access: text("access").unwrap_or(access).to_string(),
                reset: node
                    .number("resetValue")
                    .or_else(|| parent.and_then(|parent| parent.number("resetValue"))),
                description: one_line(text("description").unwrap_or_default()),
                fields: fields.clone(),
                reads_change,
            });
        }
    }
}

fn field(node: &Node) -> Option<Field> {
    let (low, width) = if let Some(low) = node.number("bitOffset") {
        (low, node.number("bitWidth").unwrap_or(1))
    } else if let Some(low) = node.number("lsb") {
        (low, (node.number("msb")? + 1).checked_sub(low)?)
    } else {
        let range = node.text_of("bitRange")?.trim_matches(['[', ']']);
        let (high, low) = range.split_once(':')?;
        let low = low.trim().parse::<u64>().ok()?;
        (
            low,
            (high.trim().parse::<u64>().ok()? + 1).checked_sub(low)?,
        )
    };
    Some(Field {
        name: node.text_of("name")?.to_string(),
        low: u32::try_from(low).ok()?,
        width: u32::try_from(width).ok()?,
        description: one_line(node.text_of("description").unwrap_or_default()),
        values: node
            .child("enumeratedValues")
            .map(|values| {
                values
                    .children
                    .iter()
                    .filter_map(|value| {
                        Some((value.number("value")?, value.text_of("name")?.to_string()))
                    })
                    .collect()
            })
            .unwrap_or_default(),
        reads_change: node.child("readAction").is_some(),
    })
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

impl Device {
    /// The register of this name (`GPIOA.MODER`, `GPIOA->MODER`,
    /// `GPIOA_MODER`) or address, whatever the case.
    pub(crate) fn register(&self, wanted: &str) -> Option<&Register> {
        let plain = |name: &str| name.replace("->", ".").replace('_', ".").to_lowercase();
        if let Some(hex) = wanted.trim().strip_prefix("0x") {
            let at = u64::from_str_radix(hex, 16).ok()?;
            return self.registers.iter().find(|register| register.at == at);
        }
        let wanted = plain(wanted.trim());
        self.registers
            .iter()
            .find(|register| plain(&register.name) == wanted)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registers_fields_copies_and_side_effects() {
        let device = parse(include_str!("testdata/stm32f407-few.svd")).unwrap();
        assert_eq!(device.name, "STM32F407");
        let moder = device.register("gpioa->moder").unwrap();
        assert_eq!((moder.at, moder.reset), (0x4002_0000, Some(0xA800_0000)));
        let five = moder.fields.iter().find(|f| f.name == "MODER5").unwrap();
        assert_eq!(five.values[&five.of(0xA800_0400)], "Output");
        // GPIOB has GPIOA's registers at its own address.
        assert_eq!(device.register("GPIOB.ODR").unwrap().at, 0x4002_0414);
        assert_eq!(device.register("0x40004424").unwrap().name, "USART2.BUF1");
        assert!(device.register("USART2_DR").unwrap().reads_change);
        let status = device.register("USART2.SR").unwrap();
        assert!(!status.reads_change && status.fields[0].of(0x20) == 1);
        assert!(parse("<device><name>x</name>").is_err() && parse("<a/>").is_err());
    }
}

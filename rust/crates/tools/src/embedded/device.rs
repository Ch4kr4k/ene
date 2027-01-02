//! `EmbeddedDevice`: an STM32F4 on a debug probe, through OpenOCD. Every call
//! first reads which chip is there and stops when it is not the one named.
//! Reading needs nothing more. What changes the board (reset, halt, resume,
//! flash, erase, write) also needs `embeddedDevices` in the user's settings
//! to name the chip and the action; without it, the call says what it would
//! have done. Approval of a build or a shell command is not approval of this.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use regex::Regex;
use runtime::PermissionMode;
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::{elf, finish, hex, installed, load_svd, parse_hex};
use crate::{from_value, to_pretty_json, ToolSpec};

/// Holds the chip's id on an STM32F4 (`DBGMCU_IDCODE`).
const ID_REGISTER: u64 = 0xE004_2000;
/// The ids, by the lower 12 bits.
const CHIPS: &[(u64, &[&str])] = &[
    (0x413, &["STM32F405", "STM32F407", "STM32F415", "STM32F417"]),
    (0x419, &["STM32F427", "STM32F429", "STM32F437", "STM32F439"]),
    (0x421, &["STM32F446"]),
    (0x423, &["STM32F401"]),
    (0x431, &["STM32F411"]),
    (0x433, &["STM32F401"]),
    (0x434, &["STM32F469", "STM32F479"]),
    (0x441, &["STM32F412"]),
    (0x458, &["STM32F410"]),
    (0x463, &["STM32F413", "STM32F423"]),
];
const FLASH: std::ops::Range<u64> = 0x0800_0000..0x0820_0000;
const MAX_READ: usize = 32;

pub(super) fn specs() -> Vec<ToolSpec> {
    vec![ToolSpec {
        name: "EmbeddedDevice",
        description: "An STM32F4 board on a debug probe, through OpenOCD. Every action first checks that the chip is target. \"identify\"; \"read\" (registers, by SVD name or address, without halting; ones that change when read, or that no SVD describes, need accept_side_effects after you looked them up); and, only when the user's setting embeddedDevices allows the action for this chip, \"reset\", \"halt\", \"resume\", \"flash\" (an .elf, verified), \"erase\" (all flash), \"write\" (one register). Without that setting these say what they would do. For a serial port or GDB use Pty.",
        input_schema: json!({
            "type": "object",
            "properties": {
                "action": { "type": "string", "enum": ["identify", "read", "reset", "halt", "resume", "flash", "erase", "write"] },
                "target": { "type": "string", "description": "The chip it must be, e.g. STM32F407." },
                "interface": { "type": "string", "description": "OpenOCD's interface file (default stlink)." },
                "registers": { "type": "array", "items": { "type": "string" }, "description": "read, write: e.g. GPIOA.MODER or 0x40020000." },
                "value": { "type": "string", "description": "write: the value." },
                "svd": { "type": "string" },
                "accept_side_effects": { "type": "boolean" },
                "file": { "type": "string", "description": "flash: the .elf." }
            },
            "required": ["action", "target"],
            "additionalProperties": false
        }),
        required_permission: PermissionMode::DangerFullAccess,
    }]
}

pub(super) fn execute(name: &str, input: &Value) -> Option<Result<String, String>> {
    (name == "EmbeddedDevice").then(|| {
        let openocd = installed(&["openocd"])
            .ok_or("openocd is not installed; nothing was done. It is needed to reach a board")?;
        let allowed = runtime::read_user_setting_value("embeddedDevices").unwrap_or_default();
        from_value::<Input>(input)
            .and_then(|input| run(&openocd, &allowed, &input))
            .and_then(to_pretty_json)
    })
}

#[derive(Debug, Default, Deserialize)]
struct Input {
    action: String,
    target: String,
    interface: Option<String>,
    #[serde(default)]
    registers: Vec<String>,
    value: Option<String>,
    svd: Option<String>,
    #[serde(default)]
    accept_side_effects: bool,
    file: Option<String>,
}

/// Whether the user lets `action` be done to `chip`:
/// `{"STM32F407": ["reset", "flash"]}`.
fn is_allowed(allowed: &Value, chip: &str, action: &str) -> bool {
    allowed.as_object().is_some_and(|chips| {
        chips.iter().any(|(name, actions)| {
            name.eq_ignore_ascii_case(chip)
                && actions
                    .as_array()
                    .is_some_and(|actions| actions.iter().any(|allowed| allowed == action))
        })
    })
}

struct Probe<'a> {
    openocd: &'a Path,
    interface: String,
}

impl Probe<'_> {
    fn run(&self, commands: &str, limit: Duration) -> Result<String, String> {
        let mut command = Command::new(self.openocd);
        command
            .args(["-f", &format!("interface/{}.cfg", self.interface)])
            .args(["-f", "target/stm32f4x.cfg"])
            .args(["-c", &format!("init; {commands}; shutdown")])
            .stdin(Stdio::null());
        finish(&mut command, limit)
    }

    fn read(&self, addresses: &[u64]) -> Result<Vec<u64>, String> {
        let commands = addresses
            .iter()
            .map(|at| format!("mdw {at:#010x}"))
            .collect::<Vec<_>>();
        let text = self.run(&commands.join("; "), Duration::from_secs(20))?;
        let line = Regex::new(r"(?mi)^\s*0x([0-9a-f]{8}):\s+([0-9a-f]{8})\b")
            .map_err(|error| error.to_string())?;
        let found = line
            .captures_iter(&text)
            .filter_map(|found| {
                let number = |group: usize| u64::from_str_radix(&found[group], 16).ok();
                Some((number(1)?, number(2)?))
            })
            .collect::<Vec<_>>();
        addresses
            .iter()
            .map(|at| {
                found
                    .iter()
                    .find(|(address, _)| address == at)
                    .map(|(_, value)| *value)
                    .ok_or_else(|| format!("openocd gave no value for {}", hex(*at)))
            })
            .collect()
    }
}

fn run(openocd: &Path, allowed: &Value, input: &Input) -> Result<Value, String> {
    let wanted = input.target.trim().to_uppercase();
    let (_, chip) = CHIPS
        .iter()
        .flat_map(|(id, names)| names.iter().map(move |name| (id, *name)))
        .find(|(_, name)| wanted.starts_with(name))
        .ok_or_else(|| {
            format!("{wanted} is not an STM32F4 this knows; use openocd or GDB in Pty for it")
        })?;
    let interface = input.interface.as_deref().unwrap_or("stlink");
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '/');
    if interface.is_empty() || !interface.chars().all(plain) {
        return Err("interface must be a name such as stlink or cmsis-dap".to_string());
    }
    // Everything that can be wrong with the request comes before the board.
    let action = input.action.as_str();
    let image = (action == "flash")
        .then(|| Firmware::load(input.file.as_deref()))
        .transpose()?;
    let registers = if matches!(action, "read" | "write") {
        addresses(input)?
    } else {
        Vec::new()
    };
    let (commands, effect) = match action {
        "identify" | "read" => (String::new(), String::new()),
        "reset" => ("reset run".to_string(), "restarts the program".to_string()),
        "halt" => (
            "halt".to_string(),
            "stops the processor; what it drives keeps its last state".to_string(),
        ),
        "resume" => ("resume".to_string(), "lets the processor go on".to_string()),
        "erase" => (
            "reset halt; stm32f4x mass_erase 0".to_string(),
            format!("erases all flash from {}", hex(FLASH.start)),
        ),
        "write" => {
            let [(name, at)] = registers.as_slice() else {
                return Err("write takes exactly one register".to_string());
            };
            let value = parse_hex(input.value.as_deref().ok_or("value is required")?)?;
            let value = u32::try_from(value).map_err(|_| "value must fit in 32 bits")?;
            (
                format!("mww {at:#010x} {value:#010x}"),
                format!("writes {value:#010x} to {name} at {}", hex(*at)),
            )
        }
        "flash" => {
            let image = image.as_ref().ok_or("file is required")?;
            (
                format!("program {{{}}} verify reset", image.path.display()),
                format!(
                    "writes {} (sha256 {}) to {}, and restarts",
                    image.path.display(),
                    image.sha256,
                    image.ranges.join(", ")
                ),
            )
        }
        other => return Err(format!("unknown action `{other}`")),
    };
    let probe = Probe {
        openocd,
        interface: interface.to_string(),
    };
    if !commands.is_empty() && !is_allowed(allowed, chip, action) {
        return Ok(json!({
            "done": false,
            "would": format!("{action} {chip}: {effect}"),
            "why_not": format!("the user's settings do not allow it. They can add \"embeddedDevices\": {{\"{chip}\": [\"{action}\"]}} to ~/.ene/settings.json. Do not add it or go around it yourself; go on with what needs no board and say what is left"),
        }));
    }
    let id = probe.read(&[ID_REGISTER])?[0];
    let there = CHIPS
        .iter()
        .find(|(known, _)| *known == id & 0xFFF)
        .map(|(_, names)| *names)
        .unwrap_or_default();
    if !there.contains(&chip) {
        return Err(format!(
            "nothing was done: the board has {} (id {}), not {chip}",
            if there.is_empty() {
                "an unknown chip".to_string()
            } else {
                there.join("/")
            },
            hex(id)
        ));
    }
    let mut done = json!({ "chip": there.join("/"), "id": hex(id), "probe": interface });
    match action {
        "identify" => {}
        "read" => {
            let at = registers.iter().map(|(_, at)| *at).collect::<Vec<_>>();
            let values = probe.read(&at)?;
            done["measured"] = registers
                .iter()
                .zip(values)
                .map(|((name, _), value)| (name.clone(), json!(hex(value))))
                .collect::<serde_json::Map<_, _>>()
                .into();
        }
        _ => {
            let output = probe.run(&commands, Duration::from_secs(180))?;
            if action == "flash" && !output.contains("Verified OK") {
                return Err(format!("openocd did not confirm the image; the flash may be half written. Its output:\n{output}"));
            }
            done["done"] = json!(effect);
        }
    }
    Ok(done)
}

/// The registers asked for, checked for what reading or writing them does.
fn addresses(input: &Input) -> Result<Vec<(String, u64)>, String> {
    if input.registers.is_empty() || input.registers.len() > MAX_READ {
        return Err(format!("registers: give 1 to {MAX_READ}"));
    }
    let root = std::env::current_dir().map_err(|error| error.to_string())?;
    let device = load_svd(&root, input.svd.as_deref());
    input
        .registers
        .iter()
        .map(|wanted| {
            let known = device.as_ref().ok().and_then(|device| device.register(wanted));
            let (name, at) = match (known, &device) {
                (Some(register), _) => (register.name.clone(), register.at),
                (None, _) if wanted.trim().starts_with("0x") => {
                    (wanted.trim().to_string(), parse_hex(wanted)?)
                }
                (None, Err(error)) => return Err(format!("{wanted}: {error}")),
                (None, Ok(device)) => {
                    return Err(format!("{} has no register {wanted}", device.name))
                }
            };
            if at % 4 != 0 || at > u64::from(u32::MAX) {
                return Err(format!("{name}: not the address of a 32-bit register"));
            }
            if !input.accept_side_effects && input.action == "read" {
                match known {
                    Some(register) if register.reads_change => {
                        return Err(format!("reading {name} changes it (it may clear a flag or take a byte the program needs); nothing was read. Pass accept_side_effects if that is all right"));
                    }
                    None => return Err(format!("no SVD says what reading {name} does; nothing was read. Look it up in the reference manual, then pass accept_side_effects")),
                    Some(_) => {}
                }
            }
            Ok((name, at))
        })
        .collect()
}

struct Firmware {
    path: PathBuf,
    sha256: String,
    /// The flash it is written to.
    ranges: Vec<String>,
}

impl Firmware {
    fn load(file: Option<&str>) -> Result<Self, String> {
        let path = runtime::expand_home(file.ok_or("file is required")?);
        let path = path
            .canonicalize()
            .map_err(|error| format!("{}: {error}", path.display()))?;
        // It goes into a command of OpenOCD's own language.
        if path.to_string_lossy().contains(['{', '}', '\\', '\n']) {
            return Err("the image's path has characters openocd cannot take".to_string());
        }
        let data = std::fs::read(&path).map_err(|error| error.to_string())?;
        let image = elf::parse(&data)?;
        if !image.arm {
            return Err("the image is not for an ARM processor".to_string());
        }
        let mut ranges = Vec::new();
        for segment in image.segments.iter().filter(|segment| segment.stored > 0) {
            let start = u64::from(segment.load);
            let end = start + u64::from(segment.stored);
            if start < FLASH.start || end > FLASH.end {
                return Err(format!(
                    "the image has a part at {} to {}, outside of flash",
                    hex(start),
                    hex(end)
                ));
            }
            ranges.push(format!("{} to {}", hex(start), hex(end - 1)));
        }
        if ranges.is_empty() {
            return Err("the image has nothing to write".to_string());
        }
        Ok(Self {
            path,
            sha256: format!("{:x}", Sha256::digest(&data)),
            ranges,
        })
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// Stands in for OpenOCD with a chip of id `id`, and notes each call.
    fn board(dir: &Path, id: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let file = dir.join("openocd");
        let script = format!(
            "#!/bin/sh\necho \"$6\" >> {0}/calls\ncase \"$6\" in\n*0xe0042000*) echo '0xe0042000: {id} ';;\n*mdw*) echo '0x40023830: 00100000 ';;\n*program*) echo '** Verified OK **';;\nesac\n",
            dir.display()
        );
        std::fs::write(&file, script).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
        file
    }

    fn data(name: &str) -> Option<String> {
        Some(format!(
            "{}/src/embedded/testdata/{name}",
            env!("CARGO_MANIFEST_DIR")
        ))
    }

    fn ask(action: &str) -> Input {
        Input {
            action: action.to_string(),
            target: "stm32f407vg".to_string(),
            svd: data("stm32f407-few.svd"),
            ..Input::default()
        }
    }

    #[test]
    fn a_board_is_changed_only_when_it_is_the_right_one_and_the_user_allowed_it() {
        let dir = tempfile::tempdir().unwrap();
        let calls = || std::fs::read_to_string(dir.path().join("calls")).unwrap_or_default();
        let flash = || Input {
            file: data("blinky.elf"),
            ..ask("flash")
        };
        let allowed = json!({"STM32F407": ["flash"], "STM32F411": ["erase"]});
        let right = board(dir.path(), "10076413");
        // Not allowed: it says what it would do, and does not connect.
        for (settings, input) in [(Value::Null, flash()), (allowed.clone(), ask("erase"))] {
            let plan = run(&right, &settings, &input).unwrap();
            assert_eq!(plan["done"], false, "{plan}");
        }
        let plan = run(&right, &Value::Null, &flash()).unwrap();
        let would = plan["would"].as_str().unwrap();
        assert!(
            would.contains("sha256") && would.contains("0x08000000 to 0x08000007"),
            "{would}"
        );
        assert_eq!(calls(), "");
        // Another chip: looked at, not touched.
        let wrong = board(dir.path(), "10006431");
        let refused = run(&wrong, &allowed, &flash()).unwrap_err();
        assert!(
            refused.contains("STM32F411") && refused.contains("nothing was done"),
            "{refused}"
        );
        assert!(!calls().contains("program"));
        let right = board(dir.path(), "10076413");
        let done = run(&right, &allowed, &flash()).unwrap();
        assert!(
            done["done"].as_str().unwrap().contains("blinky.elf"),
            "{done}"
        );
        assert!(calls().contains("verify reset"));
    }

    #[test]
    fn registers_that_change_when_read_are_not_read_by_accident() {
        let dir = tempfile::tempdir().unwrap();
        let openocd = board(dir.path(), "10076413");
        let read = |register: &str, accept: bool| {
            let input = Input {
                registers: vec![register.to_string()],
                accept_side_effects: accept,
                ..ask("read")
            };
            run(&openocd, &Value::Null, &input)
        };
        assert!(read("USART2.DR", false).unwrap_err().contains("changes it"));
        assert!(read("0x50000000", false).unwrap_err().contains("no SVD"));
        assert!(!dir.path().join("calls").exists());
        let found = read("RCC.AHB1ENR", false).unwrap();
        assert_eq!(found["measured"]["RCC.AHB1ENR"], "0x00100000");
        // The stand-in answers with another address: no made-up value.
        assert!(read("USART2.DR", true)
            .unwrap_err()
            .contains("gave no value"));
        let odd = Input {
            interface: Some("x; shutdown".to_string()),
            ..ask("identify")
        };
        assert!(run(&openocd, &Value::Null, &odd).is_err());
    }
}

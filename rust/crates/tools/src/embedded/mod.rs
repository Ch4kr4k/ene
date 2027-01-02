//! `Embedded`: what can be told about firmware without a board: the
//! project's tools and chip, how much of its memory an image takes, what
//! takes it, disassembly, registers from a CMSIS-SVD file, and what a GPIO
//! pin needs. Reads files only. [`device`] is the part that needs a board.

mod device;
mod elf;
mod svd;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::Duration;

use regex::Regex;
use runtime::PermissionMode;
use serde::Deserialize;
use serde_json::{json, Value};

use super::{code_search, from_value, to_pretty_json, ToolSpec};

const MAX_LINES: usize = 400;
const MAX_LISTED: usize = 30;

pub(crate) fn specs() -> Vec<ToolSpec> {
    let mut specs = vec![ToolSpec {
        name: "Embedded",
        description: "Microcontroller firmware without a board (STM32 first; any 32-bit ELF or CMSIS-SVD file works). Actions: \"status\" (the project's kind and chip, which ARM tools are installed or missing, build commands to run with bash); \"size\" (flash and RAM an .elf takes against the chip's memory, from a linker script or map, or the limits given, and the largest symbols); \"map\" (what each object file takes, from a GNU ld .map); \"disassembly\" (of one function or address range); \"svd\" (peripherals, a register with its address, fields and reset value, whether reading it changes something; value decodes one); \"pin\" (STM32F4: clock, mode and output registers of a pin such as PA5, where the code sets them, and, with values read from the board, whether it can work).",
        input_schema: json!({
            "type": "object",
            "properties": {
                "action": { "type": "string", "enum": ["status", "size", "map", "disassembly", "svd", "pin"] },
                "file": { "type": "string", "description": "The .elf or .map." },
                "memory": { "type": "string", "description": "size: the linker script or .map with the memory regions." },
                "flash_bytes": { "type": "integer", "minimum": 1, "description": "size: the flash budget (at 0x08000000)." },
                "ram_bytes": { "type": "integer", "minimum": 1, "description": "size: the RAM budget (at 0x20000000)." },
                "symbol": { "type": "string", "description": "disassembly: the function." },
                "svd": { "type": "string", "description": "The .svd file; default: the only one in the project." },
                "query": { "type": "string", "description": "svd: GPIOA, GPIOA.MODER or an address; omit to list the peripherals." },
                "value": { "type": "string", "description": "svd: a register value to decode, e.g. 0xA8000400." },
                "pin": { "type": "string", "description": "pin: e.g. PA5." },
                "values": { "type": "object", "additionalProperties": { "type": "string" }, "description": "pin: registers as read from the board, e.g. {\"RCC.AHB1ENR\": \"0x00100001\"}." }
            },
            "required": ["action"],
            "additionalProperties": false
        }),
        required_permission: PermissionMode::ReadOnly,
    }];
    specs.extend(device::specs());
    specs
}

pub(crate) fn execute(name: &str, input: &Value) -> Option<Result<String, String>> {
    match name {
        "Embedded" => Some(
            from_value::<Input>(input)
                .and_then(|input| run(&input))
                .and_then(to_pretty_json),
        ),
        _ => device::execute(name, input),
    }
}

#[derive(Debug, Default, Deserialize)]
struct Input {
    action: String,
    file: Option<String>,
    memory: Option<String>,
    flash_bytes: Option<u64>,
    ram_bytes: Option<u64>,
    symbol: Option<String>,
    svd: Option<String>,
    query: Option<String>,
    value: Option<String>,
    pin: Option<String>,
    #[serde(default)]
    values: BTreeMap<String, String>,
}

fn run(input: &Input) -> Result<Value, String> {
    let root = std::env::current_dir().map_err(|error| error.to_string())?;
    let file = || {
        let file = input.file.as_deref().ok_or("file is required")?;
        Ok::<_, String>(runtime::expand_home(file))
    };
    match input.action.as_str() {
        "status" => Ok(status(&root)),
        "size" => size(&file()?, input),
        "map" => {
            let objects = elf::objects(&read_text(&file()?)?);
            if objects.is_empty() {
                return Err("no object files in it: not a GNU ld map (-Wl,-Map=…)".to_string());
            }
            Ok(json!({
                "objects": objects.iter().take(MAX_LISTED).map(|(object, kept, zeroed)| json!({
                    "object": object, "code_and_data": kept, "zeroed": zeroed,
                })).collect::<Vec<_>>(),
                "not_shown": objects.len().saturating_sub(MAX_LISTED),
            }))
        }
        "disassembly" => disassembly(&file()?, input.symbol.as_deref()),
        "svd" => lookup(&load_svd(&root, input.svd.as_deref())?, input),
        "pin" => pin(&root, input),
        other => Err(format!("unknown action `{other}`")),
    }
}

fn read_text(path: &Path) -> Result<String, String> {
    std::fs::read(path)
        .map(|text| String::from_utf8_lossy(&text).into_owned())
        .map_err(|error| format!("{}: {error}", path.display()))
}

fn hex(value: u64) -> String {
    format!("0x{value:08X}")
}

fn parse_hex(text: &str) -> Result<u64, String> {
    let text = text.trim().replace('_', "");
    match text.strip_prefix("0x").or(text.strip_prefix("0X")) {
        Some(digits) => u64::from_str_radix(digits, 16).ok(),
        None => text.parse().ok(),
    }
    .ok_or_else(|| format!("`{text}` is not a number (0x… or decimal)"))
}

/// The first of `names` that is installed.
fn installed(names: &[&str]) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    names.iter().find_map(|name| {
        std::env::split_paths(&path)
            .map(|dir| dir.join(name))
            .find(|file| file.is_file())
    })
}

/// The STM32 named in a project's files, as `STM32F407VG`.
fn chip_in(root: &Path, files: &[String]) -> Option<(String, String)> {
    static CHIP: OnceLock<Regex> = OnceLock::new();
    let chip = CHIP.get_or_init(|| {
        Regex::new(r"(?i)\bstm32([a-z]\d[0-9a-z]\d|[a-z]{2}\d{2})([a-z]{2})?").expect("chip regex")
    });
    let tells = |file: &str| {
        let name = file.rsplit('/').next().unwrap_or(file).to_lowercase();
        name == "platformio.ini"
            || name == "cmakelists.txt"
            || name == "makefile"
            || name == "cargo.toml"
            || [".ioc", ".ld", ".cmake"]
                .iter()
                .any(|end| name.ends_with(end))
    };
    files.iter().filter(|file| tells(file)).find_map(|file| {
        let text = format!("{file}\n{}", read_text(&root.join(file)).ok()?);
        let found = chip.find(&text)?;
        Some((found.as_str().to_uppercase(), file.clone()))
    })
}

fn status(root: &Path) -> Value {
    let files = code_search::list_files(root);
    let has = |name: &str| {
        files
            .iter()
            .any(|file| file == name || file.ends_with(&format!("/{name}")))
    };
    let arm_build = files.iter().any(|file| {
        (file.ends_with("CMakeLists.txt") || file.ends_with(".cmake") || file.ends_with("Makefile"))
            && read_text(&root.join(file)).is_ok_and(|text| text.contains("arm-none-eabi"))
    });
    let thumb = read_text(&root.join(".cargo/config.toml"))
        .ok()
        .and_then(|text| {
            let at = text.find("thumb")?;
            let target = text[at..]
                .chars()
                .take_while(|c| c.is_alphanumeric() || matches!(c, '-' | '.'));
            Some(target.collect::<String>())
        });
    let (kind, build, needed): (&str, &str, &[&str]) = if has("platformio.ini") {
        ("PlatformIO", "pio run", &["pio"])
    } else if thumb.is_some() {
        ("Cargo", "cargo build --release", &["cargo"])
    } else if has("CMakeLists.txt") && arm_build {
        (
            "CMake",
            "cmake -B build && cmake --build build",
            &["cmake", "arm-none-eabi-gcc"],
        )
    } else if has("Makefile") && arm_build {
        ("Make", "make", &["make", "arm-none-eabi-gcc"])
    } else {
        ("none recognized", "", &[])
    };
    let chip = chip_in(root, &files);
    let tools = [
        ("compiler", &["arm-none-eabi-gcc"][..]),
        ("disassembler", OBJDUMPS),
        ("debugger", &["arm-none-eabi-gdb", "gdb-multiarch"]),
        ("cmake", &["cmake"]),
        ("platformio", &["pio"]),
        ("openocd", &["openocd"]),
    ]
    .into_iter()
    .map(|(what, names)| {
        let found = installed(names).map_or_else(
            || format!("missing ({})", names.join(" or ")),
            |path| path.display().to_string(),
        );
        (what.to_string(), json!(found))
    })
    .collect::<serde_json::Map<_, _>>();
    let ends = |end: &str| {
        files
            .iter()
            .filter(|file| file.ends_with(end))
            .take(MAX_LISTED)
            .collect::<Vec<_>>()
    };
    json!({
        "project": kind,
        "build": (!build.is_empty()).then_some(build),
        "missing_for_build": needed.iter().filter(|name| installed(&[name]).is_none()).collect::<Vec<_>>(),
        "chip": chip.as_ref().map(|(chip, _)| chip),
        "chip_from": chip.as_ref().map(|(_, file)| file),
        "rust_target": thumb,
        "tools": tools,
        "svd_files": ends(".svd"),
        "linker_scripts": ends(".ld"),
        "note": "Nothing was installed or changed. Install what is missing only if the user wants it.",
    })
}

fn size(file: &Path, input: &Input) -> Result<Value, String> {
    let data = std::fs::read(file).map_err(|error| format!("{}: {error}", file.display()))?;
    let image = elf::parse(&data)?;
    let mut regions = match &input.memory {
        Some(memory) => elf::regions(&read_text(&runtime::expand_home(memory))?),
        None => Vec::new(),
    };
    if input.memory.is_some() && regions.is_empty() {
        return Err("no memory regions with plain numbers in that file".to_string());
    }
    for (name, start, limit) in [
        ("flash", 0x0800_0000, input.flash_bytes),
        ("RAM", 0x2000_0000, input.ram_bytes),
    ] {
        if let Some(length) = limit {
            regions.retain(|region| region.start != start);
            regions.push(elf::Region {
                name: name.to_string(),
                start,
                length,
            });
        }
    }
    let mut over = Vec::new();
    let rows = regions
        .iter()
        .map(|region| {
            // Counted past its end too, or an image that is too large looks fine.
            let whole = elf::Region {
                length: region.length.max(0x0800_0000),
                ..region.clone()
            };
            let next = regions
                .iter()
                .filter(|other| other.start > region.start)
                .map(|other| other.start - region.start)
                .min()
                .unwrap_or(u64::MAX);
            let whole = elf::Region {
                length: whole.length.min(next),
                ..whole
            };
            let used = elf::used(&image, &whole);
            if used > region.length {
                over.push(format!("{} by {} bytes", region.name, used - region.length));
            }
            json!({
                "region": region.name,
                "start": hex(region.start),
                "used": used,
                "of": region.length,
                "percent": (used * 1000 / region.length.max(1)) as f64 / 10.0,
            })
        })
        .collect::<Vec<_>>();
    let stored: u64 = image.segments.iter().map(|s| u64::from(s.stored)).sum();
    Ok(json!({
        "arm": image.arm,
        "image_bytes": stored,
        "regions": rows,
        "fits": (!regions.is_empty()).then_some(over.is_empty()),
        "over_budget": over,
        "largest_symbols": image.symbols.iter().filter(|symbol| symbol.size > 0).take(MAX_LISTED).map(|symbol| {
            format!("{}  {} bytes at {}", symbol.name, symbol.size, hex(symbol.at.into()))
        }).collect::<Vec<_>>(),
        "note": if regions.is_empty() {
            "No limits known: pass memory (a linker script or .map), or flash_bytes and ram_bytes."
        } else {
            "RAM is what is reserved when linking; the stack and heap in use are not known from the image."
        },
    }))
}

const OBJDUMPS: &[&str] = &["arm-none-eabi-objdump", "llvm-objdump", "rust-objdump"];

fn disassembly(file: &Path, symbol: Option<&str>) -> Result<Value, String> {
    let symbol = symbol.ok_or("symbol is required")?;
    let data = std::fs::read(file).map_err(|error| format!("{}: {error}", file.display()))?;
    let image = elf::parse(&data)?;
    let found = image
        .symbols
        .iter()
        .find(|found| found.name == symbol)
        .ok_or_else(|| format!("no symbol `{symbol}` in the image"))?;
    let tool = installed(OBJDUMPS).ok_or_else(|| {
        format!(
            "no disassembler for ARM is installed ({})",
            OBJDUMPS.join(" or ")
        )
    })?;
    let (start, end) = (found.at, found.at.saturating_add(found.size.max(2)));
    let mut command = Command::new(&tool);
    command
        .arg("-d")
        .arg(format!("--start-address={start:#x}"))
        .arg(format!("--stop-address={end:#x}"))
        .arg(file)
        .stdin(Stdio::null());
    let text = finish(&mut command, Duration::from_secs(60))?;
    let lines = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect::<Vec<_>>();
    Ok(json!({
        "symbol": symbol,
        "address": hex(start.into()),
        "bytes": found.size,
        "disassembler": tool.display().to_string(),
        "code": lines.iter().take(MAX_LINES).copied().collect::<Vec<_>>().join("\n"),
        "lines_not_shown": lines.len().saturating_sub(MAX_LINES),
    }))
}

/// Runs `command` to its end, or until `limit`; its output, both streams.
fn finish(command: &mut Command, limit: Duration) -> Result<String, String> {
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let name = command.get_program().to_string_lossy().into_owned();
    let child = runtime::own_process_group(command)
        .spawn()
        .map_err(|error| format!("{name}: {error}"))?;
    let output =
        runtime::wait_or_stop(child, Some(limit)).map_err(|error| format!("{name}: {error}"))?;
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    if output.status.success() {
        Ok(text)
    } else {
        let tail = text.lines().rev().take(15).collect::<Vec<_>>();
        Err(format!(
            "{name} failed:\n{}",
            tail.into_iter().rev().collect::<Vec<_>>().join("\n")
        ))
    }
}

fn load_svd(root: &Path, file: Option<&str>) -> Result<svd::Device, String> {
    let path = if let Some(file) = file {
        runtime::expand_home(file)
    } else {
        let files = code_search::list_files(root);
        let mut found = files.iter().filter(|file| file.ends_with(".svd"));
        match (found.next(), found.next()) {
            (Some(only), None) => root.join(only),
            (None, _) => return Err("no .svd file in the project: pass svd. They come with the vendor's device pack, and STM32CubeIDE and PlatformIO bring them".to_string()),
            _ => return Err("several .svd files in the project: pass svd".to_string()),
        }
    };
    svd::parse(&read_text(&path)?).map_err(|error| format!("{}: {error}", path.display()))
}

fn register_json(register: &svd::Register, value: Option<u64>) -> Value {
    let fields = register
        .fields
        .iter()
        .map(|field| {
            let high = field.low + field.width.max(1) - 1;
            let mut line = format!("[{high}:{}] {}", field.low, field.name);
            if let Some(value) = value {
                let value = field.of(value);
                line.push_str(&format!(" = {value:#x}"));
                if let Some(name) = field.values.get(&value) {
                    line.push_str(&format!(" ({name})"));
                }
            } else if !field.values.is_empty() {
                let values = field
                    .values
                    .iter()
                    .map(|(value, name)| format!("{value}={name}"))
                    .collect::<Vec<_>>();
                line.push_str(&format!(" {{{}}}", values.join(", ")));
            }
            if !field.description.is_empty() {
                line.push_str(&format!("  {}", field.description));
            }
            line
        })
        .collect::<Vec<_>>();
    json!({
        "register": register.name,
        "address": hex(register.at),
        "access": register.access,
        "reset_value": register.reset.map(hex),
        "reading_changes_it": register.reads_change,
        "description": register.description,
        "fields": fields,
    })
}

fn lookup(device: &svd::Device, input: &Input) -> Result<Value, String> {
    let value = input.value.as_deref().map(parse_hex).transpose()?;
    let Some(query) = input.query.as_deref().map(str::trim) else {
        let listed = device
            .peripherals
            .iter()
            .map(|(name, base)| format!("{name} {}", hex(*base)))
            .collect::<Vec<_>>();
        return Ok(json!({ "device": device.name, "peripherals": listed }));
    };
    if let Some(register) = device.register(query) {
        let mut found = register_json(register, value);
        found["device"] = json!(device.name);
        return Ok(found);
    }
    let prefix = format!("{}.", query.to_lowercase());
    let registers = device
        .registers
        .iter()
        .filter(|register| register.name.to_lowercase().starts_with(&prefix))
        .map(|register| {
            format!(
                "{} {}  {}",
                register.name,
                hex(register.at),
                register.description
            )
        })
        .collect::<Vec<_>>();
    if registers.is_empty() {
        return Err(format!(
            "{} has no register or peripheral {query}",
            device.name
        ));
    }
    Ok(json!({ "device": device.name, "registers": registers }))
}

/// What a pin of an STM32F4 needs to drive an output, where the code does
/// it, and what the board says.
fn pin(root: &Path, input: &Input) -> Result<Value, String> {
    let device = load_svd(root, input.svd.as_deref())?;
    if !device.name.to_uppercase().starts_with("STM32F4") {
        return Err(format!(
            "pin knows the STM32F4 only, and the SVD is of {}; use svd to look up its registers",
            device.name
        ));
    }
    let name = input
        .pin
        .as_deref()
        .unwrap_or_default()
        .trim()
        .to_uppercase();
    let (port, number) = name
        .strip_prefix('P')
        .and_then(|rest| Some((rest.chars().next()?, rest.get(1..)?.parse::<u32>().ok()?)))
        .filter(|(port, number)| ('A'..='K').contains(port) && *number < 16)
        .ok_or("pin must be like PA5")?;
    let wanted = |register: &str| {
        device
            .register(register)
            .ok_or_else(|| format!("the SVD has no {register}"))
    };
    let clock = wanted("RCC.AHB1ENR")?;
    let moder = wanted(&format!("GPIO{port}.MODER"))?;
    let output = wanted(&format!("GPIO{port}.ODR"))?;
    let low = port.to_ascii_lowercase();
    let at = |register: &svd::Register| format!(r"(?i:0x{:x})\b", register.at);
    let code = |what: &str| find_lines(root, what);
    let on_port = format!(r"GPIO{port}\s*(?:->|,)\s*");
    let in_code = json!({
        "clock": code(&format!(r"\bGPIO{port}EN\b|RCC_AHB1ENR_GPIO{port}EN|GPIO{port}_CLK_ENABLE|\bgpio{low}\.split|{}", at(clock)))?,
        "mode": code(&format!(r"\bGPIO{port}\s*->\s*MODER|GPIO_MODER_MODER?{number}\b|HAL_GPIO_Init\(GPIO{port}|\bp{low}{number}\.into_|{}", at(moder)))?,
        "output": code(&format!(r"{on_port}(?:ODR|BSRR|GPIO_PIN_{number}\b)|\bp{low}{number}\.(?:set_|toggle)|{}", at(output)))?,
    });
    let read = |register: &svd::Register| {
        input
            .values
            .iter()
            .find(|(name, _)| {
                device
                    .register(name)
                    .is_some_and(|found| found.at == register.at)
            })
            .map(|(_, value)| parse_hex(value))
            .transpose()
    };
    let port_bit = u32::from(port) - u32::from('A');
    let mut measured = Vec::new();
    let mut problems = Vec::new();
    let clock_on = read(clock)?.map(|value| value >> port_bit & 1 == 1);
    if let Some(on) = clock_on {
        measured.push(format!(
            "GPIO{port} clock: {}",
            if on { "on" } else { "off" }
        ));
        if !on {
            problems.push(format!("The clock of GPIO{port} is off ({} bit {port_bit}): writes to its registers have no effect and reads give 0, so the other values below say nothing. Turn it on before setting the mode.", clock.name));
        }
    }
    if let Some(value) = read(moder)? {
        let mode = ["input", "output", "alternate function", "analog"]
            [usize::try_from(value >> (2 * number) & 3).unwrap_or(0)];
        measured.push(format!("{name} mode: {mode}"));
        if mode != "output" && clock_on != Some(false) {
            problems.push(format!(
                "{name} is set to {mode}, not output ({} bits {}:{}).",
                moder.name,
                2 * number + 1,
                2 * number
            ));
        }
    }
    if let Some(value) = read(output)? {
        let level = if value >> number & 1 == 1 {
            "high"
        } else {
            "low"
        };
        measured.push(format!("{name} output register: {level}"));
    }
    Ok(json!({
        "pin": name,
        "needs": [
            format!("{} ({}) bit {port_bit} = 1: clock of GPIO{port}", clock.name, hex(clock.at)),
            format!("{} ({}) bits {}:{} = 01: output", moder.name, hex(moder.at), 2 * number + 1, 2 * number),
            format!("{} ({}) bit {number}: the level", output.name, hex(output.at)),
        ],
        "in_code": in_code,
        "in_code_means": "lines of the source that name these registers; whether they run is not known",
        "measured": if measured.is_empty() { json!("nothing: no values from a board were given") } else { json!(measured) },
        "problems": problems,
    }))
}

/// Source lines that match, as `file:line  text`.
fn find_lines(root: &Path, pattern: &str) -> Result<Vec<String>, String> {
    let pattern = Regex::new(pattern).map_err(|error| error.to_string())?;
    let source = |file: &str| {
        [".c", ".h", ".cpp", ".hpp", ".cc", ".rs", ".s", ".S", ".ino"]
            .iter()
            .any(|end| file.ends_with(end))
    };
    let mut found = Vec::new();
    for file in code_search::list_files(root) {
        if !source(&file) {
            continue;
        }
        let Ok(text) = read_text(&root.join(&file)) else {
            continue;
        };
        for (number, line) in text.lines().enumerate() {
            if pattern.is_match(line) {
                found.push(format!("{file}:{}  {}", number + 1, line.trim()));
                if found.len() >= MAX_LISTED {
                    return Ok(found);
                }
            }
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("src/embedded/testdata")
    }

    fn path(name: &str) -> Option<String> {
        Some(data().join(name).display().to_string())
    }

    #[test]
    fn an_image_is_measured_against_the_chips_memory() {
        let mut input = Input {
            memory: path("blinky.ld"),
            ..Input::default()
        };
        let image = data().join("blinky.elf");
        let fits = size(&image, &input).unwrap();
        assert_eq!((&fits["arm"], &fits["fits"]), (&json!(true), &json!(true)));
        // Code 8 + 0x92, and .data once in flash and once in RAM.
        assert_eq!(fits["regions"][0]["used"], 8 + 0x92 + 4);
        assert_eq!(fits["regions"][1]["used"], 8);
        assert!(fits["largest_symbols"][0]
            .as_str()
            .unwrap()
            .starts_with("Reset_Handler  82 bytes"));
        input.flash_bytes = Some(100);
        let over = size(&image, &input).unwrap();
        assert_eq!(over["fits"], false);
        assert_eq!(over["over_budget"], json!(["flash by 58 bytes"]));
        let unknown = size(&image, &Input::default()).unwrap();
        assert_eq!(unknown["fits"], Value::Null);
    }

    #[test]
    fn a_pin_is_judged_by_the_code_and_apart_from_it_by_the_board() {
        let ask = |values: &[(&str, &str)]| {
            let input = Input {
                svd: path("stm32f407-few.svd"),
                pin: Some("pa5".to_string()),
                values: values
                    .iter()
                    .map(|(name, value)| (name.to_string(), value.to_string()))
                    .collect(),
                ..Input::default()
            };
            pin(&data(), &input).unwrap()
        };
        let still = ask(&[]);
        for (what, line) in [
            ("clock", "RCC_AHB1ENR"),
            ("mode", "GPIOA_MODER"),
            ("output", "GPIOA_ODR"),
        ] {
            assert!(
                still["in_code"][what][0].as_str().unwrap().contains(line),
                "{still}"
            );
        }
        assert!(still["measured"].as_str().unwrap().starts_with("nothing"));
        let off = ask(&[("RCC.AHB1ENR", "0x00100000"), ("GPIOA.MODER", "0x0")]);
        assert_eq!(off["problems"].as_array().unwrap().len(), 1, "{off}");
        assert!(off["problems"][0]
            .as_str()
            .unwrap()
            .contains("clock of GPIOA is off"));
        let input = ask(&[("RCC.AHB1ENR", "0x00100001"), ("GPIOA.MODER", "0xA8000000")]);
        assert!(input["problems"][0]
            .as_str()
            .unwrap()
            .contains("set to input"));
        let good = ask(&[
            ("RCC.AHB1ENR", "0x00100001"),
            ("0x40020000", "0xA8000400"),
            ("GPIOA.ODR", "0x20"),
        ]);
        assert_eq!(good["problems"], json!([]));
        assert!(good["measured"]
            .to_string()
            .contains("output register: high"));
    }

    #[test]
    fn the_chip_is_found_in_the_projects_files() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("platformio.ini"),
            "[env:x]\nboard_build.mcu = stm32f407vgt6\n",
        )
        .unwrap();
        let found = status(dir.path());
        assert_eq!(
            (&found["project"], &found["chip"]),
            (&json!("PlatformIO"), &json!("STM32F407VG"))
        );
        assert_eq!(found["chip_from"], "platformio.ini");
    }

    /// Runs only where a disassembler for ARM is installed.
    #[test]
    fn one_function_is_disassembled() {
        match disassembly(&data().join("blinky.elf"), Some("led_toggle")) {
            Ok(found) => {
                let code = found["code"].as_str().unwrap();
                assert!(
                    code.contains("led_toggle") && !code.contains("<led_init>:"),
                    "{code}"
                );
            }
            Err(error) => assert!(
                error.contains("disassembler") || error.contains("failed"),
                "{error}"
            ),
        }
        assert!(disassembly(&data().join("blinky.elf"), Some("nope"))
            .unwrap_err()
            .contains("no symbol"));
    }
}

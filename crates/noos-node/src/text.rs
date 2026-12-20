use std::time::Duration;

use crate::{Exposed, GpuMemory, Hardware, NodeId, Pong, Resources, Route, Usage};

const RESOURCE_LABEL: usize = 8;

pub(crate) fn label(input: &str, max_len: usize) -> Option<String> {
    is_label(input, max_len).then(|| input.to_owned())
}

fn is_label(input: &str, max_len: usize) -> bool {
    !input.is_empty()
        && input.chars().count() <= max_len
        && input
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        && !input.starts_with('-')
        && !input.ends_with('-')
}

#[must_use]
pub fn format_rtt(rtt: Duration) -> String {
    format!("{:.1} ms", rtt.as_secs_f64() * 1000.0)
}

#[must_use]
pub fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KiB", "MiB", "GiB", "TiB"];

    let bytes = u128::from(bytes);
    let mut unit = None;
    for (power, name) in UNITS.iter().enumerate() {
        let size = 1u128 << (10 * (power + 1));
        if bytes >= size {
            unit = Some((size, *name));
        }
    }

    let Some((size, name)) = unit else {
        return format!("{bytes} B");
    };
    let tenths = (bytes * 20 + size) / (size * 2);
    format!("{}.{} {name}", tenths / 10, tenths % 10)
}

#[must_use]
pub fn route_word(route: Route) -> &'static str {
    match route {
        Route::Direct => "direct",
        Route::Relayed => "relayed",
    }
}

pub fn hardware_lines(hardware: Option<&Hardware>, usage: &Usage) -> String {
    use std::fmt::Write as _;
    let Some(hardware) = hardware else {
        return "unknown\n".to_owned();
    };
    let mut lines = String::new();
    let mut line = |label: &str, value: &str| {
        let _ = writeln!(lines, "{label:RESOURCE_LABEL$}{value}");
    };

    let arch = hardware.arch.as_deref().unwrap_or("unknown");
    line("system", &format!("{} {arch}", hardware.os));

    let cpu = match &hardware.cpu {
        Some(cpu) => match cpu.cores {
            Some(cores) => format!("{}, {cores} cores, {} threads", cpu.model, cpu.threads),
            None => format!("{}, {} threads", cpu.model, cpu.threads),
        },
        None => "unknown".to_owned(),
    };
    line("cpu", &cpu);
    let busy = usage
        .busy
        .map_or("unknown".to_owned(), |busy| format!("{busy}%"));
    line("busy", &busy);

    let memory = hardware.memory.map_or("unknown".to_owned(), format_size);
    line("memory", &memory);
    let free = usage.free.map_or("unknown".to_owned(), format_size);
    line("free", &free);

    for disk in &hardware.disks {
        line(
            "disk",
            &format!("{} at {}", format_size(disk.size), disk.path),
        );
    }

    let from_nvidia_smi = hardware.os == "linux";
    for (at, gpu) in hardware.gpus.iter().enumerate() {
        let memory = match gpu.memory {
            GpuMemory::Bytes(bytes) => format_size(bytes),
            GpuMemory::Shared => "shared memory".to_owned(),
            GpuMemory::Unknown => "unknown".to_owned(),
        };
        let mut shown = format!("{}, {memory}", gpu.name);
        if from_nvidia_smi {
            let free = usage.gpus.get(at).copied().flatten();
            let free = free.map_or("unknown".to_owned(), format_size);
            let _ = write!(shown, ", {free} free");
        }
        line("gpu", &shown);
    }

    lines
}

#[must_use]
pub fn resources_text(this: NodeId, resources: &Resources) -> String {
    use std::fmt::Write as _;
    let mut text = format!("{this} (self)\n");
    text.push_str(&indented(&hardware_lines(
        Some(&resources.hardware),
        &resources.usage,
    )));

    let mut members: Vec<_> = resources.members.iter().collect();
    members.sort_by_key(|member| member.node);
    for member in members {
        let _ = writeln!(text, "\n{}", member.node);
        text.push_str(&indented(&hardware_lines(
            member.hardware.as_ref(),
            &member.usage,
        )));
    }

    text
}

fn indented(lines: &str) -> String {
    use std::fmt::Write as _;
    lines.lines().fold(String::new(), |mut text, line| {
        let _ = writeln!(text, "  {line}");
        text
    })
}

#[must_use]
pub fn ping_line(node: NodeId, pong: &Pong) -> String {
    let post_quantum = if pong.post_quantum {
        ", post-quantum"
    } else {
        ""
    };
    format!(
        "{}: {}, {}{post_quantum}\n",
        node.fmt_short(),
        format_rtt(pong.rtt),
        route_word(pong.route),
    )
}

#[must_use]
pub fn exposed_text(sockets: &[Exposed]) -> String {
    use std::fmt::Write as _;
    let width = sockets
        .iter()
        .map(|socket| socket.name.as_str().len())
        .max()
        .unwrap_or(0)
        + 2;
    sockets.iter().fold(String::new(), |mut text, socket| {
        let _ = writeln!(text, "{:width$}{}", socket.name.as_str(), socket.address);
        text
    })
}

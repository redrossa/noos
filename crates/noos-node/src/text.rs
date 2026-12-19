//! The text `noos resources`, `noos ping` and `noos exposed` print, in one place, so that the CLI
//! and the file tree a node serves (see the `tree` module) say the same thing.

use std::time::Duration;

use crate::{Exposed, GpuMemory, Hardware, NodeId, Pong, Resources, Route, Usage};

/// How wide `noos resources` pads each line's label, after the two spaces it is indented by.
const RESOURCE_LABEL: usize = 8;

/// A round-trip time as `noos ping` prints it: milliseconds with one decimal place.
///
/// One decimal place keeps a link faster than a millisecond (a reused connection on one
/// machine) from reading as `0 ms`, without implying more accuracy than the measurement has.
#[must_use]
pub fn format_rtt(rtt: Duration) -> String {
    format!("{:.1} ms", rtt.as_secs_f64() * 1000.0)
}

/// A size in bytes as `noos resources` prints it: the largest of B, KiB, MiB, GiB and TiB in
/// which it is at least 1, with one decimal, halves rounded up, and bytes with none.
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
    // Tenths of the unit, with a half rounded up: (bytes * 10 / size), rounded.
    let tenths = (bytes * 20 + size) / (size * 2);
    format!("{}.{} {name}", tenths / 10, tenths % 10)
}

/// The words for a route, in the lower case of a column rather than the name of a variant.
#[must_use]
pub fn route_word(route: Route) -> &'static str {
    match route {
        Route::Direct => "direct",
        Route::Relayed => "relayed",
    }
}

/// The lines of one node's block in `noos resources` after its first, without the two spaces
/// they are indented by, each ending in a newline: system, CPU and how busy it is, memory and how
/// much is free, then each disk and GPU. A node whose hardware isn't known is `unknown`.
///
/// A GPU `nvidia-smi` lists, which on Linux is every one, ends with its free memory. A Mac's
/// GPUs come from `system_profiler`, which says nothing of what is free, so their lines don't.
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

/// What `noos resources` prints: one block per node, this node first, as its full ID and
/// ` (self)`, then every member by node ID, with an empty line between blocks. Each block's lines
/// after its first are [`hardware_lines`], indented by two spaces.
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

/// Each line of `lines` indented by two spaces.
fn indented(lines: &str) -> String {
    use std::fmt::Write as _;
    lines.lines().fold(String::new(), |mut text, line| {
        let _ = writeln!(text, "  {line}");
        text
    })
}

/// The line `noos ping` prints for `pong`, an answer from `node`, and a newline: the node's short
/// ID, the round trip, the route, and `, post-quantum` when the connection's keys were agreed with
/// X25519MLKEM768.
#[must_use]
pub fn ping_line(node: NodeId, pong: &Pong) -> String {
    // Only a connection agreed with X25519MLKEM768 says so: a member on 0.1.14 or earlier gets
    // the line it always had.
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

/// What `noos exposed` prints for `sockets`, in the order given: one line each, the name padded
/// to the longest name's length plus two, then its path or address. Nothing at all for none.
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

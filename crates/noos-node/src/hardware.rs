//! What a node reports about the machine it runs on, as `noos resources` prints it.
//!
//! A node reads its machine once, as it starts ([`probe`](crate::probe)), and keeps what it
//! read for as long as it runs. It gives that to the members of its network, and keeps what
//! each member gave it, so one node can say what the whole network has.
//!
//! These are values, not text: a node passes them to its members and to the CLI as they
//! are, and the CLI decides how they read. A value the machine could not report is `None`,
//! and a list item whose values could not all be read is not in the list.

use serde::{Deserialize, Serialize};

use crate::NodeId;

/// The hardware of one machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hardware {
    /// The operating system: `linux`, `macos` or `windows`.
    pub os: String,
    /// The machine's processor architecture, `x86_64` or `aarch64`, or `None` when the
    /// machine could not say or names another one.
    pub arch: Option<String>,
    /// The processor, or `None` when its model or its thread count could not be read.
    pub cpu: Option<Cpu>,
    /// The total memory, in bytes, or `None` when it could not be read.
    pub memory: Option<u64>,
    /// Every disk, one per device, ordered by mount path, compared byte by byte.
    pub disks: Vec<Disk>,
    /// Every GPU the machine lists, in the order it lists them.
    pub gpus: Vec<Gpu>,
}

/// A machine's processor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cpu {
    /// The model, as the machine names it.
    pub model: String,
    /// How many physical cores it has, or `None` when that could not be read.
    pub cores: Option<u32>,
    /// How many hardware threads the node may run on.
    pub threads: u32,
}

/// One disk: a device, at the shortest path it is mounted at.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Disk {
    /// Where it is mounted, decoded.
    pub path: String,
    /// Its total size, in bytes.
    pub size: u64,
}

/// One GPU.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Gpu {
    /// The GPU's name, as the machine names it.
    pub name: String,
    /// Its memory.
    pub memory: GpuMemory,
}

/// How much memory a GPU has.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum GpuMemory {
    /// Memory of its own, this many bytes.
    Bytes(u64),
    /// Memory it shares with the processor, as integrated GPUs on macOS do.
    Shared,
    /// The machine lists the GPU but not its memory.
    Unknown,
}

/// What a node reports for `noos resources`: its own hardware, and each member's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resources {
    /// This node's hardware, as it read it when it started.
    pub hardware: Hardware,
    /// Every other member of this node's network, sorted by node ID. Empty in no network.
    pub members: Vec<MemberHardware>,
}

/// One member in [`Resources`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemberHardware {
    /// The member.
    pub node: NodeId,
    /// The hardware the member last gave this node, or `None` when it has given none since
    /// it last joined.
    pub hardware: Option<Hardware>,
}

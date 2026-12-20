use serde::{Deserialize, Serialize};

use crate::NodeId;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hardware {
    pub os: String,
    pub arch: Option<String>,
    pub cpu: Option<Cpu>,
    pub memory: Option<u64>,
    pub disks: Vec<Disk>,
    pub gpus: Vec<Gpu>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cpu {
    pub model: String,
    pub cores: Option<u32>,
    pub threads: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Disk {
    pub path: String,
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Gpu {
    pub name: String,
    pub memory: GpuMemory,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum GpuMemory {
    Bytes(u64),
    Shared,
    Unknown,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    pub busy: Option<u8>,
    pub free: Option<u64>,
    pub gpus: Vec<Option<u64>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resources {
    pub hardware: Hardware,
    pub usage: Usage,
    pub members: Vec<MemberHardware>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemberHardware {
    pub node: NodeId,
    pub hardware: Option<Hardware>,
    pub usage: Usage,
}

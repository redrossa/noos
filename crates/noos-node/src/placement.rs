//! Where `noos run` without a node ID, and a run started through the file tree's root `run/new`,
//! runs its command: this node or a member with room for it.
//!
//! # The problem
//!
//! `noos run --memory 16GiB -- train` names no node, so noos has to pick one. It knows what each
//! node has free from `noos resources`: this node's own usage, and the usage each member gave in
//! the last 30 seconds. A member that gave none lately has every value unknown.
//!
//! # The rule
//!
//! A node fits when it has room for every requirement given:
//!
//! - `--cpus <N>`: at least `N` free threads, the threads of its `cpu` line times one minus its
//!   `busy` share, rounded down. 12 threads 25% busy is 9 free threads.
//! - `--memory <SIZE>`: at least `SIZE` bytes of `free` memory, as the node measured it, not as
//!   `noos resources` rounds it.
//! - `--gpu-memory <SIZE>`: one GPU with at least `SIZE` bytes free.
//!
//! A requirement that isn't given always fits, and an unknown value never fits one that is.
//!
//! This node goes first when it fits. Then the members that fit, by most free memory, most free
//! threads, and smallest node ID, in that order. A member whose free memory or threads are unknown
//! goes after those whose values are known.

use std::cmp::Ordering;

use crate::{Error as NodeError, Hardware, NodeId, Resources, Usage};

/// What a command needs of the node it runs on. `None` is a requirement that isn't given.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Needs {
    /// Free threads, `--cpus`.
    pub cpus: Option<u64>,
    /// Free memory in bytes, `--memory`.
    pub memory: Option<u64>,
    /// Free memory in bytes on one GPU, `--gpu-memory`.
    pub gpu_memory: Option<u64>,
}

/// A node a command may run on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    /// This node, which runs the command itself.
    Here,
    /// A member.
    Member(NodeId),
}

/// `--cpus`: a whole number from 1, in decimal digits alone.
pub fn parse_cpus(input: &str) -> Result<u64, String> {
    match whole_number(input) {
        Some(0) => Err("expected a whole number from 1".to_owned()),
        Some(cpus) => Ok(cpus),
        None => Err("expected a whole number from 1".to_owned()),
    }
}

/// `--memory` and `--gpu-memory`: a whole number followed by `B`, `KiB`, `MiB`, `GiB` or `TiB`,
/// with nothing between them, such as `16GiB`, in bytes.
pub fn parse_size(input: &str) -> Result<u64, String> {
    const UNITS: [(&str, u32); 5] = [("KiB", 10), ("MiB", 20), ("GiB", 30), ("TiB", 40), ("B", 0)];
    let expected =
        || "expected a whole number followed by B, KiB, MiB, GiB or TiB, such as 16GiB".to_owned();

    let (number, shift) = UNITS
        .iter()
        .find_map(|(unit, shift)| input.strip_suffix(unit).map(|number| (number, *shift)))
        .ok_or_else(expected)?;
    let number = whole_number(number).ok_or_else(expected)?;
    number
        .checked_mul(1 << shift)
        .ok_or_else(|| "the size is too big".to_owned())
}

/// `input` as a whole number written in decimal digits alone, or `None`: no sign, space or
/// decimal point, and not too big for a `u64`.
fn whole_number(input: &str) -> Option<u64> {
    if input.is_empty() || !input.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    input.parse().ok()
}

/// How many threads a node has free: its threads times one minus its busy share, rounded down.
/// `None` when either is unknown.
pub fn free_threads(hardware: Option<&Hardware>, usage: &Usage) -> Option<u64> {
    let threads = u64::from(hardware?.cpu.as_ref()?.threads);
    let busy = u64::from(usage.busy?.min(100));
    Some(threads * (100 - busy) / 100)
}

/// Whether a node with `hardware` and `usage` has room for `needs`.
pub fn fits(needs: &Needs, hardware: Option<&Hardware>, usage: &Usage) -> bool {
    let cpus = needs
        .cpus
        .is_none_or(|cpus| free_threads(hardware, usage).is_some_and(|free| free >= cpus));
    let memory = needs
        .memory
        .is_none_or(|memory| usage.free.is_some_and(|free| free >= memory));
    let gpu_memory = needs.gpu_memory.is_none_or(|memory| {
        usage
            .gpus
            .iter()
            .any(|free| free.is_some_and(|free| free >= memory))
    });
    cpus && memory && gpu_memory
}

/// The nodes to try for `needs`, in order: this node when it fits, then every member that fits,
/// by most free memory, most free threads and smallest node ID. Empty when none fits.
pub fn places(needs: &Needs, resources: &Resources) -> Vec<Place> {
    let mut members: Vec<_> = resources
        .members
        .iter()
        .filter(|member| fits(needs, member.hardware.as_ref(), &member.usage))
        .map(|member| {
            let threads = free_threads(member.hardware.as_ref(), &member.usage);
            (member.node, member.usage.free, threads)
        })
        .collect();
    members.sort_by(|(a, a_free, a_threads), (b, b_free, b_threads)| {
        most_first(*a_free, *b_free)
            .then(most_first(*a_threads, *b_threads))
            .then(a.cmp(b))
    });

    let here = fits(needs, Some(&resources.hardware), &resources.usage).then_some(Place::Here);
    here.into_iter()
        .chain(members.into_iter().map(|(node, _, _)| Place::Member(node)))
        .collect()
}

/// Whether a member that failed to start a run with `err` is passed over for the next one: it
/// can't be reached, or doesn't accept `noos run` from this node.
pub fn tries_next(err: &NodeError) -> bool {
    matches!(
        err,
        NodeError::Unreachable { .. }
            | NodeError::Timeout { .. }
            | NodeError::Rejected { .. }
            | NodeError::DoesNotAcceptRuns { .. }
    )
}

/// Known values before unknown ones, and larger known values first.
fn most_first(a: Option<u64>, b: Option<u64>) -> Ordering {
    match (a, b) {
        (Some(a), Some(b)) => b.cmp(&a),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

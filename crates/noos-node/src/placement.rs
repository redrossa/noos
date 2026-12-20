use std::cmp::Ordering;

use crate::{Error as NodeError, Hardware, NodeId, Resources, Usage};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Needs {
    pub cpus: Option<u64>,
    pub memory: Option<u64>,
    pub gpu_memory: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    Here,
    Member(NodeId),
}

pub fn parse_cpus(input: &str) -> Result<u64, String> {
    match whole_number(input) {
        Some(0) | None => Err("expected a whole number from 1".to_owned()),
        Some(cpus) => Ok(cpus),
    }
}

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

fn whole_number(input: &str) -> Option<u64> {
    if input.is_empty() || !input.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    input.parse().ok()
}

#[must_use]
pub fn free_threads(hardware: Option<&Hardware>, usage: &Usage) -> Option<u64> {
    let threads = u64::from(hardware?.cpu.as_ref()?.threads);
    let busy = u64::from(usage.busy?.min(100));
    Some(threads * (100 - busy) / 100)
}

#[must_use]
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

#[must_use]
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

#[must_use]
pub fn members(places: &[Place]) -> Vec<NodeId> {
    places
        .iter()
        .filter_map(|place| match place {
            Place::Member(node) => Some(*node),
            Place::Here => None,
        })
        .collect()
}

#[must_use]
pub fn tries_next(err: &NodeError) -> bool {
    matches!(
        err,
        NodeError::Unreachable { .. }
            | NodeError::Timeout { .. }
            | NodeError::Rejected { .. }
            | NodeError::DoesNotAcceptRuns { .. }
    )
}

fn most_first(a: Option<u64>, b: Option<u64>) -> Ordering {
    match (a, b) {
        (Some(a), Some(b)) => b.cmp(&a),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

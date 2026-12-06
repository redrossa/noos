//! Where `noos run` without a node ID runs its command: this node or a member with room for it.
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

use noos_node::{Error as NodeError, Hardware, NodeId, Resources, Usage};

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
    /// This node, which runs the command itself, in the current folder.
    Here,
    /// A member, which runs it in a copy of the current folder.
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

#[cfg(test)]
mod tests {
    use noos_node::{Cpu, Gpu, GpuMemory, MemberHardware};

    use super::*;

    const GIB: u64 = 1 << 30;

    /// A Linux machine with `threads` threads and one GPU per entry of `gpus`.
    fn hardware(threads: u32, gpus: usize) -> Hardware {
        Hardware {
            os: "linux".to_owned(),
            arch: Some("x86_64".to_owned()),
            cpu: Some(Cpu {
                model: "CPU".to_owned(),
                cores: None,
                threads,
            }),
            memory: Some(64 * GIB),
            disks: Vec::new(),
            gpus: (0..gpus)
                .map(|_| Gpu {
                    name: "GPU".to_owned(),
                    memory: GpuMemory::Bytes(24 * GIB),
                })
                .collect(),
        }
    }

    fn usage(busy: Option<u8>, free: Option<u64>, gpus: Vec<Option<u64>>) -> Usage {
        Usage { busy, free, gpus }
    }

    fn id(byte: u8) -> NodeId {
        let secret = iroh::SecretKey::from_bytes(&[byte; 32]);
        NodeId::from(secret.public())
    }

    fn member(node: NodeId, hardware: Option<Hardware>, usage: Usage) -> MemberHardware {
        MemberHardware {
            node,
            hardware,
            usage,
        }
    }

    fn needs(cpus: Option<u64>, memory: Option<u64>, gpu_memory: Option<u64>) -> Needs {
        Needs {
            cpus,
            memory,
            gpu_memory,
        }
    }

    #[test]
    fn cpus_is_a_whole_number_from_1() {
        assert_eq!(parse_cpus("1"), Ok(1));
        assert_eq!(parse_cpus("16"), Ok(16));
        for refused in [
            "0", "", "-1", "+1", "1.5", " 1", "1 ", "x", "1e3", "0x10", "١",
        ] {
            assert!(parse_cpus(refused).is_err(), "--cpus {refused:?}");
        }
        assert!(parse_cpus("99999999999999999999999").is_err());
    }

    #[test]
    fn a_size_is_a_whole_number_and_a_binary_unit() {
        assert_eq!(parse_size("0B"), Ok(0));
        assert_eq!(parse_size("512B"), Ok(512));
        assert_eq!(parse_size("3KiB"), Ok(3 << 10));
        assert_eq!(parse_size("8MiB"), Ok(8 << 20));
        assert_eq!(parse_size("16GiB"), Ok(16 << 30));
        assert_eq!(parse_size("2TiB"), Ok(2 << 40));
    }

    #[test]
    fn anything_else_is_not_a_size() {
        for refused in [
            "", "16", "GiB", "16G", "16GB", "16gib", "16 GiB", " 16GiB", "16GiB ", "1.5GiB",
            "-1GiB", "+1GiB", "16PiB", "16KB", "16iB", "0x10GiB", "16GiBB",
        ] {
            assert!(parse_size(refused).is_err(), "{refused:?}");
        }
    }

    #[test]
    fn a_size_too_big_to_count_is_not_a_size() {
        assert!(parse_size("16777216TiB").is_err());
        assert!(parse_size("99999999999999999999B").is_err());
    }

    #[test]
    fn free_threads_are_threads_times_the_idle_share_rounded_down() {
        assert_eq!(
            free_threads(Some(&hardware(12, 0)), &usage(Some(25), None, vec![])),
            Some(9)
        );
        assert_eq!(
            free_threads(Some(&hardware(12, 0)), &usage(Some(0), None, vec![])),
            Some(12)
        );
        assert_eq!(
            free_threads(Some(&hardware(12, 0)), &usage(Some(100), None, vec![])),
            Some(0)
        );
        // 7 * 0.67 = 4.69.
        assert_eq!(
            free_threads(Some(&hardware(7, 0)), &usage(Some(33), None, vec![])),
            Some(4)
        );
        // 3 * 0.5 = 1.5.
        assert_eq!(
            free_threads(Some(&hardware(3, 0)), &usage(Some(50), None, vec![])),
            Some(1)
        );
    }

    #[test]
    fn free_threads_are_unknown_without_threads_or_busy() {
        let mut no_cpu = hardware(12, 0);
        no_cpu.cpu = None;
        assert_eq!(
            free_threads(Some(&no_cpu), &usage(Some(10), None, vec![])),
            None
        );
        assert_eq!(free_threads(None, &usage(Some(10), None, vec![])), None);
        assert_eq!(
            free_threads(Some(&hardware(12, 0)), &Usage::default()),
            None
        );
    }

    #[test]
    fn cpus_fit_with_at_least_that_many_free_threads() {
        let machine = hardware(12, 0);
        let busy = usage(Some(25), None, vec![]);
        assert!(fits(&needs(Some(9), None, None), Some(&machine), &busy));
        assert!(fits(&needs(Some(1), None, None), Some(&machine), &busy));
        assert!(!fits(&needs(Some(10), None, None), Some(&machine), &busy));
    }

    #[test]
    fn memory_fits_with_at_least_that_many_bytes_free() {
        let machine = hardware(12, 0);
        let free = usage(None, Some(16 * GIB), vec![]);
        assert!(fits(
            &needs(None, Some(16 * GIB), None),
            Some(&machine),
            &free
        ));
        assert!(!fits(
            &needs(None, Some(16 * GIB + 1), None),
            Some(&machine),
            &free
        ));
        // Free memory is enough without the hardware's other lines.
        assert!(fits(&needs(None, Some(GIB), None), None, &free));
    }

    #[test]
    fn gpu_memory_fits_with_one_gpu_that_has_that_much_free() {
        let machine = hardware(12, 3);
        let free = usage(None, None, vec![Some(4 * GIB), None, Some(10 * GIB)]);
        assert!(fits(
            &needs(None, None, Some(10 * GIB)),
            Some(&machine),
            &free
        ));
        assert!(fits(&needs(None, None, Some(GIB)), Some(&machine), &free));
        // 4 + 10 is enough between them, but no one GPU has it.
        assert!(!fits(
            &needs(None, None, Some(12 * GIB)),
            Some(&machine),
            &free
        ));
        // No GPU at all.
        let none = usage(None, None, vec![]);
        assert!(!fits(
            &needs(None, None, Some(1)),
            Some(&hardware(12, 0)),
            &none
        ));
    }

    #[test]
    fn a_requirement_that_is_not_given_always_fits() {
        assert!(fits(&Needs::default(), None, &Usage::default()));
        assert!(fits(
            &Needs::default(),
            Some(&hardware(1, 0)),
            &usage(Some(100), Some(0), vec![])
        ));
    }

    #[test]
    fn an_unknown_value_never_fits_a_requirement_that_is_given() {
        let machine = hardware(12, 1);
        let unknown = Usage::default();
        assert!(!fits(&needs(Some(1), None, None), Some(&machine), &unknown));
        assert!(!fits(&needs(None, Some(0), None), Some(&machine), &unknown));
        assert!(!fits(
            &needs(None, None, Some(0)),
            Some(&machine),
            &usage(None, None, vec![None])
        ));
    }

    #[test]
    fn every_requirement_given_must_fit() {
        let machine = hardware(12, 1);
        let known = usage(Some(50), Some(8 * GIB), vec![Some(8 * GIB)]);
        assert!(fits(
            &needs(Some(6), Some(8 * GIB), Some(8 * GIB)),
            Some(&machine),
            &known
        ));
        assert!(!fits(
            &needs(Some(7), Some(8 * GIB), Some(8 * GIB)),
            Some(&machine),
            &known
        ));
        assert!(!fits(
            &needs(Some(6), Some(9 * GIB), Some(8 * GIB)),
            Some(&machine),
            &known
        ));
        assert!(!fits(
            &needs(Some(6), Some(8 * GIB), Some(9 * GIB)),
            Some(&machine),
            &known
        ));
    }

    /// Resources with this node's `usage` on a 12-thread machine, and `members`.
    fn resources(usage: Usage, members: Vec<MemberHardware>) -> Resources {
        Resources {
            hardware: hardware(12, 1),
            usage,
            members,
        }
    }

    #[test]
    fn this_node_goes_first_when_it_fits() {
        let (a, b) = (id(1), id(2));
        let res = resources(
            usage(Some(0), Some(8 * GIB), vec![]),
            vec![
                member(
                    a,
                    Some(hardware(64, 0)),
                    usage(Some(0), Some(64 * GIB), vec![]),
                ),
                member(
                    b,
                    Some(hardware(64, 0)),
                    usage(Some(0), Some(2 * GIB), vec![]),
                ),
            ],
        );

        assert_eq!(
            places(&needs(None, Some(4 * GIB), None), &res),
            [Place::Here, Place::Member(a)]
        );
        assert_eq!(places(&Needs::default(), &res)[0], Place::Here);
    }

    #[test]
    fn members_that_fit_go_by_most_free_memory_then_threads_then_node_id() {
        let mut ids = [id(1), id(2), id(3), id(4)];
        ids.sort();
        let [low, mid, high, top] = ids;
        let res = resources(
            usage(Some(100), Some(GIB), vec![]),
            vec![
                // Most memory.
                member(
                    mid,
                    Some(hardware(4, 0)),
                    usage(Some(0), Some(32 * GIB), vec![]),
                ),
                // Same memory, more threads than `high`.
                member(
                    top,
                    Some(hardware(16, 0)),
                    usage(Some(0), Some(16 * GIB), vec![]),
                ),
                // Same memory and threads: the smaller ID first.
                member(
                    high,
                    Some(hardware(8, 0)),
                    usage(Some(0), Some(16 * GIB), vec![]),
                ),
                member(
                    low,
                    Some(hardware(8, 0)),
                    usage(Some(0), Some(16 * GIB), vec![]),
                ),
            ],
        );

        assert_eq!(
            places(&needs(Some(2), None, None), &res),
            [
                Place::Member(mid),
                Place::Member(top),
                Place::Member(low),
                Place::Member(high)
            ]
        );
    }

    #[test]
    fn members_that_do_not_fit_are_left_out() {
        let (a, b, c) = (id(1), id(2), id(3));
        let res = resources(
            usage(None, None, vec![]),
            vec![
                member(
                    a,
                    Some(hardware(8, 1)),
                    usage(Some(0), Some(GIB), vec![Some(GIB)]),
                ),
                // Not heard from in the last 30 seconds: every value unknown.
                member(b, Some(hardware(64, 1)), Usage::default()),
                // No hardware given.
                member(c, None, usage(Some(0), Some(64 * GIB), vec![])),
            ],
        );

        assert_eq!(
            places(&needs(Some(4), None, None), &res),
            [Place::Member(a)]
        );
        assert_eq!(
            places(&needs(None, Some(GIB), None), &res),
            [Place::Member(c), Place::Member(a)]
        );
        assert_eq!(
            places(&needs(None, None, Some(GIB)), &res),
            [Place::Member(a)]
        );
        assert_eq!(places(&needs(None, None, Some(2 * GIB)), &res), []);
    }

    /// Members whose free memory or threads are unknown, as on a member whose machine doesn't
    /// report them, go after those whose values are known.
    #[test]
    fn unknown_free_memory_or_threads_go_after_known_ones() {
        let mut ids = [id(1), id(2), id(3), id(4)];
        ids.sort();
        let [first, second, third, fourth] = ids;
        let res = resources(
            usage(None, None, vec![]),
            vec![
                // Memory unknown, threads known.
                member(
                    first,
                    Some(hardware(64, 1)),
                    usage(Some(0), None, vec![Some(GIB)]),
                ),
                // Both unknown.
                member(second, None, usage(None, None, vec![Some(GIB)])),
                // Memory known, threads unknown.
                member(third, None, usage(None, Some(GIB), vec![Some(GIB)])),
                // Both known: as much memory as `third`, and fewer threads than `first`.
                member(
                    fourth,
                    Some(hardware(1, 1)),
                    usage(Some(0), Some(GIB), vec![Some(GIB)]),
                ),
            ],
        );

        assert_eq!(
            places(&needs(None, None, Some(GIB)), &res),
            [
                Place::Member(fourth),
                Place::Member(third),
                Place::Member(first),
                Place::Member(second)
            ]
        );
    }

    #[test]
    fn with_no_members_it_is_this_node_or_nothing() {
        let res = resources(usage(Some(0), Some(GIB), vec![Some(GIB)]), Vec::new());

        assert_eq!(
            places(&needs(Some(12), Some(GIB), Some(GIB)), &res),
            [Place::Here]
        );
        assert_eq!(places(&needs(Some(13), None, None), &res), []);
        assert_eq!(places(&needs(None, Some(GIB + 1), None), &res), []);
    }

    #[test]
    fn a_member_that_cannot_be_reached_or_does_not_accept_runs_is_passed_over() {
        let node = id(1);
        assert!(tries_next(&NodeError::Unreachable {
            node,
            reason: "gone".to_owned()
        }));
        assert!(tries_next(&NodeError::DoesNotAcceptRuns { node }));
        assert!(tries_next(&NodeError::Rejected {
            node,
            reason: "not a member".to_owned()
        }));
        assert!(tries_next(&NodeError::Timeout {
            after: std::time::Duration::from_secs(10)
        }));
        assert!(!tries_next(&NodeError::CouldNotStart { node }));
        assert!(!tries_next(&NodeError::NotInNetwork));
    }
}

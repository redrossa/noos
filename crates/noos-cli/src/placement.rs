#[cfg(test)]
use noos_node::{Error as NodeError, Hardware, NodeId, Resources, Usage};
pub use noos_node::{Needs, Place, fits, free_threads, parse_cpus, parse_size, places, tries_next};

#[cfg(test)]
mod tests {
    use noos_node::{Cpu, Gpu, GpuMemory, MemberHardware};

    use super::*;

    const GIB: u64 = 1 << 30;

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
        assert_eq!(
            free_threads(Some(&hardware(7, 0)), &usage(Some(33), None, vec![])),
            Some(4)
        );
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
        assert!(!fits(
            &needs(None, None, Some(12 * GIB)),
            Some(&machine),
            &free
        ));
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
                member(
                    mid,
                    Some(hardware(4, 0)),
                    usage(Some(0), Some(32 * GIB), vec![]),
                ),
                member(
                    top,
                    Some(hardware(16, 0)),
                    usage(Some(0), Some(16 * GIB), vec![]),
                ),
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
                member(b, Some(hardware(64, 1)), Usage::default()),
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

    #[test]
    fn unknown_free_memory_or_threads_go_after_known_ones() {
        let mut ids = [id(1), id(2), id(3), id(4)];
        ids.sort();
        let [first, second, third, fourth] = ids;
        let res = resources(
            usage(None, None, vec![]),
            vec![
                member(
                    first,
                    Some(hardware(64, 1)),
                    usage(Some(0), None, vec![Some(GIB)]),
                ),
                member(second, None, usage(None, None, vec![Some(GIB)])),
                member(third, None, usage(None, Some(GIB), vec![Some(GIB)])),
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

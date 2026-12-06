//! macOS: the host's CPU ticks, from Mach.

use std::sync::OnceLock;

unsafe extern "C" {
    fn mach_host_self() -> u32;
    fn host_statistics(host: u32, flavor: i32, info: *mut i32, count: *mut u32) -> i32;
}

/// `HOST_CPU_LOAD_INFO`, whose answer is `CPU_STATE_MAX` (4) tick counts.
const HOST_CPU_LOAD_INFO: i32 = 3;
const CPU_STATE_MAX: u32 = 4;

/// The host's CPU ticks since it started, which wrap: user, system, idle and nice. `None` when
/// Mach doesn't answer.
pub fn cpu_ticks() -> Option<[u32; 4]> {
    // Each call to `mach_host_self` takes another reference to the port, so it is asked once.
    static HOST: OnceLock<u32> = OnceLock::new();
    // SAFETY: it takes nothing, and returns the host's port.
    let host = *HOST.get_or_init(|| unsafe { mach_host_self() });

    let mut ticks = [0u32; CPU_STATE_MAX as usize];
    let mut count = CPU_STATE_MAX;
    // SAFETY: `ticks` holds `count` integers, which is what this flavor writes.
    let status = unsafe {
        host_statistics(
            host,
            HOST_CPU_LOAD_INFO,
            ticks.as_mut_ptr().cast(),
            &mut count,
        )
    };

    (status == 0 && count == CPU_STATE_MAX).then_some(ticks)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_host_s_ticks_are_read_and_grow() {
        use std::time::{Duration, Instant};

        let total = |ticks: [u32; 4]| ticks.iter().map(|&t| u64::from(t)).sum::<u64>();
        let before = total(cpu_ticks().expect("Mach answers"));

        // Ticks count in steps of the host's clock, which a short spin can fall between, so
        // they're waited for rather than timed. Each counter wraps, so a change is growth.
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let after = total(cpu_ticks().expect("Mach answers again"));
            if after != before {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "the host's ticks stayed at {before} for 5 seconds"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

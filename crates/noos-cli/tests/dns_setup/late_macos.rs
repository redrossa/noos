use std::{
    process::{Child, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

use crate::shared::support::outputs::{assert_failed, quiet_success};
use crate::shared::{Device, FIRST, Http, Network, curl, listing, sudo};
use crate::{
    Snapshot, UPGRADED, older_setup, removed_and_the_mac_is_as_it_was, setup_lines, upgraded,
};

const WAIT_ENV: &str = "NOOS_TEST_DNS_SETUP_WAIT";

const LATE: Duration = Duration::from_secs(30);

const WATCHDOG_SECONDS: u32 = 150;

const SETUP_LIMIT: Duration = Duration::from_secs(400);

const HOLD: &str = "pid=$(pgrep -x mDNSResponder) || exit 1
kill -STOP \"$pid\" || exit 1
(sleep \"$1\"; kill -CONT \"$pid\") >/dev/null 2>&1 </dev/null &
echo \"$pid $!\"";

struct LateMacos {
    held: Option<(String, String)>,
}

impl LateMacos {
    fn hold() -> Self {
        let (ok, shown) = sudo(&["/bin/sh", "-c", HOLD, "sh", &WATCHDOG_SECONDS.to_string()]);
        let mut pids = shown.split_whitespace().map(str::to_owned);
        let held = match (ok, pids.next(), pids.next()) {
            (true, Some(responder), Some(watchdog)) => (responder, watchdog),
            _ => panic!("stop mDNSResponder: {shown:?}"),
        };
        Self { held: Some(held) }
    }

    fn held(&self) -> bool {
        self.held.is_some()
    }

    fn release(&mut self) {
        if let Some((responder, watchdog)) = self.held.take() {
            sudo(&["kill", "-CONT", &responder]);
            sudo(&["pkill", "-P", &watchdog]);
            sudo(&["kill", &watchdog]);
        }
    }
}

impl Drop for LateMacos {
    fn drop(&mut self) {
        self.release();
    }
}

fn setup_until_it_ends(mut child: Child, late: &mut LateMacos, theirs: &[String]) -> Output {
    let started = Instant::now();
    let mut removed: Option<Instant> = None;
    while child.try_wait().expect("wait for noos dns setup").is_none() {
        if removed.is_none() && setup_lines() == theirs {
            removed = Some(Instant::now());
        }
        if late.held() && removed.is_some_and(|at| at.elapsed() >= LATE) {
            late.release();
        }
        if started.elapsed() >= SETUP_LIMIT {
            let _ = child.kill();
            late.release();
            panic!("`noos dns setup` didn't end within {SETUP_LIMIT:?}");
        }
        thread::sleep(Duration::from_millis(100));
    }
    child.wait_with_output().expect("noos dns setup's output")
}

fn outcome(output: &Output) -> String {
    if output.status.success() {
        "it succeeded".to_owned()
    } else {
        format!(
            "it failed: {}",
            String::from_utf8_lossy(&output.stderr).trim_end()
        )
    }
}

#[test]
fn setup_over_an_older_setup_returns_once_names_are_answered_though_macos_takes_its_removals_late()
{
    let Some(_machine) = Snapshot::machine() else {
        return;
    };
    let (before, theirs) = older_setup();
    let net = Network::start();
    let server = Http::serve(UPGRADED);
    net.this.quiet(&["expose", "next", &server.tcp()]);
    let expected = listing(&net.this.server(), &[("next", FIRST, server.port, true)]);

    let mut late = LateMacos::hold();
    let child = net
        .this
        .command(&["dns", "setup"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("run noos dns setup");
    let output = setup_until_it_ends(child, &mut late, &theirs);

    if output.status.success() {
        net.this.until_dns(&expected);
    }
    let url = format!("http://next.reno.noos:{}/", server.port);
    let first = curl(&url);
    assert_eq!(
        first.as_deref(),
        Some(UPGRADED),
        "`curl {url}` printed {first:?}, not {UPGRADED:?}, as soon as `noos dns setup` \
         returned, with mDNSResponder held until {LATE:?} after the older setup's addresses \
         left lo0 or the setup ended; {}",
        outcome(&output)
    );
    late.release();
    assert_eq!(
        quiet_success(output, &["dns", "setup"]),
        "",
        "`noos dns setup` printed"
    );
    assert_eq!(setup_lines(), theirs, "after `noos dns setup`");
    upgraded(&net, &server, &theirs, &before);
}

#[test]
fn setup_says_so_when_the_mac_does_not_send_lookups_of_noos_names_to_noos() {
    let Some(machine) = Snapshot::machine() else {
        return;
    };
    let mut net = Network::start();
    net.this.env(WAIT_ENV, "5");

    let late = LateMacos::hold();
    let output = net.this.output(&["dns", "setup"]);
    drop(late);

    assert_failed(
        &output,
        &["dns", "setup"],
        &format!(
            "noos: the system doesn't send lookups of .noos names to 127.0.0.1 port {}, which \
             /etc/resolver/noos says; this Mac is left partly set up; run `noos dns remove` to \
             undo it\n",
            net.this.dns_port()
        ),
    );
    net.this.env(WAIT_ENV, "");
    removed_and_the_mac_is_as_it_was(&net.this, &machine);
}

#[test]
fn setup_with_an_invalid_wait_for_lookups_changes_nothing() {
    let Some(machine) = Snapshot::machine() else {
        return;
    };
    let mut net = Network::start();
    net.this.env(WAIT_ENV, "soon");

    net.this.fails(
        &["dns", "setup"],
        &format!("noos: {WAIT_ENV} is 'soon'; it takes a whole number of seconds\n"),
    );

    assert_eq!(net.this.dns(), "off\n");
    assert_eq!(Snapshot::take(), machine.before, "the Mac is as it was");
}

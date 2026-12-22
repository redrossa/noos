use std::{
    fmt::Write as _,
    net::Ipv4Addr,
    path::Path,
    thread,
    time::{Duration, Instant},
};

use crate::shared::{self, Device, FIRST, Http, at, run, sudo, until_answered};
use crate::{
    ANCHOR, STATE_DIR, Snapshot, add_to_lo0, added, no_setup_addresses_on_lo0, other_ports,
    removed_and_the_mac_is_as_it_was, set_up_adding_no_addresses,
};

const LOOKED_UP: &str = "github.com";

const LOOKUP_LIMIT: Duration = Duration::from_secs(1);

pub(crate) const CPU_LIMIT: f64 = 10.0;

const TRIES: usize = 3;

#[derive(Debug)]
struct Health {
    lookups: Vec<Result<Duration, String>>,
    cpu: Option<f64>,
}

impl Health {
    fn take() -> Health {
        let cpu = mdns_responder_cpu();
        let lookups = (0..TRIES).map(|_| fresh_lookup()).collect();
        Health { lookups, cpu }
    }

    fn fastest(&self) -> Option<Duration> {
        self.lookups
            .iter()
            .filter_map(|lookup| lookup.clone().ok())
            .min()
    }

    fn healthy(&self) -> bool {
        self.fastest().is_some_and(|fastest| fastest < LOOKUP_LIMIT)
            && self.cpu.is_some_and(|cpu| cpu < CPU_LIMIT)
    }
}

fn fresh_lookup() -> Result<Duration, String> {
    assert!(
        sudo(&[
            "/bin/sh",
            "-c",
            "dscacheutil -flushcache && killall -HUP mDNSResponder"
        ])
        .0,
        "flush the caches of macOS's resolver"
    );
    thread::sleep(Duration::from_secs(1));
    let started = Instant::now();
    let (ran, shown) = run("dscacheutil", &["-q", "host", "-a", "name", LOOKED_UP]);
    let took = started.elapsed();
    if ran && shown.lines().any(|line| line.starts_with("ip_address:")) {
        Ok(took)
    } else {
        Err(format!(
            "no address for {LOOKED_UP} after {took:?}: {shown:?}"
        ))
    }
}

pub(crate) fn mdns_responder_cpu() -> Option<f64> {
    let shown = run(
        "top",
        &[
            "-l",
            "3",
            "-s",
            "2",
            "-o",
            "cpu",
            "-stats",
            "pid,command,cpu",
        ],
    )
    .1;
    shown.lines().rev().find_map(|line| {
        let words: Vec<&str> = line.split_whitespace().collect();
        match words[..] {
            [_, "mDNSResponder", cpu, ..] => cpu.parse().ok(),
            _ => None,
        }
    })
}

#[test]
fn web_lookups_stay_fast_and_mdns_responder_idle_while_names_are_served() {
    let Some(machine) = Snapshot::machine() else {
        return;
    };
    let before = Health::take();
    if !before.healthy() {
        eprintln!(
            "skipped: before the setup, this Mac already looks up {LOOKED_UP} slowly or not at \
             all, or mDNSResponder is busy: {before:?}"
        );
        return;
    }

    let (net, server, _expected) =
        shared::next_is_set_up_by("next beside the web", set_up_adding_no_addresses);
    shared::next_at_every_port(&server, "next beside the web");
    no_setup_addresses_on_lo0("while next is served");
    thread::sleep(Duration::from_secs(2));

    let after = Health::take();
    assert!(
        after.cpu.is_some_and(|cpu| cpu < CPU_LIMIT),
        "mDNSResponder's CPU in the last of `top -l 3 -s 2` samples is below {CPU_LIMIT}%, as \
         before the setup ({before:?}): {after:?}"
    );
    assert!(
        after
            .fastest()
            .is_some_and(|fastest| fastest < LOOKUP_LIMIT),
        "a fresh lookup of {LOOKED_UP} takes under {LOOKUP_LIMIT:?}, as before the setup \
         ({before:?}): {after:?}"
    );
    shared::next_at_every_port(&server, "next beside the web");
    removed_and_the_mac_is_as_it_was(&net.this, &machine);
}

fn older_rules(port: u16) -> String {
    let mut rules = "nat pass on lo0 inet proto tcp from 127.77.0.0/24 to 127.77.0.0/24 -> \
                     127.0.0.1\n"
        .to_owned();
    for address in added() {
        let _ = writeln!(
            rules,
            "rdr pass on lo0 inet proto tcp from any to {address} -> {address} port {port}"
        );
    }
    rules
}

fn turn_into_an_older_setup() {
    let first = Path::new(STATE_DIR).join("dns-setup-first-port");
    let port: u16 = std::fs::read_to_string(&first)
        .expect("the setup wrote its first port")
        .trim()
        .parse()
        .expect("a port");
    let older: Vec<Ipv4Addr> = added().into_iter().collect();
    add_to_lo0(&older);
    assert!(
        sudo(&[
            "/bin/sh",
            "-c",
            "printf '%s' \"$1\" | pfctl -q -a \"$2\" -f - 2>/dev/null",
            "sh",
            &older_rules(port),
            ANCHOR,
        ])
        .0,
        "load the older setup's rules"
    );
    assert!(
        sudo(&[
            "/bin/sh",
            "-c",
            "printf '%s\\n' \"$2\" > \"$1/dns-setup-port\" && chmod 644 \"$1/dns-setup-port\" && \
             rm \"$1/dns-setup-first-port\"",
            "sh",
            STATE_DIR,
            &port.to_string(),
        ])
        .0,
        "write the older setup's port file"
    );
}

fn next_reached_at_every_port(server: &Http, label: &str) {
    for port in [server.port].into_iter().chain(other_ports()) {
        until_answered(at(FIRST, port), label);
    }
}

#[test]
fn a_node_upgraded_under_an_older_setup_serves_names_before_and_after_setup_runs_again() {
    let Some(machine) = Snapshot::machine() else {
        return;
    };
    let (net, server, expected) = shared::next_is_set_up("next across the upgrade");
    net.this.stop();
    turn_into_an_older_setup();

    net.this.until_dns(&expected);
    next_reached_at_every_port(&server, "next across the upgrade");

    set_up_adding_no_addresses(&net.this);
    net.this.until_dns(&expected);
    next_reached_at_every_port(&server, "next across the upgrade");
    shared::next_at_every_port(&server, "next across the upgrade");
    no_setup_addresses_on_lo0("after the setup ran again");
    removed_and_the_mac_is_as_it_was(&net.this, &machine);
}

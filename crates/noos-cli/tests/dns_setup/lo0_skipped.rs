use std::{collections::BTreeSet, net::Ipv4Addr, path::Path, thread, time::Duration};

use noos_node::dns_setup_port;

use crate::after_setup::{CPU_LIMIT, mdns_responder_cpu};
use crate::shared::support::outputs::quiet_success;
use crate::shared::{self, Device, FIRST, Http, Network, Node, WAIT, listing, sudo, until_curl};
use crate::{
    LAST, SECOND, STATE_DIR, Snapshot, add_to_lo0, loopback, set_up_adding_no_addresses,
    until_looked_up,
};

const THEIRS: Ipv4Addr = Ipv4Addr::new(127, 77, 0, 200);

const A_HERE: &str = "a here, where pf skips lo0";

const B_ON_A_MEMBER: &str = "b on a member, where pf skips lo0";

const FIVE: [&str; 5] = ["one", "two", "three", "four", "five"];

pub(crate) fn skipped_interfaces() -> Vec<String> {
    sudo(&["pfctl", "-s", "Interfaces"])
        .1
        .lines()
        .filter_map(|line| line.trim().strip_suffix("(skip)"))
        .map(|name| name.trim().to_owned())
        .collect()
}

fn lo0_skipped() -> bool {
    sudo(&["pfctl", "-s", "Interfaces", "-i", "lo0", "-v"])
        .1
        .lines()
        .any(|line| line.trim() == "lo0 (skip)")
}

fn load_skip(names: &[String]) {
    let options = if names.is_empty() {
        String::new()
    } else {
        format!("set skip on {{ {} }}\n", names.join(" "))
    };
    assert!(
        sudo(&[
            "/bin/sh",
            "-c",
            "printf '%s' \"$1\" | pfctl -q -O -f -",
            "sh",
            &options,
        ])
        .0,
        "load pf's options {options:?}"
    );
}

struct Lo0Skip {
    before: Vec<String>,
}

impl Lo0Skip {
    fn take() -> Self {
        Self {
            before: skipped_interfaces(),
        }
    }

    #[track_caller]
    fn set(&self, skipped: bool) {
        let mut names: Vec<String> = self
            .before
            .iter()
            .filter(|name| *name != "lo0")
            .cloned()
            .collect();
        if skipped {
            names.push("lo0".to_owned());
        }
        load_skip(&names);
        assert_eq!(
            lo0_skipped(),
            skipped,
            "`pfctl -s Interfaces -i lo0 -v` shows whether pf skips lo0"
        );
    }
}

impl Drop for Lo0Skip {
    fn drop(&mut self) {
        load_skip(&self.before);
    }
}

fn skipping() -> Lo0Skip {
    let skip = Lo0Skip::take();
    skip.set(true);
    skip
}

fn setup_addresses_on_lo0() -> BTreeSet<Ipv4Addr> {
    loopback()
        .into_iter()
        .filter(|address| (FIRST..=LAST).contains(address))
        .collect()
}

#[track_caller]
fn until_setup_addresses(expected: &[Ipv4Addr], when: &str) {
    let expected: BTreeSet<Ipv4Addr> = expected.iter().copied().collect();
    let deadline = std::time::Instant::now() + WAIT;
    loop {
        let shown = setup_addresses_on_lo0();
        if shown == expected {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "{when}, lo0 has the setup addresses {shown:?}, not {expected:?}"
        );
        thread::sleep(Duration::from_millis(100));
    }
}

#[track_caller]
fn until_reached_at(name: &str, server: &Http, label: &str) {
    until_curl(&format!("http://{name}.reno.noos:{}/", server.port), label);
}

fn redirect_failure() -> Option<String> {
    let state = Path::new(STATE_DIR).join("dns-setup.state");
    let first: u16 = sudo(&["cat", &state.to_string_lossy()])
        .1
        .lines()
        .find_map(|line| line.strip_prefix("port "))?
        .trim()
        .parse()
        .ok()?;
    let port = dns_setup_port(first, LAST)?;
    Some(format!(
        "noos: a connection to {LAST}:9 doesn't reach 127.0.0.1:{port} (connection timed out); \
         this Mac is left partly set up; run `noos dns remove` to undo it\n"
    ))
}

#[track_caller]
fn set_up_where_lo0_is_skipped(node: &Node) {
    let args = ["dns", "setup"];
    let output = node.output(&args);
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert_ne!(
        Some(stderr),
        redirect_failure(),
        "`noos dns setup` failed to send a setup address through pf's rules on lo0, which pf skips"
    );
    assert_eq!(quiet_success(output, &args), "", "`noos dns setup` printed");
}

#[track_caller]
fn removed_and_as_before(node: &Node, before: &Snapshot) {
    node.quiet(&["dns", "remove"]);
    assert_eq!(node.dns(), "off\n");
    assert_eq!(Snapshot::take(), *before, "the Mac is as it was");
}

#[test]
fn setup_where_pf_skips_lo0_reaches_a_name_at_the_port_it_is_exposed_on() {
    let Some(_machine) = Snapshot::machine() else {
        return;
    };
    let _skip = skipping();
    let before = Snapshot::take();
    let net = Network::start();
    let server = Http::serve("next where pf skips lo0");
    net.this.quiet(&["expose", "next", &server.tcp()]);

    set_up_where_lo0_is_skipped(&net.this);

    net.this.until_dns(&listing(
        &net.this.server(),
        &[("next", FIRST, server.port, true)],
    ));
    until_looked_up("next.reno.noos", FIRST);
    until_reached_at("next", &server, "next where pf skips lo0");
    until_setup_addresses(&[FIRST], "while next is served");
    removed_and_as_before(&net.this, &before);
}

#[test]
fn setup_where_pf_skips_lo0_puts_on_lo0_the_setup_address_of_each_served_name_alone() {
    let Some(_machine) = Snapshot::machine() else {
        return;
    };
    add_to_lo0(&[THEIRS]);
    let _skip = skipping();
    let before = Snapshot::take();
    let net = Network::start();
    let a = Http::serve(A_HERE);
    let b = Http::serve(B_ON_A_MEMBER);
    net.this.quiet(&["expose", "a", &a.tcp()]);

    set_up_where_lo0_is_skipped(&net.this);

    net.this
        .until_dns(&listing(&net.this.server(), &[("a", FIRST, a.port, true)]));
    until_setup_addresses(&[FIRST, THEIRS], "while a is served");
    until_reached_at("a", &a, A_HERE);

    net.member.quiet(&["expose", "b", &b.tcp()]);
    net.this.until_dns(&listing(
        &net.this.server(),
        &[("a", FIRST, a.port, true), ("b", SECOND, b.port, true)],
    ));
    until_setup_addresses(&[FIRST, SECOND, THEIRS], "once b got its address");
    until_reached_at("b", &b, B_ON_A_MEMBER);
    until_reached_at("a", &a, A_HERE);

    net.this.quiet(&["unexpose", "a"]);
    net.this
        .until_dns(&listing(&net.this.server(), &[("b", SECOND, b.port, true)]));
    until_setup_addresses(&[SECOND, THEIRS], "once a lost its address");
    until_reached_at("b", &b, B_ON_A_MEMBER);

    net.this.quiet(&["dns", "remove"]);
    assert_eq!(
        setup_addresses_on_lo0(),
        BTreeSet::from([THEIRS]),
        "after `noos dns remove`, lo0 has the address it had before alone"
    );
    assert_eq!(Snapshot::take(), before, "the Mac is as it was");
}

#[test]
fn a_name_is_reached_at_its_port_once_pf_starts_skipping_lo0_after_setup() {
    let Some(_machine) = Snapshot::machine() else {
        return;
    };
    let skip = Lo0Skip::take();
    skip.set(false);
    let before = Snapshot::take();
    let label = "next as pf changes";
    let (net, server, _expected) = shared::next_is_set_up_by(label, set_up_adding_no_addresses);
    shared::next_at_every_port(&server, label);

    skip.set(true);
    until_reached_at("next", &server, label);
    until_setup_addresses(&[FIRST], "once pf skips lo0");

    skip.set(false);
    until_setup_addresses(&[], "once pf no longer skips lo0");
    shared::next_at_every_port(&server, label);
    removed_and_as_before(&net.this, &before);
}

#[test]
fn mdns_responder_stays_idle_with_five_names_served_where_pf_skips_lo0() {
    let Some(_machine) = Snapshot::machine() else {
        return;
    };
    let idle = mdns_responder_cpu();
    if !idle.is_some_and(|cpu| cpu < CPU_LIMIT) {
        eprintln!(
            "skipped: before the setup, mDNSResponder's CPU in the last of `top -l 3 -s 2` \
             samples is {idle:?}, not below {CPU_LIMIT}%"
        );
        return;
    }
    let _skip = skipping();
    let net = Network::start();
    let servers: Vec<(&str, Http)> = FIVE
        .into_iter()
        .map(|name| (name, Http::serve(name)))
        .collect();
    for (name, server) in &servers {
        net.this.quiet(&["expose", name, &server.tcp()]);
    }

    set_up_where_lo0_is_skipped(&net.this);

    let addresses: Vec<Ipv4Addr> = (1..=5).map(|n| Ipv4Addr::new(127, 77, 0, n)).collect();
    until_setup_addresses(&addresses, "while five names are served");
    for (name, server) in &servers {
        until_reached_at(name, server, name);
    }
    thread::sleep(Duration::from_secs(2));

    let cpu = mdns_responder_cpu();
    assert!(
        cpu.is_some_and(|cpu| cpu < CPU_LIMIT),
        "with five names served where pf skips lo0, mDNSResponder's CPU in the last of `top -l \
         3 -s 2` samples is below {CPU_LIMIT}%, as before the setup ({idle:?}): {cpu:?}"
    );
    for (name, server) in &servers {
        until_reached_at(name, server, name);
    }
}

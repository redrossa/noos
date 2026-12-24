use std::{net::Ipv4Addr, path::Path};

use noos_node::{DNS_SETUP_LINUX_INTERFACE_FILE, DNS_SETUP_UNIT_FILE, ENV_TEST_ROOT};
use tempfile::TempDir;

use super::{A, AAAA, Joined, MX, Outcome, free_port, until_lookup};
use crate::common::quiet;
use crate::dns::until_dns;
use crate::support::outputs::{dns_interface_listing, interface_address6};

const SET_UP: &str = "interface noos-test0\nroute 100.77.0.0/24\nroute fd6e:6f6f:7300:77::/64\n";

const SET_UP_WITHOUT_IPV6: &str = "interface noos-test0\nroute 100.77.0.0/24\n";

fn on_interface(n: u8) -> Ipv4Addr {
    Ipv4Addr::new(100, 77, 0, n)
}

fn on_loopback(n: u8) -> Ipv4Addr {
    Ipv4Addr::new(127, 77, 0, n)
}

struct Root(TempDir);

impl Root {
    fn new() -> Self {
        Self(tempfile::tempdir().expect("a folder for the system's files"))
    }

    fn path(&self, file: &str) -> std::path::PathBuf {
        self.0.path().join(file.trim_start_matches('/'))
    }

    fn set_up(&self, interface: &str) {
        for (file, text) in [
            (DNS_SETUP_UNIT_FILE, ""),
            (DNS_SETUP_LINUX_INTERFACE_FILE, interface),
        ] {
            let path = self.path(file);
            std::fs::create_dir_all(path.parent().expect("a file in a folder"))
                .expect("make the file's folder");
            std::fs::write(&path, text).expect("write the file");
        }
    }

    fn undo(&self) {
        for file in [DNS_SETUP_UNIT_FILE, DNS_SETUP_LINUX_INTERFACE_FILE] {
            std::fs::remove_file(self.path(file)).expect("remove the file");
        }
    }

    fn under(&self) -> &Path {
        self.0.path()
    }
}

fn named_under(root: &Root) -> Joined {
    Joined::named_with(|run| {
        run.env(ENV_TEST_ROOT, root.under());
    })
}

fn expose(nodes: &mut Joined, name: &str) -> u16 {
    let port = free_port();
    quiet(
        &mut nodes.run,
        &["expose", name, &format!("tcp:127.0.0.1:{port}")],
    );
    port
}

#[track_caller]
fn until_answered_on_loopback(nodes: &Joined, name: &str, n: u8) {
    until_lookup(nodes.server, name, A, Outcome::A(on_loopback(n)));
    until_lookup(nodes.server, name, AAAA, Outcome::NoRecords);
}

#[test]
fn while_the_interface_is_set_up_a_name_has_an_ipv4_and_an_ipv6_address_on_it() {
    let root = Root::new();
    let mut nodes = named_under(&root);
    let web = expose(&mut nodes, "web");
    until_answered_on_loopback(&nodes, "web.reno.noos", 1);
    let api = expose(&mut nodes, "api");
    until_answered_on_loopback(&nodes, "api.reno.noos", 2);

    root.set_up(SET_UP);

    until_dns(
        &mut nodes.run,
        &dns_interface_listing(
            &nodes.server.to_string(),
            &[
                ("api", on_interface(2), api, false),
                ("web", on_interface(1), web, false),
            ],
            true,
        ),
    );
    for (name, n) in [
        ("web.reno.noos", 1),
        ("api.reno.noos", 2),
        ("Web.Reno.Noos.", 1),
    ] {
        until_lookup(nodes.server, name, A, Outcome::A(on_interface(n)));
        until_lookup(
            nodes.server,
            name,
            AAAA,
            Outcome::Aaaa(interface_address6(on_interface(n))),
        );
        until_lookup(nodes.server, name, MX, Outcome::NoRecords);
    }
    until_lookup(nodes.server, "other.reno.noos", AAAA, Outcome::NxDomain);
    until_lookup(nodes.server, "example.com", AAAA, Outcome::Refused);

    root.undo();

    until_answered_on_loopback(&nodes, "web.reno.noos", 1);
    until_answered_on_loopback(&nodes, "api.reno.noos", 2);
}

#[test]
fn a_name_exposed_after_the_interface_is_set_up_takes_the_next_address_on_it() {
    let root = Root::new();
    root.set_up(SET_UP);
    let mut nodes = named_under(&root);
    let web = expose(&mut nodes, "web");
    until_lookup(
        nodes.server,
        "web.reno.noos",
        A,
        Outcome::A(on_interface(1)),
    );
    let db = expose(&mut nodes, "db");

    until_dns(
        &mut nodes.run,
        &dns_interface_listing(
            &nodes.server.to_string(),
            &[
                ("db", on_interface(2), db, false),
                ("web", on_interface(1), web, false),
            ],
            true,
        ),
    );
    until_lookup(
        nodes.server,
        "db.reno.noos",
        AAAA,
        Outcome::Aaaa(interface_address6(on_interface(2))),
    );
}

#[test]
fn without_ipv6_on_the_interface_a_name_has_only_its_ipv4_address_on_it() {
    let root = Root::new();
    root.set_up(SET_UP_WITHOUT_IPV6);
    let mut nodes = named_under(&root);
    let web = expose(&mut nodes, "web");

    until_dns(
        &mut nodes.run,
        &dns_interface_listing(
            &nodes.server.to_string(),
            &[("web", on_interface(1), web, false)],
            false,
        ),
    );
    until_lookup(
        nodes.server,
        "web.reno.noos",
        A,
        Outcome::A(on_interface(1)),
    );
    until_lookup(nodes.server, "web.reno.noos", AAAA, Outcome::NoRecords);
}

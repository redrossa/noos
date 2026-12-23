use std::{
    net::{Ipv4Addr, Ipv6Addr},
    process::Output,
};

#[track_caller]
pub fn quiet_success(output: Output, args: &[&str]) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "`noos {}` failed: {stderr}",
        args.join(" ")
    );
    assert_eq!(stderr, "", "`noos {}` said something", args.join(" "));
    String::from_utf8(output.stdout).expect("UTF-8 output")
}

#[track_caller]
pub fn assert_failed(output: &Output, args: &[&str], stderr: &str) {
    assert_failed_with(output, args, 1, stderr);
}

#[track_caller]
pub fn assert_failed_with(output: &Output, args: &[&str], code: i32, stderr: &str) {
    assert_eq!(
        String::from_utf8_lossy(&output.stderr),
        stderr,
        "`noos {}` said",
        args.join(" ")
    );
    assert_eq!(
        output.status.code(),
        Some(code),
        "`noos {}` exit code",
        args.join(" ")
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "",
        "`noos {}` printed",
        args.join(" ")
    );
}

pub fn dns_listing(server: &str, lines: &[(&str, Ipv4Addr, u16, bool)]) -> String {
    let entries: Vec<(&str, String, bool)> = lines
        .iter()
        .map(|(name, address, port, listening)| (*name, format!("{address}:{port}"), *listening))
        .collect();
    listing_of(server, &entries)
}

pub fn interface_address6(address: Ipv4Addr) -> Ipv6Addr {
    let [a, b, c, n] = address.octets();
    assert_eq!([a, b, c], [100, 77, 0], "{address} is on the interface");
    Ipv6Addr::new(0xfd6e, 0x6f6f, 0x7300, 0x77, 0, 0, 0, n.into())
}

pub fn dns_interface_listing(
    server: &str,
    lines: &[(&str, Ipv4Addr, u16, bool)],
    ipv6: bool,
) -> String {
    let mut entries = Vec::new();
    for (name, address, port, listening) in lines {
        entries.push((*name, format!("{address}:{port}"), *listening));
        if ipv6 {
            let address6 = interface_address6(*address);
            entries.push((*name, format!("[{address6}]:{port}"), *listening));
        }
    }
    listing_of(server, &entries)
}

fn listing_of(server: &str, entries: &[(&str, String, bool)]) -> String {
    use std::fmt::Write as _;
    let width = entries
        .iter()
        .map(|(name, ..)| name.len())
        .max()
        .unwrap_or(0)
        + 2;
    let address_width = entries
        .iter()
        .map(|(_, address, _)| address.len())
        .max()
        .unwrap_or(0)
        + 2;

    let mut text = format!("on, answering on {server}\n");
    for (name, address, listening) in entries {
        let state = if *listening {
            "listening"
        } else {
            "not listening"
        };
        let _ = writeln!(text, "{name:width$}{address:address_width$}{state}");
    }
    text
}

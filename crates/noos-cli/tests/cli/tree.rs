#[cfg(unix)]
use std::{
    os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt},
    process::Output,
};

#[cfg(unix)]
use noos_node::{Config, NetworkId, NodeId};

use crate::common::Noos;
#[cfg(unix)]
use crate::{
    common::{
        Inviter, LocalNode, STRANGER_HEX, SilentMember, joined_node, node_id, seed_network,
        seed_network_in, wait_until,
    },
    ninep::{
        Client, EACCES, EBADF, EHOSTUNREACH, EIO, ENOENT, Error, O_RDONLY, O_RDWR, O_TRUNC,
        O_WRONLY,
    },
};

#[cfg(unix)]
const ROOT: [&str; 6] = ["network", "nodes", "resources", "run", "self", "version"];

#[cfg(unix)]
fn tree(config: &Config) -> Client {
    Client::connect(&config.tree_path())
        .unwrap_or_else(|err| panic!("no tree served on {}: {err}", config.tree_path().display()))
}

fn stdout_of(noos: &mut Noos, args: &[&str]) -> String {
    let output = noos
        .reset_args()
        .args(args)
        .output()
        .expect("run the noos binary");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "`noos {}` failed: {stderr}",
        args.join(" ")
    );
    assert_eq!(stderr, "", "`noos {}` said something", args.join(" "));

    String::from_utf8(output.stdout).expect("UTF-8 output")
}

fn started(dir: &tempfile::TempDir) -> Noos {
    let mut noos = Noos::in_dir(dir);
    stdout_of(&mut noos, &["start"]);
    noos
}

#[cfg(unix)]
#[track_caller]
fn assert_errno<T: std::fmt::Debug>(request: Result<T, Error>, errno: u32, what: &str) {
    match request {
        Err(Error::Errno(got)) => assert_eq!(got, errno, "{what}"),
        other => panic!("{what}: expected errno {errno}, got {other:?}"),
    }
}

#[cfg(unix)]
fn blocks(resources: &str) -> Vec<(String, Vec<String>)> {
    resources
        .split("\n\n")
        .map(|block| {
            let mut lines = block.lines();
            let first = lines.next().expect("a block has a first line");
            let node = first.trim_end_matches(" (self)").to_owned();
            (node, lines.map(str::to_owned).collect())
        })
        .collect()
}

#[cfg(unix)]
fn net_network(noos: &mut Noos) -> Option<String> {
    stdout_of(noos, &["net"])
        .lines()
        .find_map(|line| line.strip_prefix("network  "))
        .and_then(|rest| rest.split_whitespace().next())
        .map(str::to_owned)
}

#[cfg(unix)]
fn this_user(dir: &tempfile::TempDir) -> u32 {
    std::fs::metadata(dir.path()).expect("the temp dir").uid()
}

#[cfg(unix)]
#[test]
fn a_running_node_serves_its_tree_on_noos_9p() {
    let home = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut noos = started(&home);
    let path = noos.config().tree_path();
    assert_eq!(path, noos.config().data_dir.join("noos.9p"));

    let mut client = tree(noos.config());
    assert_eq!(client.version(), "9P2000.L");
    assert_eq!(client.read_text("version").unwrap(), "noos-9p-v0\n");
    drop(client);

    stdout_of(&mut noos, &["stop"]);
    assert!(
        std::fs::symlink_metadata(&path).is_err(),
        "{} is still there once the node stopped",
        path.display()
    );
}

#[cfg(unix)]
#[test]
fn a_client_offering_another_version_is_told_unknown() {
    let home = tempfile::tempdir().expect("temp NOOS_HOME");
    let noos = started(&home);

    let client = Client::connect_as(&noos.config().tree_path(), "9P2000").unwrap();
    assert_eq!(client.version(), "unknown");
}

#[cfg(unix)]
#[test]
fn a_leftover_file_at_noos_9p_is_replaced() {
    let home = tempfile::tempdir().expect("temp NOOS_HOME");
    let noos = Noos::in_dir(&home);
    noos.config().create_data_dir().expect("the data folder");
    std::fs::write(noos.config().tree_path(), "left behind").expect("a leftover file");

    let mut noos = started(&home);

    let meta = std::fs::symlink_metadata(noos.config().tree_path()).unwrap();
    assert!(meta.file_type().is_socket(), "noos.9p is a socket again");
    assert_eq!(
        tree(noos.config()).read_text("version").unwrap(),
        "noos-9p-v0\n"
    );
    stdout_of(&mut noos, &["stop"]);
}

#[cfg(windows)]
#[test]
fn a_node_on_windows_serves_no_tree() {
    let home = tempfile::tempdir().expect("temp NOOS_HOME");
    let noos = started(&home);

    assert!(
        noos.config().data_dir.exists(),
        "the node runs in its folder"
    );
    assert!(
        !noos.config().data_dir.join("noos.9p").exists(),
        "no tree on Windows"
    );
}

#[cfg(unix)]
#[test]
fn the_root_of_a_node_in_no_network() {
    let home = tempfile::tempdir().expect("temp NOOS_HOME");
    let noos = started(&home);
    let this = node_id(noos.config());
    let mut client = tree(noos.config());

    assert_eq!(client.list("").unwrap(), ROOT);
    assert_eq!(client.read_text("version").unwrap(), "noos-9p-v0\n");
    assert_eq!(client.read_text("self").unwrap(), format!("{this}\n"));
    assert_eq!(client.read_text("network").unwrap(), "");
    assert_eq!(client.list("nodes").unwrap(), [this.to_string()]);
}

#[cfg(unix)]
#[test]
fn the_root_of_a_node_in_a_network() {
    let inviter = Inviter::spawn();
    let home = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut noos = joined_node(&home, &inviter);
    let this = node_id(noos.config());
    let mut client = tree(noos.config());

    let network = net_network(&mut noos).expect("`noos net` prints a network");
    assert_eq!(client.read_text("network").unwrap(), format!("{network}\n"));
    assert_eq!(client.read_text("self").unwrap(), format!("{this}\n"));

    let mut listed: Vec<String> = blocks(&stdout_of(&mut noos, &["resources"]))
        .into_iter()
        .map(|(node, _)| node)
        .collect();
    listed.sort();
    assert_eq!(client.list("nodes").unwrap(), listed);
    let mut expected = vec![this.to_string(), inviter.id().to_string()];
    expected.sort();
    assert_eq!(listed, expected);
}

#[cfg(unix)]
#[test]
fn the_root_resources_is_what_noos_resources_prints() {
    let inviter = Inviter::spawn();
    let home = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut noos = joined_node(&home, &inviter);
    let mut client = tree(noos.config());

    let mut last = (String::new(), String::new());
    wait_until("the tree's resources to match noos resources", || {
        let read = client.read_text("resources").unwrap();
        let printed = stdout_of(&mut noos, &["resources"]);
        let same = read == printed;
        last = (read, printed);
        same
    });
    assert!(last.0.contains(&inviter.id().to_string()), "{}", last.0);
}

#[cfg(unix)]
#[test]
fn each_node_resources_is_its_block_without_its_first_line() {
    use std::fmt::Write as _;
    let inviter = Inviter::spawn();
    let home = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut noos = joined_node(&home, &inviter);
    let mut client = tree(noos.config());

    wait_until("each node's resources to match its block", || {
        let printed = stdout_of(&mut noos, &["resources"]);
        blocks(&printed).into_iter().all(|(node, lines)| {
            let expected: String = lines.iter().fold(String::new(), |mut text, line| {
                let _ = writeln!(text, "{}", line.strip_prefix("  ").expect("indented"));
                text
            });
            client
                .read_text(&format!("nodes/{node}/resources"))
                .unwrap()
                == expected
        })
    });
}

#[cfg(unix)]
#[test]
fn a_member_with_no_hardware_reads_unknown() {
    let old = Inviter::spawn_with(|config| config.withhold(noos_node::Shared::Hardware));
    let home = tempfile::tempdir().expect("temp NOOS_HOME");
    let noos = joined_node(&home, &old);

    let read = tree(noos.config())
        .read_text(&format!("nodes/{}/resources", old.id()))
        .unwrap();
    assert_eq!(read, "unknown\n");
}

#[cfg(unix)]
#[test]
fn reading_a_member_ping_pings_it() {
    let inviter = Inviter::spawn();
    let home = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut noos = joined_node(&home, &inviter);
    let member = inviter.id();
    let net = stdout_of(&mut noos, &["net"]);
    assert!(net.contains(&format!("{member}  -")), "no link yet: {net}");

    let line = tree(noos.config())
        .read_text(&format!("nodes/{member}/ping"))
        .unwrap();

    assert_ping_line(&line, member, "direct, post-quantum");
    let net = stdout_of(&mut noos, &["net"]);
    assert!(net.contains(&format!("{member}  direct")), "{net}");
}

#[cfg(unix)]
#[track_caller]
fn assert_ping_line(line: &str, member: NodeId, after: &str) {
    let rest = line
        .strip_prefix(&format!("{}: ", member.fmt_short()))
        .unwrap_or_else(|| panic!("{line:?} names the member"));
    let (ms, route) = rest
        .split_once(" ms, ")
        .unwrap_or_else(|| panic!("{line:?} gives a time"));
    let (whole, tenths) = ms.split_once('.').expect("one decimal place");
    assert!(
        whole.bytes().all(|b| b.is_ascii_digit()) && tenths.len() == 1,
        "{line:?}"
    );
    assert_eq!(route, format!("{after}\n"), "{line:?}");
}

#[cfg(unix)]
#[test]
fn this_node_has_exposed_and_no_ping() {
    let home = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut noos = started(&home);
    let this = node_id(noos.config());
    let mut client = tree(noos.config());
    let dir = format!("nodes/{this}");

    assert_eq!(client.list(&dir).unwrap(), ["exposed", "resources"]);
    assert_eq!(client.read_text(&format!("{dir}/exposed")).unwrap(), "");

    stdout_of(&mut noos, &["expose", "web", "tcp:127.0.0.1:8080"]);
    stdout_of(&mut noos, &["expose", "model-server", "tcp:[::1]:11434"]);
    let printed = stdout_of(&mut noos, &["exposed"]);
    assert_eq!(
        printed,
        "model-server  tcp:[::1]:11434\nweb           tcp:127.0.0.1:8080\n"
    );
    assert_eq!(
        client.read_text(&format!("{dir}/exposed")).unwrap(),
        printed
    );

    assert_errno(
        client.walk(&format!("{dir}/ping")),
        ENOENT,
        "this node's ping",
    );
}

#[cfg(unix)]
#[test]
fn a_member_has_ping_and_no_exposed() {
    let inviter = Inviter::spawn();
    let home = tempfile::tempdir().expect("temp NOOS_HOME");
    let noos = joined_node(&home, &inviter);
    let mut client = tree(noos.config());
    let dir = format!("nodes/{}", inviter.id());

    assert_eq!(client.list(&dir).unwrap(), ["ping", "resources", "run"]);
    assert_errno(
        client.walk(&format!("{dir}/exposed")),
        ENOENT,
        "a member's exposed",
    );
}

#[cfg(unix)]
#[test]
fn contents_are_computed_when_a_file_is_opened() {
    let home = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut noos = started(&home);
    let this = node_id(noos.config());
    let mut client = tree(noos.config());
    let path = format!("nodes/{this}/exposed");

    let fid = client.walk(&path).unwrap();
    client.lopen(fid, O_RDONLY).unwrap();
    stdout_of(&mut noos, &["expose", "web", "tcp:127.0.0.1:8080"]);

    assert_eq!(client.read_fid(fid).unwrap(), b"");
    client.clunk(fid).unwrap();
    assert_eq!(
        client.read_text(&path).unwrap(),
        "web  tcp:127.0.0.1:8080\n"
    );
}

#[cfg(unix)]
#[test]
fn every_write_fails_with_eacces() {
    let home = tempfile::tempdir().expect("temp NOOS_HOME");
    let noos = started(&home);
    let this = node_id(noos.config());
    let mut client = tree(noos.config());
    let files = [
        "version".to_owned(),
        "self".to_owned(),
        "network".to_owned(),
        "resources".to_owned(),
        format!("nodes/{this}/resources"),
        format!("nodes/{this}/exposed"),
    ];

    for file in &files {
        for flags in [O_WRONLY, O_RDWR, O_RDONLY | O_TRUNC] {
            let fid = client.walk(file).unwrap();
            assert_errno(
                client.lopen(fid, flags),
                EACCES,
                &format!("open {file} with {flags:o}"),
            );
            client.clunk(fid).unwrap();
        }

        let fid = client.walk(file).unwrap();
        client.lopen(fid, O_RDONLY).unwrap();
        assert_errno(
            client.write_fid(fid, b"changed\n"),
            EACCES,
            &format!("write {file}"),
        );
        client.clunk(fid).unwrap();

        assert_errno(
            client.truncate(file, 0),
            EACCES,
            &format!("truncate {file}"),
        );
    }

    for dir in ["", "nodes", &format!("nodes/{this}")] {
        assert_errno(
            client.lcreate(dir, "new"),
            EACCES,
            &format!("create in {dir:?}"),
        );
        assert_errno(
            client.mkdir(dir, "new"),
            EACCES,
            &format!("mkdir in {dir:?}"),
        );
    }
    assert_errno(client.unlinkat("", "version"), EACCES, "remove version");
    assert_errno(client.unlinkat("", "nodes"), EACCES, "remove nodes");
    assert_errno(
        client.renameat("", "version", "renamed"),
        EACCES,
        "rename version",
    );

    assert_eq!(client.list("").unwrap(), ROOT);
    assert_eq!(client.read_text("version").unwrap(), "noos-9p-v0\n");
}

#[cfg(unix)]
#[test]
fn nodes_are_still_named_by_node_id_when_they_have_names() {
    let inviter = Inviter::spawn_with(|config| config.test_hostname = Some("desktop".to_owned()));
    let home = tempfile::tempdir().expect("temp NOOS_HOME");
    let mut noos = Noos::in_dir(&home);
    noos.env(noos_node::ENV_TEST_HOSTNAME, "laptop");
    stdout_of(&mut noos, &["join", &inviter.invite().to_string()]);
    let this = node_id(noos.config());
    wait_until("this node to know both names", || {
        let net = stdout_of(&mut noos, &["net"]);
        net.contains(&format!("{this}  laptop\n")) && net.ends_with("  desktop\n")
    });

    let mut client = tree(noos.config());
    assert_eq!(client.list("").unwrap(), ROOT);
    assert_eq!(client.read_text("self").unwrap(), format!("{this}\n"));
    let mut nodes = vec![this.to_string(), inviter.id().to_string()];
    nodes.sort();
    assert_eq!(client.list("nodes").unwrap(), nodes);
    for path in ["nodes/laptop", "nodes/desktop", "laptop", "desktop"] {
        assert_errno(client.walk(path), ENOENT, path);
    }
}

#[cfg(unix)]
#[test]
fn a_path_that_does_not_exist_fails_with_enoent() {
    let home = tempfile::tempdir().expect("temp NOOS_HOME");
    let noos = started(&home);
    let this = node_id(noos.config());
    let mut client = tree(noos.config());

    for path in [
        "nope".to_owned(),
        "Version".to_owned(),
        "version/nope".to_owned(),
        "nodes/nope".to_owned(),
        format!("nodes/{STRANGER_HEX}"),
        format!("nodes/{this}/nope"),
        format!("nodes/{this}/ping"),
        format!("nodes/{this}/resources/nope"),
    ] {
        assert_errno(client.walk(&path), ENOENT, &path);
    }

    let walked = client
        .walk_names(0, 100, &["nodes", &this.to_string(), "nope"])
        .unwrap();
    assert_eq!(walked, 2);
    assert_errno(client.getattr_fid(100), EBADF, "a fid a walk didn't make");
}

#[cfg(unix)]
#[test]
fn a_ping_to_a_member_that_cannot_be_reached_fails_with_ehostunreach() {
    let stranger: NodeId = STRANGER_HEX.parse().expect("a valid node id");
    let home = tempfile::tempdir().expect("temp NOOS_HOME");
    seed_network(&home, &[iroh::EndpointAddr::new(stranger.into())]);
    let node = LocalNode::in_dir(&home);
    let mut client = tree(node.config());

    let fid = client.walk(&format!("nodes/{stranger}/ping")).unwrap();
    client.lopen(fid, O_RDONLY).unwrap();
    assert_errno(client.read_fid(fid), EHOSTUNREACH, "the ping");
}

#[cfg(unix)]
#[test]
fn a_ping_the_member_refuses_fails_with_eio() {
    let network = NetworkId::generate();
    let other_home = tempfile::tempdir().expect("temp NOOS_HOME for the other node");
    seed_network_in(&other_home, network, &[]);
    let other = LocalNode::in_dir(&other_home);
    let home = tempfile::tempdir().expect("temp NOOS_HOME");
    seed_network_in(&home, network, &[other.addr()]);
    let node = LocalNode::in_dir(&home);

    let read = tree(node.config()).read(&format!("nodes/{}/ping", other.id()));
    assert_errno(read, EIO, "the refused ping");
}

#[cfg(unix)]
#[test]
fn a_ping_nothing_answers_fails_with_eio() {
    let silent = SilentMember::spawn();
    let home = tempfile::tempdir().expect("temp NOOS_HOME");
    seed_network(&home, &[silent.addr()]);
    let node = LocalNode::in_dir(&home);

    let read = tree(node.config()).read(&format!("nodes/{}/ping", silent.id()));
    assert_errno(read, EIO, "the unanswered ping");
}

#[cfg(unix)]
#[test]
fn files_are_read_only_and_sized_by_their_contents() {
    let inviter = Inviter::spawn();
    let home = tempfile::tempdir().expect("temp NOOS_HOME");
    let noos = joined_node(&home, &inviter);
    let this = node_id(noos.config());
    let user = this_user(&home);
    let mut client = tree(noos.config());

    for dir in [
        String::new(),
        "nodes".to_owned(),
        format!("nodes/{this}"),
        format!("nodes/{}", inviter.id()),
    ] {
        let attr = client.getattr(&dir).unwrap();
        assert!(attr.is_dir(), "{dir:?} is a directory");
        assert_eq!(attr.mode, 0o040_555, "{dir:?}");
        assert_eq!(attr.uid, user, "{dir:?}");
    }

    for file in [
        "version".to_owned(),
        "self".to_owned(),
        "network".to_owned(),
        format!("nodes/{this}/exposed"),
    ] {
        let attr = client.getattr(&file).unwrap();
        assert!(!attr.is_dir(), "{file} is a file");
        assert_eq!(attr.mode, 0o100_444, "{file}");
        assert_eq!(attr.uid, user, "{file}");
        let read = client.read(&file).unwrap();
        assert_eq!(attr.size, read.len() as u64, "{file}");
    }
    assert_eq!(client.getattr("version").unwrap().size, 11);
}

#[cfg(unix)]
#[test]
fn the_socket_is_reachable_only_by_the_nodes_user() {
    let home = tempfile::tempdir().expect("temp NOOS_HOME");
    let noos = started(&home);
    let user = this_user(&home);

    let meta = std::fs::symlink_metadata(noos.config().tree_path()).unwrap();
    assert!(meta.file_type().is_socket());
    assert_eq!(meta.uid(), user);
    assert_eq!(meta.permissions().mode() & 0o777, 0o600);

    let folder = std::fs::metadata(&noos.config().data_dir).unwrap();
    assert_eq!(folder.uid(), user);
    assert_eq!(folder.permissions().mode() & 0o777, 0o700);
}

#[cfg(unix)]
fn ping_output(noos: &mut Noos, member: NodeId) -> Output {
    let output = noos
        .reset_args()
        .args(["ping", &member.to_string()])
        .output()
        .expect("run noos ping");
    assert!(
        output.status.success(),
        "`noos ping` failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

#[cfg(unix)]
type Release = (&'static str, fn(&mut Config), &'static str);

#[cfg(unix)]
#[test]
fn members_on_older_releases_still_join_net_and_ping() {
    let releases: [Release; 3] = [
        ("0.1.19", |_| {}, "direct, post-quantum"),
        (
            "0.1.15",
            |config| {
                config.withhold(noos_node::Shared::Services);
                config.withhold(noos_node::Shared::Runs);
            },
            "direct, post-quantum",
        ),
        (
            "0.1.12",
            |config| {
                config.withhold(noos_node::Shared::Services);
                config.withhold(noos_node::Shared::Runs);
                config.withhold(noos_node::Shared::Sockets);
            },
            "direct",
        ),
    ];

    for (release, change, after) in releases {
        let old = Inviter::spawn_with(change);
        let home = tempfile::tempdir().expect("temp NOOS_HOME");
        let mut noos = joined_node(&home, &old);
        let this = node_id(noos.config());

        let code: noos_node::Invite = stdout_of(&mut noos, &["invite"])
            .trim_end()
            .parse()
            .expect("`noos invite` prints a code");
        let third_home = tempfile::tempdir().expect("temp NOOS_HOME for a third node");
        let third = LocalNode::in_dir_with(&third_home, change);
        third.block_on(async {
            let mut client = noos_node::Client::connect(third.config())
                .await
                .expect("connect to the old node");
            client
                .join(&code)
                .await
                .expect("join with the printed code");
        });

        wait_until(
            &format!("every node to list the others on {release}"),
            || {
                let net = stdout_of(&mut noos, &["net"]);
                net.contains(&format!("member   {}", old.id()))
                    && net.contains(&format!("member   {}", third.id()))
            },
        );

        for member in [old.id(), third.id()] {
            let printed = ping_output(&mut noos, member);
            assert_ping_line(&String::from_utf8_lossy(&printed.stdout), member, after);
            let read = tree(noos.config())
                .read_text(&format!("nodes/{member}/ping"))
                .unwrap();
            assert_ping_line(&read, member, after);
        }

        for other in [old.node(), &third] {
            wait_until(&format!("{release} to list this node"), || {
                crate::common::listed(&crate::common::network(other.config())).contains(&this)
            });
            other.block_on(async {
                let mut client = noos_node::Client::connect(other.config())
                    .await
                    .expect("connect to the old node");
                client
                    .ping(this)
                    .await
                    .expect("the old node pings this one");
            });
        }
    }
}

use std::{fs, path::PathBuf};

use crate::common::{help_section, noos};

const COMMANDS: [&[&str]; 28] = [
    &[],
    &["accept-runs"],
    &["accept-runs", "add"],
    &["accept-runs", "remove"],
    &["connect"],
    &["dns"],
    &["dns", "on"],
    &["dns", "off"],
    &["dns", "remove"],
    &["dns", "setup"],
    &["expose"],
    &["exposed"],
    &["forward"],
    &["invite"],
    &["join"],
    &["leave"],
    &["name"],
    &["net"],
    &["net", "name"],
    &["ping"],
    &["remove"],
    &["resources"],
    &["run"],
    &["services"],
    &["start"],
    &["status"],
    &["stop"],
    &["unexpose"],
];

const FLAGS: [(&str, &str); 2] = [("-h", "short"), ("--help", "long")];

fn pages_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/cli/help")
}

fn page_file(command: &[&str], kind: &str) -> String {
    let mut words = vec!["noos"];
    words.extend_from_slice(command);
    format!("{}.{kind}.txt", words.join("_"))
}

fn page_on_main(command: &[&str], kind: &str) -> String {
    let path = pages_dir().join(page_file(command, kind));
    fs::read_to_string(&path)
        .unwrap_or_else(|err| panic!("read {}: {err}", path.display()))
        .replace("\r\n", "\n")
}

#[test]
fn every_help_page_prints_what_it_prints_on_main() {
    let mut differences = Vec::new();

    for command in COMMANDS {
        for (flag, kind) in FLAGS {
            let mut args = command.to_vec();
            args.push(flag);
            let output = noos().args(&args).output().expect("noos should run");
            let printed = String::from_utf8_lossy(&output.stdout);
            let expected = page_on_main(command, kind);

            if !output.status.success() || !output.stderr.is_empty() || printed != expected {
                differences.push(format!(
                    "`noos {}` exited {:?} with stderr {:?}, and printed:\n{printed}\non main it \
                     printed, as {} holds:\n{expected}",
                    args.join(" "),
                    output.status.code(),
                    String::from_utf8_lossy(&output.stderr),
                    page_file(command, kind),
                ));
            }
        }
    }

    assert!(
        differences.is_empty(),
        "{} of {} help pages differ from main's:\n\n{}",
        differences.len(),
        COMMANDS.len() * FLAGS.len(),
        differences.join("\n\n"),
    );
}

#[test]
fn the_help_pages_on_main_cover_every_subcommand() {
    for command in COMMANDS {
        for (_, kind) in FLAGS {
            let page = page_on_main(command, kind);
            for (name, _) in help_section(&page, "Commands:") {
                if name == "help" {
                    continue;
                }
                let mut subcommand = command.to_vec();
                subcommand.push(&name);
                assert!(
                    COMMANDS.contains(&subcommand.as_slice()),
                    "`noos {}` is a command, listed in {}",
                    subcommand.join(" "),
                    page_file(command, kind),
                );
            }
        }
    }
}

#[test]
fn the_help_pages_on_main_are_one_short_and_one_long_page_per_command() {
    let mut found: Vec<String> = fs::read_dir(pages_dir())
        .expect("read the help pages")
        .map(|entry| {
            entry
                .expect("read a help page's entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    found.sort();

    let mut expected: Vec<String> = COMMANDS
        .iter()
        .flat_map(|command| FLAGS.iter().map(|(_, kind)| page_file(command, kind)))
        .collect();
    expected.sort();

    assert_eq!(found, expected);
}

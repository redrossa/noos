//! Release builds: the Windows zip that every GitHub release gets next to dist's archives.
//!
//! dist builds the Linux and macOS archives, their `.sha256` files and `sha256.sum`. It can't
//! build the Windows zip, because a dist zip holds its files at the top, with no folder, while
//! the Windows zip holds one folder, as the other archives do. So once dist's `Release`
//! workflow has published a release, `.github/workflows/release-windows.yml` builds noos.exe
//! and runs `scripts/package-windows.ps1`, which writes the zip and its `.sha256` file, and
//! adds the zip's line to the release's `sha256.sum`.
//!
//! A release only exists once a tag is pushed, so the tests check the workflows and build
//! settings on every platform, and on Windows run the script on the noos.exe cargo built for
//! these tests, which the release's build settings also build.

use std::{fs, path::PathBuf};

/// The release asset's name without `.zip`, and the name of the one folder in it.
const WINDOWS_ARCHIVE: &str = "noos-cli-x86_64-pc-windows-msvc";

/// The repo root, where the workflows, dist's settings and the archives' files are.
pub(crate) fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

pub(crate) fn repo_file(path: &str) -> String {
    fs::read_to_string(repo().join(path)).unwrap_or_else(|e| panic!("read {path}: {e}"))
}

/// The lines of a file with their indentation, and comments, removed.
pub(crate) fn code_lines(text: &str) -> Vec<&str> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .collect()
}

/// The items of the array a TOML file sets `key` to, one per line as dist writes them.
fn toml_array(text: &str, key: &str) -> Vec<String> {
    let lines = code_lines(text);
    let start = lines
        .iter()
        .position(|line| *line == format!("{key} = ["))
        .unwrap_or_else(|| panic!("`{key} = [` is set"));
    lines[start + 1..]
        .iter()
        .take_while(|line| **line != "]")
        .map(|line| line.trim_end_matches(',').trim_matches('"').to_owned())
        .collect()
}

#[test]
fn windows_release_runs_once_dist_publishes_a_release() {
    let release = repo_file(".github/workflows/release.yml");
    assert!(
        code_lines(&release).contains(&"name: Release"),
        "dist's workflow is named Release"
    );

    let windows = repo_file(".github/workflows/release-windows.yml");
    let lines = code_lines(&windows);
    for line in [
        "workflow_run:",
        "workflows: [Release]",
        "types: [completed]",
        "contents: write",
        "runs-on: windows-2022",
        "ref: ${{ github.event.workflow_run.head_sha }}",
    ] {
        assert!(lines.contains(&line), "release-windows.yml has `{line}`");
    }
    assert!(
        windows.contains("github.event.workflow_run.conclusion == 'success'"),
        "only a release that dist published gets a Windows zip"
    );
}

#[test]
fn windows_release_uploads_the_zip_its_checksum_and_sha256_sum() {
    let windows = repo_file(".github/workflows/release-windows.yml");
    let upload = windows
        .lines()
        .skip_while(|line| !line.contains("gh release upload"))
        .take_while(|line| !line.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    for file in [
        format!("{WINDOWS_ARCHIVE}.zip "),
        format!("{WINDOWS_ARCHIVE}.zip.sha256 "),
        "sha256.sum".to_owned(),
    ] {
        assert!(upload.contains(&file), "the upload has {file}: {upload}");
    }
    assert!(
        upload.contains("--clobber"),
        "sha256.sum replaces dist's: {upload}"
    );
}

#[test]
fn windows_release_builds_noos_exe_for_x86_64_msvc() {
    let windows = repo_file(".github/workflows/release-windows.yml");
    assert!(
        windows.contains(
            "cargo build --profile dist --locked -p noos-cli --target x86_64-pc-windows-msvc"
        ),
        "the release builds noos-cli with dist's profile"
    );
    assert!(
        windows.contains("target/x86_64-pc-windows-msvc/dist/noos.exe"),
        "the script packages that build"
    );
    assert!(
        windows.contains("scripts/package-windows.ps1"),
        "the release runs the script these tests run"
    );
}

#[test]
fn windows_builds_link_the_c_runtime_statically() {
    let config = repo_file(".cargo/config.toml");
    let lines = code_lines(&config);
    let section = lines
        .iter()
        .position(|line| *line == "[target.x86_64-pc-windows-msvc]")
        .expect(".cargo/config.toml has a section for x86_64-pc-windows-msvc");
    assert_eq!(
        lines.get(section + 1),
        Some(&r#"rustflags = ["-C", "target-feature=+crt-static"]"#),
        "noos.exe needs no Visual C++ Redistributable"
    );
}

#[test]
fn dist_builds_the_other_archives_as_before() {
    let dist = repo_file("dist-workspace.toml");
    assert_eq!(
        toml_array(&dist, "targets"),
        [
            "aarch64-apple-darwin",
            "aarch64-unknown-linux-musl",
            "x86_64-apple-darwin",
            "x86_64-unknown-linux-musl",
        ]
    );
    let lines = code_lines(&dist);
    for line in [r#"unix-archive = ".tar.xz""#, r#"checksum = "sha256""#] {
        assert!(lines.contains(&line), "dist-workspace.toml has `{line}`");
    }
    for key in ["include", "auto-includes", "windows-archive"] {
        assert!(
            !lines
                .iter()
                .any(|line| line.starts_with(&format!("{key} "))),
            "dist-workspace.toml leaves `{key}` as it was"
        );
    }
}

/// The post-quantum key exchange's ML-KEM half is Rust alone, so every release target builds it
/// with the toolchain it already has: no `CMake`, NASM or C library of its own, as aws-lc would
/// need for the musl and Windows targets.
#[test]
fn every_release_target_builds_the_key_exchange_from_rust_alone() {
    let lock = repo_file("Cargo.lock");
    let packages: Vec<&str> = code_lines(&lock)
        .into_iter()
        .filter_map(|line| line.strip_prefix("name = "))
        .map(|name| name.trim_matches('"'))
        .collect();

    assert!(
        packages.contains(&"ml-kem"),
        "ML-KEM comes from the ml-kem crate"
    );
    for package in ["aws-lc-sys", "aws-lc-rs", "cmake"] {
        assert!(
            !packages.contains(&package),
            "{package} would need a C build on every target"
        );
    }
}

#[cfg(windows)]
mod windows {
    //! `scripts/package-windows.ps1` on this build of noos.exe.

    use std::{
        fs,
        path::{Path, PathBuf},
        process::{Command, Output},
    };

    use tempfile::TempDir;

    use super::{WINDOWS_ARCHIVE, repo};

    /// A `sha256.sum` as dist writes it: a line per archive, in name order, and a blank line.
    const DIST_SUMS: &str = "\
1111111111111111111111111111111111111111111111111111111111111111 *noos-cli-aarch64-apple-darwin.tar.xz
2222222222222222222222222222222222222222222222222222222222222222 *noos-cli-aarch64-unknown-linux-musl.tar.xz
3333333333333333333333333333333333333333333333333333333333333333 *noos-cli-x86_64-apple-darwin.tar.xz
4444444444444444444444444444444444444444444444444444444444444444 *noos-cli-x86_64-unknown-linux-musl.tar.xz
5555555555555555555555555555555555555555555555555555555555555555 *source.tar.gz

";

    fn noos_exe() -> PathBuf {
        PathBuf::from(assert_cmd::cargo::cargo_bin!("noos"))
    }

    /// Runs the script in Windows PowerShell, which every Windows PC has.
    fn package(binary: &Path, out: &Path, sums: Option<&Path>) -> Output {
        let mut command = Command::new("powershell.exe");
        command
            .args(["-NoLogo", "-NoProfile", "-NonInteractive"])
            .args(["-ExecutionPolicy", "Bypass", "-File"])
            .arg(repo().join("scripts/package-windows.ps1"))
            .arg("-Binary")
            .arg(binary)
            .arg("-OutDir")
            .arg(out);
        if let Some(sums) = sums {
            command.arg("-Sums").arg(sums);
        }
        command.output().expect("run powershell.exe")
    }

    fn assert_packaged(output: &Output) {
        assert!(
            output.status.success(),
            "package-windows.ps1 failed: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    /// The zip and `.sha256` for this build of noos, in a temp folder.
    fn packaged() -> TempDir {
        let out = tempfile::tempdir().expect("create a temp folder");
        assert_packaged(&package(&noos_exe(), out.path(), None));
        out
    }

    fn zip_path(out: &Path) -> PathBuf {
        out.join(format!("{WINDOWS_ARCHIVE}.zip"))
    }

    /// Unpacks a zip with Windows' own tar, which reads zips, into a new temp folder.
    fn unzip(zip: &Path) -> TempDir {
        let dir = tempfile::tempdir().expect("create a temp folder");
        let status = Command::new("tar")
            .arg("-xf")
            .arg(zip)
            .arg("-C")
            .arg(dir.path())
            .status()
            .expect("run tar");
        assert!(status.success(), "tar unpacks the zip");
        dir
    }

    fn sha256_hex(bytes: &[u8]) -> String {
        use sha2::{Digest, Sha256};
        use std::fmt::Write as _;
        Sha256::digest(bytes)
            .iter()
            .fold(String::new(), |mut text, byte| {
                let _ = write!(text, "{byte:02x}");
                text
            })
    }

    /// The zip's line in a checksum file.
    fn zip_line(out: &Path) -> String {
        let zip = fs::read(zip_path(out)).expect("read the zip");
        format!("{} *{WINDOWS_ARCHIVE}.zip", sha256_hex(&zip))
    }

    /// The DLLs a Windows program imports, from its PE import table.
    fn imported_dlls(exe: &[u8]) -> Vec<String> {
        let u16_at = |at: usize| usize::from(u16::from_le_bytes([exe[at], exe[at + 1]]));
        let u32_at =
            |at: usize| u32::from_le_bytes(exe[at..at + 4].try_into().expect("4 bytes")) as usize;

        let pe = u32_at(0x3c);
        assert_eq!(&exe[pe..pe + 4], b"PE\0\0", "a PE file");
        let coff = pe + 4;
        let sections = u16_at(coff + 2);
        let optional = coff + 20;
        assert_eq!(u16_at(optional), 0x20b, "a 64-bit PE file");
        let section_table = optional + u16_at(coff + 16);
        // The import table is data directory 1, and a PE32+ optional header's directories
        // start 112 bytes in.
        let imports = u32_at(optional + 112 + 8);

        let offset = |rva: usize| {
            (0..sections)
                .map(|i| section_table + i * 40)
                .find_map(|s| {
                    let start = u32_at(s + 12);
                    let size = u32_at(s + 8).max(u32_at(s + 16));
                    (start..start + size)
                        .contains(&rva)
                        .then(|| rva - start + u32_at(s + 20))
                })
                .expect("an address in a section")
        };

        let mut dlls = Vec::new();
        let mut descriptor = offset(imports);
        while u32_at(descriptor + 12) != 0 {
            let name = offset(u32_at(descriptor + 12));
            let len = exe[name..].iter().position(|&b| b == 0).expect("a name");
            dlls.push(String::from_utf8_lossy(&exe[name..name + len]).into_owned());
            descriptor += 20;
        }
        dlls
    }

    #[test]
    fn windows_package_writes_the_zip_and_its_checksum_file() {
        let out = packaged();
        let mut names: Vec<_> = fs::read_dir(out.path())
            .expect("read the output folder")
            .map(|entry| entry.expect("an entry").file_name().into_string().unwrap())
            .collect();
        names.sort();
        assert_eq!(
            names,
            [
                format!("{WINDOWS_ARCHIVE}.zip"),
                format!("{WINDOWS_ARCHIVE}.zip.sha256"),
            ]
        );
    }

    #[test]
    fn windows_zip_holds_one_folder_with_noos_and_the_docs() {
        let out = packaged();
        let listed = Command::new("tar")
            .arg("-tf")
            .arg(zip_path(out.path()))
            .output()
            .expect("run tar");
        assert!(listed.status.success(), "tar lists the zip");
        let mut entries: Vec<_> = String::from_utf8(listed.stdout)
            .expect("UTF-8 names")
            .lines()
            .map(str::to_owned)
            .collect();
        entries.sort();
        assert_eq!(
            entries,
            [
                format!("{WINDOWS_ARCHIVE}/"),
                format!("{WINDOWS_ARCHIVE}/CHANGELOG.md"),
                format!("{WINDOWS_ARCHIVE}/LICENSE"),
                format!("{WINDOWS_ARCHIVE}/README.md"),
                format!("{WINDOWS_ARCHIVE}/noos.exe"),
            ]
        );

        let unpacked = unzip(&zip_path(out.path()));
        let folder = unpacked.path().join(WINDOWS_ARCHIVE);
        for file in ["CHANGELOG.md", "LICENSE", "README.md"] {
            assert_eq!(
                fs::read(folder.join(file)).expect("read the zipped file"),
                fs::read(repo().join(file)).expect("read the repo's file"),
                "{file} is the repo's"
            );
        }
        assert_eq!(
            fs::read(folder.join("noos.exe")).expect("read the zipped noos.exe"),
            fs::read(noos_exe()).expect("read noos.exe"),
            "noos.exe is the build's"
        );
    }

    #[test]
    fn windows_checksum_file_is_one_line_with_the_zip_hash() {
        let out = packaged();
        let sha256 = fs::read_to_string(out.path().join(format!("{WINDOWS_ARCHIVE}.zip.sha256")))
            .expect("read the checksum file");
        assert_eq!(sha256, format!("{}\n", zip_line(out.path())));

        let (hash, _) = sha256.split_once(' ').expect("a hash and a name");
        assert_eq!(hash.len(), 64);
        assert!(
            hash.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "lowercase hex: {hash}"
        );
    }

    #[test]
    fn windows_checksum_line_joins_sha256_sum_in_name_order() {
        let out = tempfile::tempdir().expect("create a temp folder");
        let sums = out.path().join("sha256.sum");
        fs::write(&sums, DIST_SUMS).expect("write sha256.sum");

        assert_packaged(&package(&noos_exe(), out.path(), Some(&sums)));

        let mut expected: Vec<String> = DIST_SUMS.lines().map(str::to_owned).collect();
        expected.insert(3, zip_line(out.path()));
        assert_eq!(
            fs::read_to_string(&sums).expect("read sha256.sum"),
            expected.join("\n") + "\n",
            "dist's lines stay as they were, with the zip's among them"
        );
    }

    #[test]
    fn windows_checksum_line_replaces_an_earlier_one_in_sha256_sum() {
        let out = tempfile::tempdir().expect("create a temp folder");
        let sums = out.path().join("sha256.sum");
        let stale = format!("{} *{WINDOWS_ARCHIVE}.zip", "0".repeat(64));
        let mut earlier: Vec<String> = DIST_SUMS.lines().map(str::to_owned).collect();
        earlier.insert(3, stale);
        fs::write(&sums, earlier.join("\n") + "\n").expect("write sha256.sum");

        assert_packaged(&package(&noos_exe(), out.path(), Some(&sums)));

        earlier[3] = zip_line(out.path());
        assert_eq!(
            fs::read_to_string(&sums).expect("read sha256.sum"),
            earlier.join("\n") + "\n"
        );
    }

    #[test]
    fn windows_package_without_noos_exe_leaves_no_zip() {
        let out = tempfile::tempdir().expect("create a temp folder");
        let missing = out.path().join("missing").join("noos.exe");
        let output = package(&missing, out.path(), None);
        assert!(
            !output.status.success(),
            "packaging a missing noos.exe fails"
        );
        assert!(!zip_path(out.path()).exists(), "no zip is left");
        assert!(
            !out.path()
                .join(format!("{WINDOWS_ARCHIVE}.zip.sha256"))
                .exists(),
            "no checksum file is left"
        );
    }

    #[test]
    fn windows_zipped_noos_prints_its_version() {
        let out = packaged();
        let unpacked = unzip(&zip_path(out.path()));
        let output = crate::common::output_showing_node_log(
            Command::new(unpacked.path().join(WINDOWS_ARCHIVE).join("noos.exe")).arg("--version"),
        )
        .expect("run the zipped noos.exe");
        assert_eq!(output.status.code(), Some(0));
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            format!("noos {}\n", env!("CARGO_PKG_VERSION"))
        );
        assert_eq!(String::from_utf8_lossy(&output.stderr), "");
    }

    #[test]
    fn windows_zipped_noos_needs_no_visual_cpp_runtime() {
        let out = packaged();
        let unpacked = unzip(&zip_path(out.path()));
        let exe = fs::read(unpacked.path().join(WINDOWS_ARCHIVE).join("noos.exe"))
            .expect("read the zipped noos.exe");
        let dlls: Vec<String> = imported_dlls(&exe)
            .iter()
            .map(|dll| dll.to_ascii_lowercase())
            .collect();
        assert!(
            dlls.contains(&"kernel32.dll".to_owned()),
            "the import table was read: {dlls:?}"
        );
        // The Visual C++ Redistributable's DLLs. The Universal C Runtime is part of Windows.
        for redist in ["vcruntime", "msvcp", "msvcr", "concrt", "vccorlib"] {
            assert!(
                !dlls.iter().any(|dll| dll.starts_with(redist)),
                "noos.exe imports {redist}*: {dlls:?}"
            );
        }
    }
}

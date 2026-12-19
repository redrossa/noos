//! The container image, `ghcr.io/redrossa/noos`.
//!
//! The image is built from the repo root's `Dockerfile`, around the `noos` in a release's Linux
//! archives: `scripts/image-context.sh` takes it out of `noos-cli-x86_64-unknown-linux-musl.tar.xz`
//! for `linux/amd64` and `noos-cli-aarch64-unknown-linux-musl.tar.xz` for `linux/arm64`.
//!
//! - Every pull request's CI (`.github/workflows/ci.yml`) builds those archives from its own
//!   commit, builds the image on a runner of each platform, and runs these tests against it,
//!   naming it in `NOOS_TEST_IMAGE` and the archives' folder in `NOOS_TEST_IMAGE_ARCHIVES`.
//! - Every release (`.github/workflows/release-image.yml`) builds it from the release's own
//!   archives once dist has published them, pushes it with the tags `scripts/image-tags.sh`
//!   picks, and checks what it pushed without logging in.
//!
//! A release only exists once a tag is pushed, so what only a release does is checked in the
//! workflows' settings and in the scripts they run. The tests that run containers need Docker
//! and an image, so without `NOOS_TEST_IMAGE` they say so on stderr and check nothing: CI's
//! image jobs are where they run.
//!
//! Containers run with `NOOS_NETWORK=local`, as every other test's nodes do, so no test asks
//! n0's servers anything: two containers on one Docker network reach each other directly.

use crate::release::{code_lines, repo_file};

/// Where every release's image is published.
const IMAGE: &str = "ghcr.io/redrossa/noos";

/// The release archive whose `noos` is the image's on `linux/amd64`.
const AMD64_ARCHIVE: &str = "noos-cli-x86_64-unknown-linux-musl.tar.xz";

/// The release archive whose `noos` is the image's on `linux/arm64`.
const ARM64_ARCHIVE: &str = "noos-cli-aarch64-unknown-linux-musl.tar.xz";

/// A workflow job's text: its `  <name>:` line and every line up to the next job.
fn job(workflow: &str, name: &str) -> String {
    let header = format!("  {name}:");
    let mut lines = workflow.lines().skip_while(|line| *line != header);
    let first = lines
        .next()
        .unwrap_or_else(|| panic!("the workflow has a job `{name}`"));
    let rest = lines.take_while(|line| {
        // The next job is the next line indented by exactly two spaces.
        !(line.starts_with("  ") && !line.starts_with("   ") && line.trim_end().ends_with(':'))
    });
    std::iter::once(first)
        .chain(rest)
        .collect::<Vec<_>>()
        .join("\n")
}

fn assert_has_lines(text: &str, what: &str, lines: &[&str]) {
    let code = code_lines(text);
    for line in lines {
        assert!(code.contains(line), "{what} has `{line}`");
    }
}

fn assert_mentions(text: &str, what: &str, parts: &[&str]) {
    for part in parts {
        assert!(text.contains(part), "{what} has `{part}`");
    }
}

fn assert_never_mentions(text: &str, what: &str, parts: &[&str]) {
    for part in parts {
        assert!(!text.contains(part), "{what} has no `{part}`");
    }
}

#[test]
fn image_release_runs_once_dist_publishes_a_release() {
    let workflow = repo_file(".github/workflows/release-image.yml");
    assert_has_lines(
        &workflow,
        "release-image.yml",
        &[
            "workflow_run:",
            "workflows: [Release]",
            "types: [completed]",
            "packages: write",
            "ref: ${{ github.event.workflow_run.head_sha }}",
        ],
    );
    assert_mentions(
        &workflow,
        "release-image.yml",
        &["github.event.workflow_run.conclusion == 'success'"],
    );
}

#[test]
fn image_release_pushes_the_version_and_latest_for_both_platforms() {
    let workflow = repo_file(".github/workflows/release-image.yml");
    assert_mentions(
        &workflow,
        "release-image.yml",
        &[
            "registry: ghcr.io",
            "docker/setup-qemu-action",
            "docker buildx build",
            "--platform linux/amd64,linux/arm64",
            "-f Dockerfile",
            r#"--build-arg VERSION="${TAG#v}""#,
            "--push",
            &format!(r#"sh scripts/image-tags.sh {IMAGE} "$TAG""#),
        ],
    );
}

#[test]
fn image_release_builds_from_the_release_linux_archives() {
    let workflow = repo_file(".github/workflows/release-image.yml");
    assert_mentions(
        &workflow,
        "release-image.yml",
        &[
            "gh release download",
            AMD64_ARCHIVE,
            ARM64_ARCHIVE,
            "sha256sum -c",
            "sh scripts/image-context.sh",
        ],
    );
}

#[test]
fn image_release_checks_the_published_image_without_logging_in() {
    let workflow = repo_file(".github/workflows/release-image.yml");
    let check = workflow
        .split_once("docker logout ghcr.io")
        .map(|(_, after)| after)
        .expect("the check logs out of ghcr.io first");
    assert_mentions(
        check,
        "the check after logging out",
        &[
            "docker pull --platform",
            "linux/amd64",
            "linux/arm64",
            "cmp",
            "noos --version",
        ],
    );
}

#[test]
fn image_release_leaves_the_release_and_its_assets_alone() {
    let workflow = repo_file(".github/workflows/release-image.yml");
    assert_has_lines(&workflow, "release-image.yml", &["contents: read"]);
    assert_never_mentions(
        &workflow,
        "release-image.yml",
        &[
            "contents: write",
            "gh release upload",
            "gh release create",
            "gh release edit",
            "gh release delete",
        ],
    );
    // Publishing is a workflow of its own, so dist's and the Windows zip's never wait on it.
    for other in ["release.yml", "release-windows.yml"] {
        let text = repo_file(&format!(".github/workflows/{other}"));
        assert_never_mentions(&text, other, &["ghcr.io", "docker"]);
    }
}

#[test]
fn image_ci_builds_both_platforms_from_this_commit_and_tests_them() {
    let ci = repo_file(".github/workflows/ci.yml");
    assert_has_lines(&ci, "ci.yml", &["pull_request:"]);

    let build = job(&ci, "linux-build");
    assert_has_lines(
        &build,
        "ci.yml's linux-build job",
        &[
            "- target: x86_64-unknown-linux-musl",
            "- target: aarch64-unknown-linux-musl",
        ],
    );
    assert_mentions(
        &build,
        "ci.yml's linux-build job",
        &["dist build --artifacts=local --target=${{ matrix.target }}"],
    );

    let image = job(&ci, "image");
    assert_has_lines(
        &image,
        "ci.yml's image job",
        &[
            "needs: linux-build",
            "- platform: linux/amd64",
            "- platform: linux/arm64",
        ],
    );
    assert_mentions(
        &image,
        "ci.yml's image job",
        &[
            "sh scripts/image-context.sh",
            "docker build --platform ${{ matrix.platform }}",
            "-f Dockerfile",
            "NOOS_TEST_IMAGE:",
            "NOOS_TEST_IMAGE_ARCHIVES:",
            "cargo test --locked -p noos-cli --test cli image::",
        ],
    );
    assert_never_mentions(
        &ci,
        "ci.yml",
        &[
            "--push",
            "docker push",
            "docker/login-action",
            "packages: write",
        ],
    );
}

/// `scripts/image-tags.sh` and `scripts/image-context.sh`, which the workflows run.
#[cfg(unix)]
mod scripts {
    use std::{
        fs,
        io::{self, Write},
        os::unix::fs::PermissionsExt,
        path::Path,
        process::{Command, Output, Stdio},
    };

    use super::{AMD64_ARCHIVE, ARM64_ARCHIVE, IMAGE};
    use crate::release::repo;

    /// `sh scripts/image-tags.sh <IMAGE> <tag>`, with `releases` on stdin.
    ///
    /// A script that refuses the tag exits without reading stdin, so it may be gone before the
    /// releases are all written, or before any are. Writing to a pipe nobody reads then fails
    /// with `BrokenPipe`: that is the script having answered already, and its output says how.
    fn image_tags(tag: &str, releases: &str) -> Output {
        let mut child = Command::new("sh")
            .arg(repo().join("scripts/image-tags.sh"))
            .args([IMAGE, tag])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("run sh");
        let mut stdin = child.stdin.take().expect("stdin");
        match stdin.write_all(releases.as_bytes()) {
            Err(err) if err.kind() != io::ErrorKind::BrokenPipe => {
                panic!("write the releases: {err}")
            }
            _ => {}
        }
        // Closed, so a script that reads the releases sees where they end.
        drop(stdin);
        child.wait_with_output().expect("wait for sh")
    }

    fn assert_tags(output: &Output, tags: &[&str]) {
        use std::fmt::Write as _;
        assert_eq!(String::from_utf8_lossy(&output.stderr), "");
        let expected: String = tags.iter().fold(String::new(), |mut text, tag| {
            let _ = writeln!(text, "{IMAGE}:{tag}");
            text
        });
        assert_eq!(String::from_utf8_lossy(&output.stdout), expected);
        assert_eq!(output.status.code(), Some(0));
    }

    #[test]
    fn image_tags_of_the_newest_release_are_its_version_and_latest() {
        // Compared as numbers: 0.1.10 is newer than 0.1.9.
        let releases = "v0.1.9\nv0.1.10\nv0.1.2\n";
        assert_tags(&image_tags("v0.1.10", releases), &["0.1.10", "latest"]);
    }

    #[test]
    fn image_tags_of_an_older_release_leave_latest_alone() {
        let releases = "v0.1.10\nv0.1.9\nv0.2.0\n";
        assert_tags(&image_tags("v0.1.10", releases), &["0.1.10"]);
    }

    #[test]
    fn image_tags_of_the_first_release_include_latest() {
        assert_tags(&image_tags("v1.0.0", ""), &["1.0.0", "latest"]);
        // The release being published may not be listed yet, or be listed already.
        assert_tags(&image_tags("v1.0.0", "v1.0.0\n"), &["1.0.0", "latest"]);
    }

    #[test]
    fn image_tags_ignore_what_is_not_a_release_tag() {
        let releases = "v9.9.9-rc.1\nnoos-cli-v9.0.0\nlatest\n\nv0.1.0\n";
        assert_tags(&image_tags("v0.1.1", releases), &["0.1.1", "latest"]);
    }

    #[test]
    fn image_tags_refuse_a_tag_that_is_not_vxyz() {
        for tag in ["0.1.0", "v0.1", "v0.1.0-rc.1", "noos-cli-v0.1.0", ""] {
            let output = image_tags(tag, "v0.1.0\n");
            assert_eq!(
                String::from_utf8_lossy(&output.stderr),
                format!("tag is '{tag}'; it takes vX.Y.Z\n")
            );
            assert_eq!(String::from_utf8_lossy(&output.stdout), "");
            assert_eq!(output.status.code(), Some(1));
        }
    }

    /// A tag that isn't vX.Y.Z is refused before the script reads the releases, so it never
    /// reads them. With more releases than a pipe holds, writing them can only end once the
    /// script has exited, which is the race a short list loses only sometimes, every time.
    #[test]
    fn image_tags_refuse_a_bad_tag_without_reading_a_long_list() {
        let releases = "v0.1.0\n".repeat(100_000);
        let output = image_tags("v0.1", &releases);
        assert_eq!(
            String::from_utf8_lossy(&output.stderr),
            "tag is 'v0.1'; it takes vX.Y.Z\n"
        );
        assert_eq!(String::from_utf8_lossy(&output.stdout), "");
        assert_eq!(output.status.code(), Some(1));
    }

    /// A release archive at `dir/<name>`: one folder, named after the archive, with `noos`
    /// holding `bytes` and the docs dist puts next to it.
    fn write_archive(dir: &Path, name: &str, bytes: &[u8]) {
        let folder = name.trim_end_matches(".tar.xz");
        let staging = tempfile::tempdir().expect("a temp folder");
        let inner = staging.path().join(folder);
        fs::create_dir(&inner).expect("create the archive's folder");
        fs::write(inner.join("noos"), bytes).expect("write noos");
        fs::set_permissions(inner.join("noos"), fs::Permissions::from_mode(0o755))
            .expect("make noos executable");
        for doc in ["README.md", "LICENSE", "CHANGELOG.md"] {
            fs::write(inner.join(doc), doc).expect("write a doc");
        }
        let status = Command::new("tar")
            .arg("-cJf")
            .arg(dir.join(name))
            .arg("-C")
            .arg(staging.path())
            .arg(folder)
            .status()
            .expect("run tar");
        assert!(status.success(), "tar makes {name}");
    }

    fn image_context(archives: &Path, context: &Path) -> Output {
        Command::new("sh")
            .arg(repo().join("scripts/image-context.sh"))
            .arg(archives)
            .arg(context)
            .output()
            .expect("run sh")
    }

    /// Bytes no text tool would keep as they are: every byte value, twice.
    fn binary(seed: u8) -> Vec<u8> {
        (0..=u8::MAX)
            .chain(0..=u8::MAX)
            .map(|byte| byte.wrapping_add(seed))
            .collect()
    }

    #[test]
    fn image_context_takes_noos_from_each_linux_archive_byte_for_byte() {
        let archives = tempfile::tempdir().expect("a temp folder");
        write_archive(archives.path(), AMD64_ARCHIVE, &binary(0));
        write_archive(archives.path(), ARM64_ARCHIVE, &binary(7));
        let out = tempfile::tempdir().expect("a temp folder");
        let context = out.path().join("context");

        let output = image_context(archives.path(), &context);
        assert_eq!(String::from_utf8_lossy(&output.stderr), "");
        assert_eq!(String::from_utf8_lossy(&output.stdout), "");
        assert_eq!(output.status.code(), Some(0));

        for (arch, seed) in [("amd64", 0), ("arm64", 7)] {
            let noos = context.join(arch).join("noos");
            assert_eq!(fs::read(&noos).expect("read noos"), binary(seed), "{arch}");
            let mode = fs::metadata(&noos)
                .expect("noos's metadata")
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o755, "{arch}'s noos is executable");
        }
    }

    #[test]
    fn image_context_without_an_archive_fails_and_makes_nothing() {
        let archives = tempfile::tempdir().expect("a temp folder");
        write_archive(archives.path(), AMD64_ARCHIVE, &binary(0));
        let out = tempfile::tempdir().expect("a temp folder");
        let context = out.path().join("context");

        let output = image_context(archives.path(), &context);
        assert_eq!(
            String::from_utf8_lossy(&output.stderr),
            format!("no {}/{ARM64_ARCHIVE}\n", archives.path().display())
        );
        assert_eq!(String::from_utf8_lossy(&output.stdout), "");
        assert_eq!(output.status.code(), Some(1));
        assert!(!context.exists(), "no context folder is left");
    }
}

/// Containers of the image `NOOS_TEST_IMAGE` names, run with Docker.
mod containers {
    use std::{
        cell::RefCell,
        path::PathBuf,
        process::{Command, Output},
        sync::atomic::{AtomicUsize, Ordering},
        thread,
        time::{Duration, Instant},
    };

    use super::{AMD64_ARCHIVE, ARM64_ARCHIVE};

    /// How long a container's node has to answer, and a member to show up on the other end of a
    /// join: the 10 seconds the spec conventions give anything one node causes on another.
    const WAIT: Duration = Duration::from_secs(10);

    const POLL: Duration = Duration::from_millis(100);

    /// The image under test, or `None` after saying on stderr why the case checks nothing.
    fn image() -> Option<String> {
        match std::env::var("NOOS_TEST_IMAGE") {
            Ok(image) if !image.is_empty() => Some(image),
            _ => {
                eprintln!("skipped: NOOS_TEST_IMAGE names no image to run");
                None
            }
        }
    }

    fn docker(args: &[&str]) -> Output {
        Command::new("docker")
            .args(args)
            .output()
            .expect("run docker")
    }

    fn text(bytes: &[u8]) -> String {
        String::from_utf8_lossy(bytes).into_owned()
    }

    /// Runs docker and returns its stdout, failing the test if it fails.
    fn docker_ok(args: &[&str]) -> String {
        let output = docker(args);
        assert!(
            output.status.success(),
            "docker {} failed: {}{}",
            args.join(" "),
            text(&output.stdout),
            text(&output.stderr)
        );
        text(&output.stdout)
    }

    /// One value of `docker image inspect`, as JSON.
    fn inspect(image: &str, field: &str) -> serde_json::Value {
        let json = docker_ok(&[
            "image",
            "inspect",
            "--format",
            &format!("{{{{json {field}}}}}"),
            image,
        ]);
        serde_json::from_str(&json).expect("docker prints JSON")
    }

    static NEXT: AtomicUsize = AtomicUsize::new(0);

    /// A Docker name no other test, or other run, uses.
    fn unique(kind: &str) -> String {
        format!(
            "noos-test-{kind}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        )
    }

    /// A Docker network of its own, and the containers and volumes a test makes, all removed when
    /// the test ends, pass or fail.
    struct Docker {
        image: String,
        network: String,
        containers: RefCell<Vec<String>>,
        volumes: RefCell<Vec<String>>,
    }

    impl Docker {
        fn new(image: String) -> Self {
            let network = unique("net");
            docker_ok(&["network", "create", &network]);
            Self {
                image,
                network,
                containers: RefCell::new(Vec::new()),
                volumes: RefCell::new(Vec::new()),
            }
        }

        fn volume(&self) -> String {
            let volume = unique("data");
            docker_ok(&["volume", "create", &volume]);
            self.volumes.borrow_mut().push(volume.clone());
            volume
        }

        /// A container of the image with no command, and `volume` at `/data` if given, once its
        /// node answers.
        fn node(&self, volume: Option<&str>) -> String {
            let name = unique("node");
            self.containers.borrow_mut().push(name.clone());
            let mount = volume.map(|volume| format!("{volume}:/data"));
            let mut args = vec![
                "run",
                "--detach",
                "--name",
                &name,
                "--network",
                &self.network,
                "--env",
                "NOOS_NETWORK=local",
            ];
            if let Some(mount) = &mount {
                args.extend(["--volume", mount]);
            }
            args.push(&self.image);
            docker_ok(&args);

            // `noos net` answers once the node does, and starts none of its own.
            let deadline = Instant::now() + WAIT;
            while !Self::exec(&name, &["noos", "net"]).status.success() {
                assert!(
                    Instant::now() < deadline,
                    "the node in {name} did not answer: {}",
                    text(&docker(&["logs", &name]).stderr)
                );
                thread::sleep(POLL);
            }
            name
        }

        fn exec(container: &str, command: &[&str]) -> Output {
            let mut args = vec!["exec", container];
            args.extend(command);
            docker(&args)
        }

        /// `docker exec <container> noos <args>`, which must work and say nothing on stderr.
        fn noos(container: &str, args: &[&str]) -> String {
            let mut command = vec!["noos"];
            command.extend(args);
            let output = Self::exec(container, &command);
            assert_eq!(text(&output.stderr), "", "noos {}", args.join(" "));
            assert!(output.status.success(), "noos {} works", args.join(" "));
            text(&output.stdout)
        }

        /// The node ID of the node in `container`, from the first line of `noos resources`.
        fn node_id(container: &str) -> String {
            let resources = Self::noos(container, &["resources"]);
            let first = resources.lines().next().expect("a first line");
            first
                .strip_suffix(" (self)")
                .expect("the first block is this node's")
                .to_owned()
        }

        /// `docker run --rm` of the image with `args`.
        fn run(args: &[&str]) -> Output {
            let mut all = vec!["run", "--rm"];
            all.extend(args);
            docker(&all)
        }

        /// Joins the node in `joiner` to the network of the node in `inviter`, and waits until
        /// both list each other.
        fn join(joiner: &str, inviter: &str) {
            let invite = Self::noos(inviter, &["invite"]);
            assert_eq!(Self::noos(joiner, &["join", invite.trim_end()]), "");
            let joiner_id = Self::node_id(joiner);
            let inviter_id = Self::node_id(inviter);
            wait_for(&format!("{inviter} to list {joiner}"), || {
                Self::noos(inviter, &["net"]).contains(&joiner_id)
            });
            assert!(
                Self::noos(joiner, &["net"]).contains(&inviter_id),
                "{joiner} lists {inviter}"
            );
        }
    }

    impl Drop for Docker {
        fn drop(&mut self) {
            for container in self.containers.borrow().iter() {
                let _ = docker(&["rm", "--force", "--volumes", container]);
            }
            for volume in self.volumes.borrow().iter() {
                let _ = docker(&["volume", "rm", "--force", volume]);
            }
            let _ = docker(&["network", "rm", &self.network]);
        }
    }

    fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + WAIT;
        while !done() {
            assert!(Instant::now() < deadline, "waited 10 seconds for {what}");
            thread::sleep(POLL);
        }
    }

    /// The `network` and `self` rows of `noos net`.
    /// The `network` and `self` rows of `noos net`, without the name at the end of `self`: a
    /// container's hostname, which an unnamed node takes its name from, is new in each container.
    fn identity(net: &str) -> Vec<String> {
        net.lines()
            .filter(|line| line.starts_with("network ") || line.starts_with("self "))
            .map(|line| {
                line.split_whitespace()
                    .take(2)
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .collect()
    }

    #[test]
    fn image_runs_noos_start_foreground_with_no_command() {
        let Some(image) = image() else { return };
        assert_eq!(
            inspect(&image, ".Config.Cmd"),
            serde_json::json!(["noos", "start", "--foreground"])
        );
        assert_eq!(
            inspect(&image, ".Config.Entrypoint"),
            serde_json::Value::Null
        );

        let docker = Docker::new(image);
        let node = docker.node(None);
        let cmdline = Docker::exec(&node, &["cat", "/proc/1/cmdline"]);
        assert_eq!(text(&cmdline.stdout), "noos\0start\0--foreground\0");
        assert_eq!(Docker::noos(&node, &["status"]), "running\n");
    }

    #[test]
    fn image_has_noos_at_usr_local_bin_on_its_path() {
        let Some(image) = image() else { return };
        let docker = Docker::new(image);
        let output = Docker::run(&[&docker.image, "sh", "-c", "command -v noos"]);
        assert_eq!(text(&output.stdout), "/usr/local/bin/noos\n");
        assert_eq!(output.status.code(), Some(0));
    }

    #[test]
    fn image_noos_is_the_noos_in_its_platform_linux_archive() {
        let Some(image) = image() else { return };
        let archives = std::env::var_os("NOOS_TEST_IMAGE_ARCHIVES")
            .filter(|dir| !dir.is_empty())
            .map(PathBuf::from)
            .expect("NOOS_TEST_IMAGE_ARCHIVES names the folder of the image's archives");
        let archive = match inspect(&image, ".Architecture").as_str() {
            Some("amd64") => AMD64_ARCHIVE,
            Some("arm64") => ARM64_ARCHIVE,
            other => panic!("the image is for amd64 or arm64, not {other:?}"),
        };
        let folder = archive.trim_end_matches(".tar.xz");

        let expected = Command::new("tar")
            .arg("-xJOf")
            .arg(archives.join(archive))
            .arg(format!("{folder}/noos"))
            .output()
            .expect("run tar");
        assert!(expected.status.success(), "tar reads noos from {archive}");

        let docker = Docker::new(image);
        let actual = Docker::run(&["--entrypoint", "cat", &docker.image, "/usr/local/bin/noos"]);
        assert!(actual.status.success(), "cat reads the image's noos");
        assert!(
            actual.stdout == expected.stdout,
            "the image's noos is the one in {archive}"
        );
    }

    #[test]
    fn image_sets_noos_home_to_its_data_volume() {
        let Some(image) = image() else { return };
        let env = inspect(&image, ".Config.Env");
        assert!(
            env.as_array()
                .expect("a list")
                .contains(&serde_json::json!("NOOS_HOME=/data")),
            "NOOS_HOME is /data: {env}"
        );
        assert_eq!(
            inspect(&image, ".Config.Volumes"),
            serde_json::json!({ "/data": {} })
        );
    }

    #[test]
    fn image_runs_as_noos_with_uid_and_gid_1000() {
        let Some(image) = image() else { return };
        assert_eq!(inspect(&image, ".Config.User"), serde_json::json!("noos"));
        let docker = Docker::new(image);
        let output = Docker::run(&[&docker.image, "id"]);
        assert_eq!(
            text(&output.stdout),
            "uid=1000(noos) gid=1000(noos) groups=1000(noos)\n"
        );
    }

    #[test]
    fn image_data_belongs_to_noos_with_mode_0700() {
        let Some(image) = image() else { return };
        let docker = Docker::new(image);
        let output = Docker::run(&[&docker.image, "stat", "-c", "%u %g %a", "/data"]);
        assert_eq!(text(&output.stdout), "1000 1000 700\n");
    }

    #[test]
    fn image_named_volume_at_data_starts_out_writable_by_noos() {
        let Some(image) = image() else { return };
        let docker = Docker::new(image);
        let volume = docker.volume();
        let mount = format!("{volume}:/data");
        let output = Docker::run(&[
            "--volume",
            &mount,
            &docker.image,
            "stat",
            "-c",
            "%u %g %a",
            "/data",
        ]);
        assert_eq!(text(&output.stdout), "1000 1000 700\n");

        let node = docker.node(Some(&volume));
        assert_eq!(Docker::noos(&node, &["status"]), "running\n");
        let listed = Docker::exec(&node, &["ls", "/data"]);
        assert!(
            text(&listed.stdout).lines().count() > 0,
            "the node keeps its state in the volume"
        );
    }

    #[test]
    fn image_commands_work_through_docker_exec() {
        let Some(image) = image() else { return };
        let docker = Docker::new(image);
        let node = docker.node(None);

        assert_eq!(Docker::noos(&node, &["status"]), "running\n");
        assert_eq!(Docker::noos(&node, &["net"]), "not in a network\n");
        let invite = Docker::noos(&node, &["invite"]);
        assert!(
            invite.starts_with("noos1") && invite.ends_with('\n'),
            "an invite code: {invite}"
        );
        let resources = Docker::noos(&node, &["resources"]);
        assert!(
            resources.lines().next().unwrap_or("").ends_with(" (self)"),
            "this node's block comes first: {resources}"
        );

        let leave = Docker::exec(&node, &["noos", "leave"]);
        assert_eq!(text(&leave.stderr), "noos: this node is not in a network\n");
        assert_eq!(leave.status.code(), Some(1));
    }

    #[test]
    fn image_two_containers_form_a_network_and_ping_each_other() {
        let Some(image) = image() else { return };
        let docker = Docker::new(image);
        let desktop = docker.node(None);
        let laptop = docker.node(None);
        Docker::join(&laptop, &desktop);

        let desktop_id = Docker::node_id(&desktop);
        let laptop_id = Docker::node_id(&laptop);
        let net = Docker::noos(&laptop, &["net"]);
        assert!(net.starts_with("network  "), "{net}");
        assert!(net.contains(&format!("self     {laptop_id}  ")), "{net}");
        assert!(net.contains(&format!("member   {desktop_id}  ")), "{net}");

        for (from, to) in [(&laptop, &desktop_id), (&desktop, &laptop_id)] {
            let pong = Docker::noos(from, &["ping", to]);
            assert!(
                pong.ends_with(" ms, direct, post-quantum\n"),
                "a pong: {pong}"
            );
        }

        let resources = Docker::noos(&laptop, &["resources"]);
        assert!(
            resources.contains(&format!("\n\n{desktop_id}\n")),
            "the desktop has a block: {resources}"
        );

        assert_eq!(Docker::noos(&laptop, &["leave"]), "");
        assert_eq!(Docker::noos(&laptop, &["net"]), "not in a network\n");
    }

    #[test]
    fn image_recreated_container_with_the_same_volume_is_the_same_node() {
        let Some(image) = image() else { return };
        let docker = Docker::new(image);
        let volume = docker.volume();
        let first = docker.node(Some(&volume));
        let other = docker.node(None);
        Docker::join(&first, &other);
        let before = identity(&Docker::noos(&first, &["net"]));
        assert_eq!(before.len(), 2, "a network and a node ID: {before:?}");

        docker_ok(&["stop", &first]);
        docker_ok(&["rm", &first]);
        let second = docker.node(Some(&volume));

        let net = Docker::noos(&second, &["net"]);
        assert_eq!(identity(&net), before, "{net}");
        assert!(net.contains(&Docker::node_id(&other)), "{net}");
    }

    #[test]
    fn image_docker_stop_ends_the_node_within_10_seconds_with_exit_code_0() {
        let Some(image) = image() else { return };
        let docker = Docker::new(image);
        let node = docker.node(None);

        let started = Instant::now();
        docker_ok(&["stop", &node]);
        let took = started.elapsed();
        assert!(took < Duration::from_secs(10), "docker stop took {took:?}");

        let state = docker_ok(&[
            "inspect",
            "--format",
            "{{.State.Status}} {{.State.ExitCode}}",
            &node,
        ]);
        assert_eq!(state, "exited 0\n");
    }

    #[test]
    fn image_prints_its_version() {
        let Some(image) = image() else { return };
        let docker = Docker::new(image);
        let output = Docker::run(&[&docker.image, "noos", "--version"]);
        assert_eq!(
            text(&output.stdout),
            format!("noos {}\n", env!("CARGO_PKG_VERSION"))
        );
        assert_eq!(text(&output.stderr), "");
        assert_eq!(output.status.code(), Some(0));
    }

    #[test]
    fn image_has_the_source_and_version_labels() {
        let Some(image) = image() else { return };
        let labels = inspect(&image, ".Config.Labels");
        assert_eq!(
            labels["org.opencontainers.image.source"],
            serde_json::json!("https://github.com/redrossa/noos")
        );
        assert_eq!(
            labels["org.opencontainers.image.version"],
            serde_json::json!(env!("CARGO_PKG_VERSION"))
        );
    }
}

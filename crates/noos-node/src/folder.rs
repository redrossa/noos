//! The copy of a folder `noos run --here` runs a command in, and bringing the command's changes
//! back.
//!
//! # The problem
//!
//! A person in `~/project` on a laptop runs `noos run forge --here -- make`. `make` must see the
//! project's files on forge, and the files it writes must end up in `~/project`, as if it had run
//! there. Nothing is shared between the two machines, so the folder travels:
//!
//! ```text
//! laptop: ~/project --(scan, then each entry)--> forge: <data_dir>/runs/<RUN_ID>, make runs there
//! laptop: ~/project <--(each entry make changed)-- forge: the copy, compared with what came
//! ```
//!
//! # What is copied
//!
//! Every file, folder and symbolic link under the folder, without following links: a file's
//! contents and its executable bit, and a link's target, as bytes. Paths a `.noosignore` in the
//! folder matches, with `.gitignore`'s pattern syntax, are left out; so is anything that is none of
//! the three, such as a socket. Windows has no executable bit, so there no file has one, and a
//! link is made only where Windows lets the member's user make links.
//!
//! The folder is scanned first, and nothing is sent unless every folder in it can be read and
//! written to and every file and link read: changes to a folder that can't be written to couldn't
//! be brought back. A failure names the first path that couldn't be, in byte order.
//!
//! # Bringing changes back
//!
//! Both ends know the folder as it was copied, its *original*: each path's kind, and for a file
//! its executable bit and the SHA-256 of its contents. When the command ends, the member compares
//! its copy with that, and sends each path whose state changed, and each path that is gone.
//! The node that asked keeps them aside until all have come, so a run whose connection is lost
//! brings nothing back. Then, in byte order of the paths, and deletions deepest first, each path
//! the run changed is compared with what is in the folder now:
//!
//! - the same as the original: nothing changed here, so the run's version is written;
//! - the same as the run's version: both made the same change, so nothing is done;
//! - anything else, the path changed here too, and the version here is kept. The run's version is
//!   written beside it, at `<path>.noos-<RUN_ID>`, and reported, unless the run deleted it: then
//!   there is nothing to write, and the version here is simply kept.
//!
//! A folder the run deleted that holds something here that the run didn't see is kept, with what
//! it holds. A folder the run's version is written beside takes what the run put in it along.
//!
//! The first change that can't be written stops it: those before it were brought back, and none
//! after it.

use std::{
    collections::{BTreeMap, HashSet},
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

use ignore::gitignore::{Gitignore, GitignoreBuilder};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// How much of a file one [`Item::Chunk`] carries: well within a frame.
const CHUNK: usize = 32 * 1024;

/// The file in the folder whose patterns leave paths out of the copy.
pub(crate) const IGNORE_FILE: &str = ".noosignore";

/// A path under a folder, as its parts, each a file name's bytes: as they are on Unix, and as
/// UTF-8 on Windows.
pub(crate) type RelPath = Vec<Vec<u8>>;

/// One piece of a folder as it travels: the copy, and the changes brought back. A file is
/// [`Item::File`], then its contents as [`Item::Chunk`]s, then [`Item::FileEnd`]. A folder comes
/// before what is in it, and [`Item::Done`] last.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) enum Item {
    /// A folder.
    Dir { path: RelPath },
    /// A file, whose contents follow.
    File { path: RelPath, executable: bool },
    /// The next bytes of the file.
    Chunk(Vec<u8>),
    /// The file's contents are all there.
    FileEnd,
    /// A symbolic link.
    Link { path: RelPath, target: Vec<u8> },
    /// Nothing is at this path any more: only in changes.
    Removed { path: RelPath },
    /// That was all.
    Done,
}

/// What is at a path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum State {
    Dir,
    File {
        executable: bool,
        hash: [u8; 32],
    },
    Link {
        target: Vec<u8>,
    },
    /// Something that is none of the others, such as a socket, which is never the same as
    /// anything.
    Other,
}

/// What was at each path when the folder was copied.
pub(crate) type Manifest = BTreeMap<RelPath, State>;

/// The patterns of a `.noosignore`.
pub(crate) struct Ignore(Gitignore);

impl Ignore {
    /// The patterns in `text`, a `.noosignore`'s contents. A line that isn't a pattern is left out,
    /// as git leaves it out.
    pub(crate) fn new(text: &[u8]) -> Self {
        let mut builder = GitignoreBuilder::new(".");
        for line in String::from_utf8_lossy(text).lines() {
            let _ = builder.add_line(None, line);
        }
        Ignore(builder.build().unwrap_or_else(|_| Gitignore::empty()))
    }

    /// Whether the patterns leave `path` out, or a folder it is in.
    pub(crate) fn ignores(&self, path: &RelPath, is_dir: bool) -> bool {
        self.0
            .matched_path_or_any_parents(relative(path), is_dir)
            .is_ignore()
    }

    /// Whether the patterns leave `path` itself out, for a walk that doesn't enter folders they
    /// leave out.
    fn ignores_itself(&self, path: &RelPath, is_dir: bool) -> bool {
        self.0.matched(relative(path), is_dir).is_ignore()
    }
}

/// `path` as a relative path.
fn relative(path: &RelPath) -> PathBuf {
    path.iter().map(|part| os_string(part)).collect()
}

/// `path` under `root`.
pub(crate) fn join(root: &Path, path: &RelPath) -> PathBuf {
    let mut joined = root.to_path_buf();
    for part in path {
        joined.push(os_string(part));
    }
    joined
}

/// The byte order paths are shown in: by the path under `root` as the system writes it.
fn shown_order(root: &Path, path: &RelPath) -> Vec<u8> {
    join(root, path).into_os_string().into_encoded_bytes()
}

/// A file name's bytes as the system takes them.
fn os_string(bytes: &[u8]) -> std::ffi::OsString {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        std::ffi::OsString::from_vec(bytes.to_vec())
    }
    #[cfg(not(unix))]
    {
        std::ffi::OsString::from(String::from_utf8_lossy(bytes).into_owned())
    }
}

/// A file name's bytes, or `None` for a name Windows has that isn't Unicode, which can't travel.
fn name_bytes(name: &std::ffi::OsStr) -> Option<Vec<u8>> {
    // On Unix a name's encoded bytes are the name's own bytes, and on Windows they are its UTF-8
    // when it is Unicode.
    (cfg!(unix) || name.to_str().is_some()).then(|| name.as_encoded_bytes().to_vec())
}

/// Whether `path` names something under a folder, and nothing outside it: at least one part, and
/// each a single file name, not `.` or `..`.
pub(crate) fn valid(path: &RelPath) -> bool {
    !path.is_empty()
        && path.iter().all(|part| {
            let forbidden: &[u8] = if cfg!(windows) { b"/\\:\0" } else { b"/\0" };
            !part.is_empty()
                && part != b"."
                && part != b".."
                && !part.iter().any(|byte| forbidden.contains(byte))
        })
}

/// What a scan or a reader found and how.
#[derive(Debug, Clone)]
enum Kind {
    Dir,
    File { executable: bool },
    Link { target: Vec<u8> },
}

/// A folder scanned to be copied: what `.noosignore` says, and every path to copy, each folder
/// before what is in it.
pub(crate) struct Snapshot {
    root: PathBuf,
    ignore_text: Vec<u8>,
    entries: Vec<(RelPath, Kind)>,
}

/// Scan the folder at `root`, or the first path in it, in byte order, that can't be copied or its
/// changes couldn't be brought back to.
pub(crate) fn scan(root: &Path) -> Result<Snapshot, PathBuf> {
    let mut failed = Vec::new();

    let ignore_path = root.join(IGNORE_FILE);
    let ignore_text = match fs::read(&ignore_path) {
        Ok(text) => text,
        Err(err) if err.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(_) => {
            failed.push(ignore_path);
            Vec::new()
        }
    };
    let ignore = Ignore::new(&ignore_text);

    let mut entries = Vec::new();
    if !writable(root) {
        failed.push(root.to_path_buf());
    }
    walk(root, &Vec::new(), &ignore, &mut entries, &mut failed);

    match failed.into_iter().min_by(|a, b| {
        a.as_os_str()
            .as_encoded_bytes()
            .cmp(b.as_os_str().as_encoded_bytes())
    }) {
        Some(path) => Err(path),
        None => Ok(Snapshot {
            root: root.to_path_buf(),
            ignore_text,
            entries,
        }),
    }
}

/// Add what is in the folder `dir`, at `path` under the folder scanned, to `entries`, and what can't be
/// copied to `failed`.
fn walk(
    dir: &Path,
    path: &RelPath,
    ignore: &Ignore,
    entries: &mut Vec<(RelPath, Kind)>,
    failed: &mut Vec<PathBuf>,
) {
    let Ok(listing) = fs::read_dir(dir) else {
        failed.push(dir.to_path_buf());
        return;
    };
    for entry in listing {
        let Ok(entry) = entry else {
            failed.push(dir.to_path_buf());
            return;
        };
        let at = entry.path();
        let Some(name) = name_bytes(&entry.file_name()) else {
            failed.push(at);
            continue;
        };
        let mut child = path.clone();
        child.push(name);
        let Ok(kind) = entry.file_type() else {
            failed.push(at);
            continue;
        };

        if kind.is_symlink() {
            if ignore.ignores_itself(&child, false) {
                continue;
            }
            match fs::read_link(&at) {
                Ok(target) => entries.push((
                    child,
                    Kind::Link {
                        target: target_bytes(&target),
                    },
                )),
                Err(_) => failed.push(at),
            }
        } else if kind.is_dir() {
            if ignore.ignores_itself(&child, true) {
                continue;
            }
            if !writable(&at) {
                failed.push(at.clone());
            }
            entries.push((child.clone(), Kind::Dir));
            walk(&at, &child, ignore, entries, failed);
        } else if kind.is_file() {
            if ignore.ignores_itself(&child, false) {
                continue;
            }
            match File::open(&at).and_then(|file| file.metadata()) {
                Ok(meta) => entries.push((
                    child,
                    Kind::File {
                        executable: executable(&meta).unwrap_or(false),
                    },
                )),
                Err(_) => failed.push(at),
            }
        }
    }
}

/// Whether what can be created and deleted in the folder at `path` can be: what bringing changes
/// back into it takes.
#[cfg(unix)]
fn writable(path: &Path) -> bool {
    use rustix::fs::{Access, access};
    access(path, Access::WRITE_OK | Access::EXEC_OK).is_ok()
}

/// The same on Windows, where who may write a folder is its access list's to say, which only
/// trying tells: a file is created in it, and deleted.
#[cfg(windows)]
fn writable(path: &Path) -> bool {
    use rand::Rng;
    let name = format!(".noos-probe-{:016x}", rand::rng().next_u64());
    let probe = path.join(name);
    match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
    {
        Ok(file) => {
            drop(file);
            fs::remove_file(&probe).is_ok()
        }
        Err(_) => false,
    }
}

/// Whether a file's executable bit is set: `None` on Windows, which has none.
fn executable(meta: &fs::Metadata) -> Option<bool> {
    #[cfg(unix)]
    let mode = {
        use std::os::unix::fs::PermissionsExt;
        Some(meta.permissions().mode())
    };
    #[cfg(not(unix))]
    let mode: Option<u32> = {
        let _ = meta;
        None
    };
    mode.map(|mode| mode & 0o111 != 0)
}

/// A link's target as bytes.
fn target_bytes(target: &Path) -> Vec<u8> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        target.as_os_str().as_bytes().to_vec()
    }
    #[cfg(not(unix))]
    {
        target.to_string_lossy().into_owned().into_bytes()
    }
}

/// Make a link at `at` to `target`. On Windows, a link to a folder when its target, from the
/// link's folder, is one.
fn make_link(target: &[u8], at: &Path) -> io::Result<()> {
    let target = PathBuf::from(os_string(target));
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&target, at)
    }
    #[cfg(windows)]
    {
        let from = at.parent().unwrap_or(Path::new("")).join(&target);
        if from.is_dir() {
            std::os::windows::fs::symlink_dir(&target, at)
        } else {
            std::os::windows::fs::symlink_file(&target, at)
        }
    }
}

impl Snapshot {
    /// The `.noosignore` it was scanned with, empty when there is none.
    pub(crate) fn ignore_text(&self) -> &[u8] {
        &self.ignore_text
    }

    /// What sends it, one item at a time.
    pub(crate) fn reader(&self) -> Reader {
        Reader::new(
            self.root.clone(),
            self.entries
                .iter()
                .map(|(path, kind)| match kind {
                    Kind::Dir => Entry::Dir(path.clone()),
                    Kind::File { executable } => Entry::File(path.clone(), *executable),
                    Kind::Link { target } => Entry::Link(path.clone(), target.clone()),
                })
                .collect(),
        )
    }
}

/// One path a [`Reader`] sends.
enum Entry {
    Dir(RelPath),
    File(RelPath, bool),
    Link(RelPath, Vec<u8>),
    Removed(RelPath),
}

/// Reads paths under a folder as [`Item`]s, and what it sent as a [`Manifest`].
pub(crate) struct Reader {
    root: PathBuf,
    entries: std::vec::IntoIter<Entry>,
    /// The file being sent: its path, its executable bit, the file, and its hash so far.
    file: Option<(RelPath, bool, File, Sha256)>,
    sent: Manifest,
    done: bool,
}

impl Reader {
    fn new(root: PathBuf, entries: Vec<Entry>) -> Self {
        Self {
            root,
            entries: entries.into_iter(),
            file: None,
            sent: Manifest::new(),
            done: false,
        }
    }

    /// The next item, `None` after [`Item::Done`], or the path that couldn't be read.
    pub(crate) fn next_item(&mut self) -> Result<Option<Item>, PathBuf> {
        if let Some((path, _, file, hash)) = &mut self.file {
            let mut chunk = vec![0; CHUNK];
            let read = loop {
                match file.read(&mut chunk) {
                    Ok(read) => break read,
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => (),
                    Err(_) => return Err(join(&self.root, path)),
                }
            };
            if read > 0 {
                chunk.truncate(read);
                hash.update(&chunk);
                return Ok(Some(Item::Chunk(chunk)));
            }
            let (path, executable, _, hash) = self.file.take().expect("a file being sent");
            let state = State::File {
                executable,
                hash: hash.finalize().into(),
            };
            self.sent.insert(path, state);
            return Ok(Some(Item::FileEnd));
        }

        let Some(entry) = self.entries.next() else {
            if self.done {
                return Ok(None);
            }
            self.done = true;
            return Ok(Some(Item::Done));
        };
        Ok(Some(match entry {
            Entry::Dir(path) => {
                self.sent.insert(path.clone(), State::Dir);
                Item::Dir { path }
            }
            Entry::Link(path, target) => {
                self.sent.insert(
                    path.clone(),
                    State::Link {
                        target: target.clone(),
                    },
                );
                Item::Link { path, target }
            }
            Entry::Removed(path) => Item::Removed { path },
            Entry::File(path, executable) => {
                let at = join(&self.root, &path);
                let file = File::open(&at).map_err(|_| at)?;
                self.file = Some((path.clone(), executable, file, Sha256::new()));
                Item::File { path, executable }
            }
        }))
    }

    /// What it sent, once it is done.
    pub(crate) fn into_manifest(self) -> Manifest {
        self.sent
    }
}

/// Create the folder at `path`, which its parent holds, private to this user: mode `0700`, or an
/// access list of this user alone on Windows.
fn create_private_dir(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(path)
    }
    #[cfg(windows)]
    {
        noos_sys::windows::create_dir(path)
    }
}

/// Delete the folder at `path` and all it holds, even folders a command took its own
/// permissions away from.
pub(crate) fn remove_all(path: &Path) {
    let removed = fs::remove_dir_all(path).is_ok() || !path.exists();
    #[cfg(unix)]
    if !removed {
        fn open_up(dir: &Path) {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
            if let Ok(listing) = fs::read_dir(dir) {
                for entry in listing.flatten() {
                    if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                        open_up(&entry.path());
                    }
                }
            }
        }
        open_up(path);
        let _ = fs::remove_dir_all(path);
    }
    // A file a process that is ending still has open can't be deleted on Windows for moments.
    #[cfg(not(unix))]
    for _ in 0..20 {
        if removed || fs::remove_dir_all(path).is_ok() || !path.exists() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// A file being written from [`Item::Chunk`]s: its path, its executable bit, the file, where it
/// is, and its hash so far.
struct Writing {
    path: RelPath,
    executable: bool,
    file: File,
    at: PathBuf,
    hash: Sha256,
}

impl Writing {
    fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.hash.update(bytes);
        self.file.write_all(bytes)
    }

    fn state(self) -> (RelPath, PathBuf, State) {
        self.file.sync_all().ok();
        (
            self.path,
            self.at,
            State::File {
                executable: self.executable,
                hash: self.hash.finalize().into(),
            },
        )
    }
}

/// An error for an item that doesn't fit where it came.
fn out_of_place(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what.to_owned())
}

/// Create the file at `at`, which isn't there, with the executable bit `executable` on Unix.
fn create_file(at: &Path, executable: bool) -> io::Result<File> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(if executable { 0o777 } else { 0o666 });
    }
    #[cfg(not(unix))]
    let _ = executable;
    options.open(at)
}

/// The copy of a folder on the member, which a command runs in: private to the user its node runs
/// as, and deleted when this is dropped.
pub(crate) struct Copy {
    root: PathBuf,
    ignore: Ignore,
    /// What came, as it came.
    original: Manifest,
    /// The folders made, which is where a path may go.
    dirs: HashSet<RelPath>,
    file: Option<Writing>,
    /// The links still to make, once everything else is there: on Windows, a link to a folder is
    /// made as one only when the folder is there.
    links: Vec<(PathBuf, Vec<u8>)>,
}

impl Copy {
    /// A new, empty copy at `root`, whose parent folder `runs` holds the copies: both private.
    /// `ignore` is the `.noosignore` it was made with, whose paths aren't brought back.
    pub(crate) fn create(root: PathBuf, ignore: &[u8]) -> io::Result<Self> {
        if let Some(runs) = root.parent() {
            create_private_dir(runs)?;
        }
        // Left by a node that stopped with a run, whose ID can't come again: not this run's.
        remove_all(&root);
        create_private_dir(&root)?;
        Ok(Self {
            root,
            ignore: Ignore::new(ignore),
            original: Manifest::new(),
            dirs: HashSet::new(),
            file: None,
            links: Vec::new(),
        })
    }

    /// Where it is.
    pub(crate) fn root(&self) -> &Path {
        &self.root
    }

    /// Add `item` to the copy: `true` once it is [`Item::Done`].
    pub(crate) fn receive(&mut self, item: Item) -> io::Result<bool> {
        if let Some(writing) = &mut self.file {
            return match item {
                Item::Chunk(bytes) => writing.write(&bytes).map(|()| false),
                Item::FileEnd => {
                    let (path, _, state) = self.file.take().expect("a file").state();
                    self.original.insert(path, state);
                    Ok(false)
                }
                _ => Err(out_of_place("an item in the middle of a file")),
            };
        }

        let path = match &item {
            Item::Done => {
                for (at, target) in self.links.drain(..) {
                    make_link(&target, &at)?;
                }
                return Ok(true);
            }
            Item::Dir { path } | Item::File { path, .. } | Item::Link { path, .. } => path.clone(),
            _ => return Err(out_of_place("an item out of place")),
        };
        let parent_made = path.len() == 1 || self.dirs.contains(&path[..path.len() - 1]);
        if !valid(&path) || !parent_made || self.original.contains_key(&path) {
            return Err(out_of_place("a path that is not in the folder"));
        }
        let at = join(&self.root, &path);
        match item {
            Item::Dir { .. } => {
                fs::create_dir(&at)?;
                self.dirs.insert(path.clone());
                self.original.insert(path, State::Dir);
            }
            Item::Link { target, .. } => {
                self.links.push((at, target.clone()));
                self.original.insert(path, State::Link { target });
            }
            Item::File { executable, .. } => {
                let file = create_file(&at, executable)?;
                self.file = Some(Writing {
                    path,
                    executable,
                    file,
                    at,
                    hash: Sha256::new(),
                });
            }
            _ => unreachable!("matched above"),
        }
        Ok(false)
    }

    /// What sends the changes made in the copy since it came: each path whose state changed, and
    /// each that is gone, except what `.noosignore` matches.
    pub(crate) fn changes(&self) -> Reader {
        let now = read_tree(&self.root, &self.ignore, &self.original);
        let mut entries = Vec::new();
        for path in self.original.keys() {
            if !now.contains_key(path) {
                entries.push(Entry::Removed(path.clone()));
            }
        }
        for (path, state) in now {
            if self.original.get(&path) == Some(&state) {
                continue;
            }
            entries.push(match state {
                State::Dir => Entry::Dir(path),
                State::File { executable, .. } => Entry::File(path, executable),
                State::Link { target } => Entry::Link(path, target),
                State::Other => continue,
            });
        }
        Reader::new(self.root.clone(), entries)
    }
}

impl Drop for Copy {
    fn drop(&mut self) {
        self.file = None;
        remove_all(&self.root);
    }
}

/// Every path under `root` but what `ignore` matches, with its state: a file's executable bit
/// taken from `original` where the system has none. What can't be read is left out.
fn read_tree(root: &Path, ignore: &Ignore, original: &Manifest) -> Manifest {
    fn walk(dir: &Path, path: &RelPath, ignore: &Ignore, original: &Manifest, tree: &mut Manifest) {
        let Ok(listing) = fs::read_dir(dir) else {
            return;
        };
        for entry in listing.flatten() {
            let Some(name) = name_bytes(&entry.file_name()) else {
                continue;
            };
            let mut child = path.clone();
            child.push(name);
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if ignore.ignores_itself(&child, kind.is_dir()) {
                continue;
            }
            let Ok(Some(state)) = state_of(&entry.path(), original.get(&child)) else {
                continue;
            };
            if state == State::Dir {
                walk(&entry.path(), &child, ignore, original, tree);
            }
            tree.insert(child, state);
        }
    }

    let mut tree = Manifest::new();
    walk(root, &Vec::new(), ignore, original, &mut tree);
    tree
}

/// What is at `at`, `None` when nothing is: a file's executable bit taken from `was`, what was
/// there before, where the system has none.
fn state_of(at: &Path, was: Option<&State>) -> io::Result<Option<State>> {
    let meta = match fs::symlink_metadata(at) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    let kind = meta.file_type();
    Ok(Some(if kind.is_symlink() {
        State::Link {
            target: target_bytes(&fs::read_link(at)?),
        }
    } else if kind.is_dir() {
        State::Dir
    } else if kind.is_file() {
        let executable = executable(&meta).unwrap_or(match was {
            Some(State::File { executable, .. }) => *executable,
            _ => false,
        });
        State::File {
            executable,
            hash: hash_file(at)?,
        }
    } else {
        State::Other
    }))
}

/// The SHA-256 of the file at `at`.
fn hash_file(at: &Path) -> io::Result<[u8; 32]> {
    let mut file = File::open(at)?;
    let mut hash = Sha256::new();
    let mut chunk = vec![0; CHUNK];
    loop {
        match file.read(&mut chunk) {
            Ok(0) => return Ok(hash.finalize().into()),
            Ok(read) => hash.update(&chunk[..read]),
            Err(err) if err.kind() == io::ErrorKind::Interrupted => (),
            Err(err) => return Err(err),
        }
    }
}

/// A change a run made, as it came back.
enum Change {
    Removed,
    Dir,
    /// A file, its contents kept aside at `staged`.
    File {
        executable: bool,
        hash: [u8; 32],
        staged: PathBuf,
    },
    Link {
        target: Vec<u8>,
    },
}

impl Change {
    /// What it leaves at its path.
    fn state(&self) -> Option<State> {
        match self {
            Change::Removed => None,
            Change::Dir => Some(State::Dir),
            Change::File {
                executable, hash, ..
            } => Some(State::File {
                executable: *executable,
                hash: *hash,
            }),
            Change::Link { target } => Some(State::Link {
                target: target.clone(),
            }),
        }
    }
}

/// The changes a run made, kept aside in a private folder until they have all come, which is
/// deleted when this is dropped.
pub(crate) struct Changes {
    dir: PathBuf,
    received: BTreeMap<RelPath, Change>,
    file: Option<Writing>,
    done: bool,
}

impl Changes {
    /// Changes to keep in a new folder at `dir`, whose parent holds such folders: both private.
    pub(crate) fn new(dir: PathBuf) -> io::Result<Self> {
        if let Some(parent) = dir.parent() {
            create_private_dir(parent)?;
        }
        create_private_dir(&dir)?;
        Ok(Self {
            dir,
            received: BTreeMap::new(),
            file: None,
            done: false,
        })
    }

    /// Whether every change has come.
    pub(crate) fn done(&self) -> bool {
        self.done
    }

    /// Keep `item`.
    pub(crate) fn receive(&mut self, item: Item) -> io::Result<()> {
        if let Some(writing) = &mut self.file {
            return match item {
                Item::Chunk(bytes) => writing.write(&bytes),
                Item::FileEnd => {
                    let (path, staged, state) = self.file.take().expect("a file").state();
                    let State::File { executable, hash } = state else {
                        unreachable!("a file's state");
                    };
                    self.received.insert(
                        path,
                        Change::File {
                            executable,
                            hash,
                            staged,
                        },
                    );
                    Ok(())
                }
                _ => Err(out_of_place("an item in the middle of a file")),
            };
        }

        if self.done {
            return Err(out_of_place("an item after the last"));
        }
        let (path, change) = match item {
            Item::Done => {
                self.done = true;
                return Ok(());
            }
            Item::Dir { path } => (path, Change::Dir),
            Item::Link { path, target } => (path, Change::Link { target }),
            Item::Removed { path } => (path, Change::Removed),
            Item::File { path, executable } => {
                if !valid(&path) {
                    return Err(out_of_place("a path that is not in the folder"));
                }
                let at = self.dir.join(self.received.len().to_string());
                let file = create_file(&at, false)?;
                self.received.insert(path.clone(), Change::Removed);
                self.file = Some(Writing {
                    path,
                    executable,
                    file,
                    at,
                    hash: Sha256::new(),
                });
                return Ok(());
            }
            _ => return Err(out_of_place("an item out of place")),
        };
        if !valid(&path) {
            return Err(out_of_place("a path that is not in the folder"));
        }
        self.received.insert(path, change);
        Ok(())
    }
}

impl Drop for Changes {
    fn drop(&mut self) {
        self.file = None;
        remove_all(&self.dir);
    }
}

/// What bringing a run's changes back did.
#[derive(Debug, Default)]
pub(crate) struct Applied {
    /// Each path changed here too, whose run's version was written beside it: the path, and where
    /// that version is, in byte order.
    pub(crate) kept: Vec<(PathBuf, PathBuf)>,
    /// The change that couldn't be written, which stopped it, if one couldn't.
    pub(crate) failed: Option<PathBuf>,
}

/// Bring `changes` back into the folder at `root`, which `original` was copied from with the
/// `.noosignore` `ignore`, for the run `run`: see [the module](self#bringing-changes-back).
pub(crate) fn apply(
    root: &Path,
    ignore: &Ignore,
    original: &Manifest,
    changes: &Changes,
    run: &str,
) -> Applied {
    let mut applied = Applied::default();

    let mut wanted: Vec<(&RelPath, &Change)> = changes
        .received
        .iter()
        .filter(|(path, change)| {
            let is_dir = match change {
                Change::Removed => original.get(*path) == Some(&State::Dir),
                change => matches!(change, Change::Dir),
            };
            valid(path)
                && !ignore.ignores(path, is_dir)
                && original.get(*path) != change.state().as_ref()
        })
        .collect();
    wanted.sort_by_cached_key(|(path, _)| shown_order(root, path));

    let mut bring_back =
        |path: &RelPath, change: &Change, redirects: &mut Vec<(RelPath, PathBuf)>| {
            let at = join(root, path);
            bring_back_one(
                root,
                path,
                change,
                original.get(path),
                run,
                redirects,
                &mut applied.kept,
            )
            .map_err(|()| at)
        };

    let mut redirects: Vec<(RelPath, PathBuf)> = Vec::new();
    // Deletions deepest first, so a folder is empty by the time its turn comes.
    for (path, change) in wanted.iter().rev() {
        if matches!(change, Change::Removed)
            && let Err(at) = bring_back(path, change, &mut redirects)
        {
            drop(bring_back);
            applied.failed = Some(at);
            return applied;
        }
    }
    // Links last, so on Windows a link to a folder the run made is made once the folder is there.
    let is_link = |change: &Change| matches!(change, Change::Link { .. });
    let puts = wanted.iter().filter(|(_, change)| !is_link(change));
    let links = wanted.iter().filter(|(_, change)| is_link(change));
    for (path, change) in puts.chain(links) {
        if !matches!(change, Change::Removed)
            && let Err(at) = bring_back(path, change, &mut redirects)
        {
            applied.failed = Some(at);
            break;
        }
    }
    applied.kept.sort_by(|(a, _), (b, _)| {
        a.as_os_str()
            .as_encoded_bytes()
            .cmp(b.as_os_str().as_encoded_bytes())
    });
    applied
}

/// Bring back one change, to `path` in the folder at `root`: see [`apply`]. `redirects` holds the
/// folders whose run's version went beside them, where what the run put in them goes too. `Err`
/// when it can't be written.
fn bring_back_one(
    root: &Path,
    path: &RelPath,
    change: &Change,
    was: Option<&State>,
    run: &str,
    redirects: &mut Vec<(RelPath, PathBuf)>,
    kept: &mut Vec<(PathBuf, PathBuf)>,
) -> Result<(), ()> {
    let at = &join(root, path);
    // In a folder whose run's version went beside it: it goes there too, where nothing was.
    if let Some((folder, beside)) = redirects
        .iter()
        .find(|(folder, _)| path.len() > folder.len() && path.starts_with(folder))
    {
        let mut to = beside.clone();
        for part in &path[folder.len()..] {
            to.push(os_string(part));
        }
        return write(&to, change, None).map_err(|_| ());
    }

    // Nothing is written through a link, or into what isn't a folder.
    let mut parents_there = true;
    for depth in 1..path.len() {
        match fs::symlink_metadata(join(root, &path[..depth].to_vec())) {
            Ok(meta) if meta.file_type().is_dir() => (),
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                parents_there = false;
                break;
            }
            _ => return Err(()),
        }
    }

    let now = if parents_there {
        state_of(at, was).map_err(|_| ())?
    } else {
        None
    };
    let then = change.state();
    if now == then {
        return Ok(());
    }

    if matches!(change, Change::Removed) {
        // Changed here too: the version here is kept.
        if now.as_ref() != was {
            return Ok(());
        }
        return remove(at, now.as_ref()).map_err(|_| ());
    }

    if now.as_ref() == was {
        let replacing = match now {
            // A folder the run made something else, which holds what the run didn't see here:
            // kept, with the run's version beside it.
            Some(State::Dir) => match fs::remove_dir(at) {
                Ok(()) => Some(None),
                Err(_) if fs::read_dir(at).is_ok_and(|mut it| it.next().is_some()) => None,
                Err(_) => return Err(()),
            },
            now => Some(now),
        };
        if let Some(now) = replacing {
            if !parents_there && let Some(parent) = at.parent() {
                fs::create_dir_all(parent).map_err(|_| ())?;
            }
            return write(at, change, now.as_ref()).map_err(|_| ());
        }
    }

    // Changed here too: the run's version goes beside the version here.
    let mut beside = at.as_os_str().to_owned();
    beside.push(format!(".noos-{run}"));
    let beside = PathBuf::from(beside);
    if let Some(parent) = beside.parent() {
        fs::create_dir_all(parent).map_err(|_| ())?;
    }
    if let Ok(Some(there)) = state_of(&beside, None) {
        remove(&beside, Some(&there)).map_err(|_| ())?;
    }
    write(&beside, change, None).map_err(|_| ())?;
    if matches!(change, Change::Dir) {
        redirects.push((path.clone(), beside.clone()));
    }
    kept.push((at.clone(), beside));
    Ok(())
}

/// Remove what is at `at`, which is `now`: a folder only when it is empty, and kept, with no
/// error, when it holds something.
fn remove(at: &Path, now: Option<&State>) -> io::Result<()> {
    match now {
        None => Ok(()),
        Some(State::Dir) => match fs::remove_dir(at) {
            Ok(()) => Ok(()),
            Err(_) if fs::read_dir(at).is_ok_and(|mut it| it.next().is_some()) => Ok(()),
            Err(err) => Err(err),
        },
        Some(_) => fs::remove_file(at).or_else(|err| {
            // A link to a folder, on Windows.
            if cfg!(windows) {
                fs::remove_dir(at)
            } else {
                Err(err)
            }
        }),
    }
}

/// Write `change` at `at`, replacing `now`, what is there, which isn't a folder.
fn write(at: &Path, change: &Change, now: Option<&State>) -> io::Result<()> {
    match change {
        Change::Removed => remove(at, now),
        Change::Dir => {
            if now.is_some() {
                remove(at, now)?;
            }
            fs::create_dir(at)
        }
        Change::Link { target } => {
            if now.is_some() {
                remove(at, now)?;
            }
            make_link(target, at)
        }
        Change::File {
            executable, staged, ..
        } => {
            // Written beside it first, and moved over it, so it is never half there.
            let mut temporary = at.as_os_str().to_owned();
            temporary.push(".noos-tmp");
            let temporary = PathBuf::from(temporary);
            let _ = fs::remove_file(&temporary);
            let written = (|| {
                let mut to = create_file(&temporary, *executable)?;
                io::copy(&mut File::open(staged)?, &mut to)?;
                to.sync_all()?;
                drop(to);
                // A file the run changed keeps who may read and write it here.
                if let Some(State::File { .. }) = now {
                    keep_permissions(at, &temporary, *executable)?;
                }
                if matches!(now, Some(State::Link { .. })) {
                    remove(at, now)?;
                }
                fs::rename(&temporary, at)
            })();
            if written.is_err() {
                let _ = fs::remove_file(&temporary);
            }
            written
        }
    }
}

/// Give `to` the permissions of the file at `from`, with its executable bits set as `executable`
/// says: on where reading is allowed, or all off.
#[cfg(unix)]
fn keep_permissions(from: &Path, to: &Path, executable: bool) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mode = fs::metadata(from)?.permissions().mode() & 0o7777;
    let mode = if executable {
        let mode = mode | ((mode & 0o444) >> 2);
        if mode & 0o111 == 0 {
            mode | 0o100
        } else {
            mode
        }
    } else {
        mode & !0o111
    };
    fs::set_permissions(to, fs::Permissions::from_mode(mode))
}

#[cfg(not(unix))]
fn keep_permissions(from: &Path, to: &Path, _executable: bool) -> io::Result<()> {
    let readonly = fs::metadata(from)?.permissions().readonly();
    let mut permissions = fs::metadata(to)?.permissions();
    permissions.set_readonly(readonly);
    fs::set_permissions(to, permissions)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(text: &str) -> RelPath {
        text.split('/')
            .map(|part| part.as_bytes().to_vec())
            .collect()
    }

    #[test]
    fn a_path_is_valid_only_under_the_folder() {
        assert!(valid(&path("a/b.txt")));
        assert!(!valid(&Vec::new()));
        assert!(!valid(&path("..")));
        assert!(!valid(&path("a/../b")));
        assert!(!valid(&path("a/./b")));
        assert!(!valid(&vec![b"a/b".to_vec()]));
        assert!(!valid(&vec![Vec::new()]));
    }

    #[test]
    fn noosignore_reads_gitignore_patterns() {
        let ignore = Ignore::new(b"# comment\n*.log\n!keep.log\nbuild/\n/rooted\n");
        assert!(ignore.ignores(&path("a.log"), false));
        assert!(ignore.ignores(&path("sub/a.log"), false));
        assert!(!ignore.ignores(&path("keep.log"), false));
        assert!(ignore.ignores(&path("build"), true));
        assert!(!ignore.ignores(&path("build"), false));
        assert!(ignore.ignores(&path("sub/build/x"), false));
        assert!(ignore.ignores(&path("rooted"), false));
        assert!(!ignore.ignores(&path("sub/rooted"), false));
        assert!(!ignore.ignores(&path("# comment"), false));
    }
}

//! A node's network as a tree of files, which a node on Linux or macOS serves over 9P2000.L on
//! [`Config::tree_path`](crate::Config::tree_path), `noos.9p` in its data folder, and any node on
//! its TCP address, if it has one, so that a program reads what `noos net`, `noos resources`,
//! `noos ping` and `noos exposed` print with plain file reads.
//!
//! ```text
//! version              noos-9p-v0
//! self                 this node's ID
//! network              the network's ID, or nothing in no network
//! resources            what `noos resources` prints
//! run/                 runs on the node noos chooses, as `noos run` without a node ID
//!   new                a JSON line written here starts a run, then reads its number
//!   <N>/               one per run started here: node, stdin, stdout, stderr, status
//! nodes/
//!   <NODE_ID>/         one per node `noos resources` lists
//!     resources        its block in `noos resources`, after its first line, unindented
//!     ping             a member's: reading pings it, and gives the line `noos ping` prints
//!     exposed          this node's: what `noos exposed` prints
//!     run/             a member's: runs on that member, as `noos run <NODE_ID>`
//! ```
//!
//! Each line ends in a newline. What a file reads is computed when it is opened, from what the
//! node holds then: only `ping` dials anyone. A ping that fails as `noos ping` would say fails
//! the read, with `EHOSTUNREACH` for a member that can't be reached and `EIO` otherwise. The
//! `ninep` module says how the files are served, and the rest: nothing but a `run/new` and a run's
//! `stdin` can be written, and a path that isn't there is `ENOENT`. The `tree_runs` module says
//! how runs work.
//!
//! The socket is the node's like its data folder is: mode `0600`, in a folder with mode `0700`,
//! so only the user the node runs as can connect to it. A node binds it just before its own
//! socket, and removes it as it stops; one a node that was killed left is replaced by the next.
//! Windows has no `noos.9p`.
//!
//! A node with [`Config::tree_address`](crate::Config::tree_address), from `NOOS_9P_ADDRESS`,
//! serves the same tree on that loopback TCP address too, on every platform. Any program on the
//! machine can connect there, so an attach must name the token in
//! [`Config::tree_token_path`](crate::Config::tree_token_path), which only the node's user can
//! read. The node listens on the address as it starts, before anything else binds, and fails to
//! start if it can't; it writes a new token just before it serves the tree, and removes it as it
//! stops. A token a node that was killed left is removed by the next node, with an address or
//! without.

use std::{collections::HashMap, sync::Arc, time::Duration};

use iroh::Endpoint;

use crate::{
    Hardware, MemberHardware, NodeId, Resources, Usage, exposed_text, hardware_lines,
    network_store::NetworkStore,
    ninep::{Access, Contents, EHOSTUNREACH, EIO, Kind, Tree},
    ping_line,
    protocol::Failure,
    remote::MemberHandler,
    resources::HardwareStore,
    resources_text,
    sockets::ExposedStore,
    tree_runs::{Handle, RunFile, Scope, TreeRuns},
    usage::UsageStore,
};

/// What `version` reads: the version of this tree's layout.
const VERSION: &str = "noos-9p-v0\n";

/// Everything the files are computed from: what the node's own commands are answered from.
pub(crate) struct NetworkTree {
    pub(crate) this: NodeId,
    pub(crate) endpoint: Endpoint,
    pub(crate) store: Arc<NetworkStore>,
    pub(crate) hardware: Arc<HardwareStore>,
    pub(crate) usage: Arc<UsageStore>,
    pub(crate) exposed: Arc<ExposedStore>,
    pub(crate) member: MemberHandler,
    pub(crate) ping_limit: Duration,
    /// The runs started through the tree's `run/` directories.
    pub(crate) runs: TreeRuns,
}

/// What a path in the tree is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Place {
    Root,
    Version,
    Self_,
    Network,
    Resources,
    Nodes,
    Node(NodeId),
    NodeResources(NodeId),
    Ping(NodeId),
    Exposed,
    /// A `run/`: the root's, or a member's.
    Runs(Scope),
    /// Its `new`.
    RunNew(Scope),
    /// A run's directory in it, by number.
    Run(Scope, u64),
    /// A file in a run's directory.
    RunFile(Scope, u64, RunFile),
}

impl NetworkTree {
    /// The nodes `noos resources` lists: this one, and every member, by node ID.
    fn nodes(&self) -> Vec<NodeId> {
        let mut nodes: Vec<NodeId> = self
            .hardware
            .report(&self.store)
            .into_iter()
            .map(|(node, _)| node)
            .collect();
        nodes.push(self.this);
        nodes.sort();
        nodes
    }

    /// The node `name` is the full ID of, as `noos net` prints it, if `noos resources` lists it.
    fn node(&self, name: &str) -> Option<NodeId> {
        self.nodes()
            .into_iter()
            .find(|node| node.to_string() == name)
    }

    /// What `path` is, now, if anything.
    fn place(&self, path: &[String]) -> Option<Place> {
        let names: Vec<&str> = path.iter().map(String::as_str).collect();
        match names.as_slice() {
            [] => Some(Place::Root),
            ["version"] => Some(Place::Version),
            ["self"] => Some(Place::Self_),
            ["network"] => Some(Place::Network),
            ["resources"] => Some(Place::Resources),
            ["nodes"] => Some(Place::Nodes),
            ["nodes", node] => self.node(node).map(Place::Node),
            ["nodes", node, file] => {
                let node = self.node(node)?;
                match *file {
                    "resources" => Some(Place::NodeResources(node)),
                    "ping" if node != self.this => Some(Place::Ping(node)),
                    "exposed" if node == self.this => Some(Place::Exposed),
                    "run" if node != self.this => Some(Place::Runs(Scope::Member(node))),
                    _ => None,
                }
            }
            ["run", rest @ ..] => self.run_place(Scope::Anywhere, rest),
            ["nodes", node, "run", rest @ ..] => {
                let node = self.node(node).filter(|node| *node != self.this)?;
                self.run_place(Scope::Member(node), rest)
            }
            _ => None,
        }
    }

    /// What `names` below `scope`'s `run/` are, if anything.
    fn run_place(&self, scope: Scope, names: &[&str]) -> Option<Place> {
        match names {
            [] => Some(Place::Runs(scope)),
            ["new"] => Some(Place::RunNew(scope)),
            [number] => self.run_number(scope, number).map(|n| Place::Run(scope, n)),
            [number, file] => {
                let number = self.run_number(scope, number)?;
                RunFile::from_name(file).map(|file| Place::RunFile(scope, number, file))
            }
            _ => None,
        }
    }

    /// The run `name` is the number of in `scope`'s `run/`, written as its directory is named,
    /// if it is there.
    fn run_number(&self, scope: Scope, name: &str) -> Option<u64> {
        let number: u64 = name.parse().ok()?;
        (number.to_string() == name && self.runs.contains(scope, number)).then_some(number)
    }

    /// What `noos resources` reports, from what this node holds now.
    async fn resources(&self) -> Resources {
        let members = members(
            self.hardware.report(&self.store),
            self.usage.report(&self.store),
        );

        Resources {
            // This node's own may still be being read, for a node that just started.
            hardware: self.hardware.own().await,
            usage: self.usage.own(),
            members,
        }
    }

    /// The lines of `node`'s block in `noos resources`, after its first, unindented.
    async fn node_resources(&self, node: NodeId) -> String {
        if node == self.this {
            return hardware_lines(Some(&self.hardware.own().await), &self.usage.own());
        }
        let resources = self.resources().await;
        let member = resources.members.iter().find(|member| member.node == node);
        match member {
            Some(member) => hardware_lines(member.hardware.as_ref(), &member.usage),
            None => hardware_lines(None, &Usage::default()),
        }
    }

    /// Ping `node`, and the line `noos ping` prints for its answer; `None` when it isn't a member
    /// any more.
    async fn ping(&self, node: NodeId) -> Option<Result<Vec<u8>, u32>> {
        let member = self.store.member_addr(node)?;
        let pong = self
            .member
            .ping(&self.endpoint, &member, self.ping_limit)
            .await;

        Some(match pong {
            Ok(pong) => Ok(ping_line(node, &pong).into_bytes()),
            Err(Failure::Unreachable { .. }) => Err(EHOSTUNREACH),
            Err(_) => Err(EIO),
        })
    }

    /// What `place`, a file, reads, unless that means acting, as a ping does.
    async fn contents(&self, place: Place) -> Option<String> {
        Some(match place {
            Place::Version => VERSION.to_owned(),
            Place::Self_ => format!("{}\n", self.this),
            Place::Network => self
                .store
                .network_id()
                .map_or_default(|network| format!("{network}\n")),
            Place::Resources => resources_text(self.this, &self.resources().await),
            Place::NodeResources(node) => self.node_resources(node).await,
            Place::Exposed => exposed_text(&self.exposed.list()),
            Place::RunNew(_) => String::new(),
            Place::Root
            | Place::Nodes
            | Place::Node(_)
            | Place::Ping(_)
            | Place::Runs(_)
            | Place::Run(..)
            | Place::RunFile(..) => return None,
        })
    }
}

/// Each member in `hardware` with its usage from `usages`, or an unknown usage when `usages`
/// lacks it. The two are separate reads of the member list, so a member that joins or leaves
/// between them is in one and not the other.
fn members(
    hardware: Vec<(NodeId, Option<Hardware>)>,
    usages: Vec<(NodeId, Usage)>,
) -> Vec<MemberHardware> {
    // By node, as `Client::resources` looks them up, so a member missing here costs no other
    // member its usage.
    let mut usages: HashMap<NodeId, Usage> = usages.into_iter().collect();
    hardware
        .into_iter()
        .map(|(node, hardware)| MemberHardware {
            node,
            hardware,
            usage: usages.remove(&node).unwrap_or_default(),
        })
        .collect()
}

impl Tree for NetworkTree {
    type Handle = Handle;

    fn kind(&self, path: &[String]) -> Option<Kind> {
        Some(match self.place(path)? {
            Place::Root | Place::Nodes | Place::Node(_) | Place::Runs(_) | Place::Run(..) => {
                Kind::Dir
            }
            _ => Kind::File,
        })
    }

    fn mode(&self, path: &[String]) -> u32 {
        match self.place(path) {
            Some(Place::RunNew(_)) => 0o666,
            Some(Place::RunFile(_, _, file)) => file.mode(),
            _ => 0o444,
        }
    }

    fn list(&self, path: &[String]) -> Option<Vec<(String, Kind)>> {
        let names: Vec<(String, Kind)> = match self.place(path)? {
            Place::Root => vec![
                ("network".to_owned(), Kind::File),
                ("nodes".to_owned(), Kind::Dir),
                ("resources".to_owned(), Kind::File),
                ("run".to_owned(), Kind::Dir),
                ("self".to_owned(), Kind::File),
                ("version".to_owned(), Kind::File),
            ],
            Place::Nodes => self
                .nodes()
                .into_iter()
                .map(|node| (node.to_string(), Kind::Dir))
                .collect(),
            Place::Node(node) if node == self.this => vec![
                ("exposed".to_owned(), Kind::File),
                ("resources".to_owned(), Kind::File),
            ],
            Place::Node(_) => vec![
                ("ping".to_owned(), Kind::File),
                ("resources".to_owned(), Kind::File),
                ("run".to_owned(), Kind::Dir),
            ],
            Place::Runs(scope) => {
                let mut names: Vec<(String, Kind)> = self
                    .runs
                    .numbers(scope)
                    .into_iter()
                    .map(|number| (number.to_string(), Kind::Dir))
                    .collect();
                names.push(("new".to_owned(), Kind::File));
                // By name, comparing bytes, as every directory is: `10` before `2`.
                names.sort_by(|a, b| a.0.cmp(&b.0));
                names
            }
            Place::Run(..) => RunFile::ALL
                .into_iter()
                .map(|file| (file.name().to_owned(), Kind::File))
                .collect(),
            _ => return None,
        };
        Some(names)
    }

    async fn open(&self, path: &[String], access: Access) -> Option<Contents<Handle>> {
        match self.place(path)? {
            Place::Ping(node) => self.ping(node).await.map(Contents::Fixed),
            Place::RunNew(scope) => {
                Some(Contents::Live(crate::tree_runs::TreeRuns::open_new(scope)))
            }
            Place::RunFile(scope, number, file) => self
                .runs
                .open_file(scope, number, file, access)
                .map(Contents::Live),
            place => self
                .contents(place)
                .await
                .map(|text| Contents::Fixed(Ok(text.into_bytes()))),
        }
    }

    async fn peek(&self, path: &[String]) -> Option<Vec<u8>> {
        let place = self.place(path)?;
        self.contents(place).await.map(String::into_bytes)
    }

    async fn size_of(&self, path: &[String]) -> Option<u64> {
        match self.place(path)? {
            // A run's output is sized without copying it.
            Place::RunFile(scope, number, file) => self.runs.len(scope, number, file),
            place => self.contents(place).await.map(|text| text.len() as u64),
        }
    }

    async fn read(&self, handle: &Handle, offset: u64, count: u32) -> Result<Vec<u8>, u32> {
        Ok(self.runs.read(handle, offset, count).await)
    }

    async fn write(&self, handle: &Handle, data: Vec<u8>) -> Result<u32, u32> {
        // The root's run goes where `noos run` would choose, from what `noos resources` reports.
        let resources = match handle {
            Handle::New(new) if new.scope() == Scope::Anywhere => Some(self.resources().await),
            _ => None,
        };
        self.runs.write(handle, data, resources).await
    }

    fn size(&self, handle: &Handle) -> u64 {
        crate::tree_runs::TreeRuns::size(handle)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(seed: u8) -> NodeId {
        NodeId::from(iroh::SecretKey::from_bytes(&[seed; 32]).public())
    }

    fn busy(percent: u8) -> Usage {
        Usage {
            busy: Some(percent),
            ..Usage::default()
        }
    }

    /// A member missing from the usage list, as one that joined between the two reads is, has
    /// an unknown usage, and every other member keeps its own, whatever their order.
    #[test]
    fn a_member_missing_from_the_usages_leaves_the_others_theirs() {
        let (a, b, c) = (node(1), node(2), node(3));
        let hardware = vec![(a, None), (b, None), (c, None)];
        let usages = vec![(c, busy(30)), (a, busy(10))];

        let members = members(hardware, usages);

        let usages: Vec<(NodeId, Usage)> = members
            .into_iter()
            .map(|member| (member.node, member.usage))
            .collect();
        assert_eq!(
            usages,
            vec![(a, busy(10)), (b, Usage::default()), (c, busy(30))]
        );
    }
}

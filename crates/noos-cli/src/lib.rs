//! Command-line interface for Noös.
//!
//! Parsing ([`Cli`]) is separate from behavior ([`Handler`]), so tests can
//! drive [`run`] with parsed arguments, an in-memory output stream, and a fake
//! handler.

use std::io::{self, Write};

use clap::{Args, Parser, Subcommand};

/// Private distributed harness for personal assistant agents.
#[derive(Debug, Parser)]
#[command(name = "noos", version, about)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Create an invite for another node to join this node's network.
    ///
    /// If this node is not in a network yet, a new one is formed between the
    /// two nodes when the invite is accepted.
    Invite,
    /// Join another node's network using an invite from `noos invite`.
    Join(JoinArgs),
    /// Leave this node's network.
    ///
    /// A node is in at most one network, so this is what frees it to join another
    /// one.
    Leave,
    /// Show this node's network and the members in it.
    Net,
    /// Ping another node in the network and wait for its pong.
    Ping(PingArgs),
}

#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct JoinArgs {
    /// Invite ID printed by `noos invite` on the inviting node.
    // TODO: parse into a dedicated invite ID type once the format is decided.
    pub invite_id: String,
}

#[derive(Debug, Clone, Args, PartialEq, Eq)]
pub struct PingArgs {
    /// ID of the node to ping.
    // TODO: parse into a dedicated node ID type once the format is decided.
    pub node_id: String,
}

/// Behavior behind each command. [`App`] is the real implementation.
pub trait Handler {
    fn invite(&mut self, out: &mut dyn Write) -> io::Result<()>;
    fn join(&mut self, args: &JoinArgs, out: &mut dyn Write) -> io::Result<()>;
    fn leave(&mut self, out: &mut dyn Write) -> io::Result<()>;
    fn net(&mut self, out: &mut dyn Write) -> io::Result<()>;
    fn ping(&mut self, args: &PingArgs, out: &mut dyn Write) -> io::Result<()>;
}

/// Sends a parsed command to its handler.
pub fn run(cli: Cli, handler: &mut impl Handler, out: &mut dyn Write) -> io::Result<()> {
    match cli.command {
        Command::Invite => handler.invite(out),
        Command::Join(args) => handler.join(&args, out),
        Command::Leave => handler.leave(out),
        Command::Net => handler.net(out),
        Command::Ping(args) => handler.ping(&args, out),
    }
}

/// The real command handlers.
#[derive(Debug, Default)]
pub struct App;

impl Handler for App {
    fn invite(&mut self, out: &mut dyn Write) -> io::Result<()> {
        // TODO: generate a real invite ID once the format is decided.
        let invite_id = "<invite-id>";
        writeln!(out, "Run this on the node you want to invite:")?;
        writeln!(out)?;
        writeln!(out, "    noos join {invite_id}")
    }

    fn join(&mut self, args: &JoinArgs, out: &mut dyn Write) -> io::Result<()> {
        writeln!(
            out,
            "Requesting to join the network with invite {}...",
            args.invite_id
        )
    }

    fn leave(&mut self, out: &mut dyn Write) -> io::Result<()> {
        // TODO: ask the local node to leave its network once noos-node is wired in.
        writeln!(out, "Leaving this node's network...")
    }

    fn net(&mut self, out: &mut dyn Write) -> io::Result<()> {
        // TODO: list this node's connections once networking exists.
        writeln!(out, "Not connected to any nodes.")?;
        writeln!(out)?;
        writeln!(out, "Run `noos invite` to invite another node.")
    }

    fn ping(&mut self, args: &PingArgs, out: &mut dyn Write) -> io::Result<()> {
        // TODO: send a ping over the network and report the pong and round-trip time.
        writeln!(out, "Pinging node {}...", args.node_id)
    }
}

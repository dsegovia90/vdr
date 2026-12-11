//! The tool socket: programs on this computer follow the transcript and
//! post text back, shown only to us. `wire` is the format, `backlog` what a
//! new follower is sent first, `server` the socket, `cli` the `--follow` and
//! `--post` commands.

pub mod backlog;
pub mod cli;
pub mod server;
pub mod wire;

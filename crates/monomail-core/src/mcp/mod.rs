//! The MCP server: agents reach the user's mail through the same
//! [`crate::service::Mail`] the window uses, over JSON-RPC on stdio.
//! `server` speaks the protocol, `session` holds what a session's tools
//! share, `contract` the shapes replies share, and `tools/` the tools.

mod contract;
mod server;
mod session;
mod tools;

#[cfg(test)]
mod tests;

pub use contract::Profile;
pub use server::{Server, serve_stdio};

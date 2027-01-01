//! ACP over stdio. Use [serve] for v1 or v2, or [client] to call a v1 Agent.
mod agent;
pub mod client;
mod mcp;
mod options;
mod updates;
mod wire;

pub use agent::{Agent, serve};

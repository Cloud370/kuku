//! ACP v1 over stdio. Use [serve] as a local Agent, or [client] to call another Agent.
mod agent;
pub mod client;
mod mcp;
mod options;
mod updates;
mod wire;

pub use agent::{Agent, serve};

//! mcp-klereo as a library: the Klereo Connect client and the tools built on it, without the
//! stdio transport.
//!
//! The `mcp-klereo` binary serves these tools over MCP and keeps the account in the macOS
//! login keychain. Another host (an app) brings its own secret store
//! ([`session::SecretStore`]) and runs the same tools with [`server::run`]:
//!
//! ```no_run
//! # use std::sync::Arc;
//! # use mcp_klereo::session::SecretStore;
//! # async fn demo(keychain: Arc<dyn SecretStore>) -> Result<(), String> {
//! use mcp_klereo::{client::Client, config::Config, server, session::{Credentials, Store}};
//!
//! let client = Client::with_store(Config::default(), Store::host(keychain))
//!     .map_err(|e| e.to_string())?;
//! // Once, from the host's sign-in form: checks the account and stores it.
//! client.sign_in(&Credentials::new("jane", "…")).await.map_err(|e| e.to_string())?;
//! // Then, in any later process:
//! let json = server::run(&client, "get_status", "{}").await?;
//! # Ok(()) }
//! ```

pub mod client;
pub mod config;
pub mod control;
pub mod history;
#[cfg(test)]
mod mock;
pub mod pool;
pub mod server;
pub mod session;
pub mod util;

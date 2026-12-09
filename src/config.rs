//! Runtime configuration.
//!
//! The binary reads it once from the environment ([`Config::from_env`]). Nothing is
//! required: the account normally lives in the macOS keychain, where `--login` puts it (see
//! `session.rs`).
//!
//! A host that embeds the library starts from [`Config::default`] and brings its own
//! secret store: nothing is read from the environment.

use std::env;

/// Klereo Connect: the web app and the API it calls live on the same host.
pub const DEFAULT_BASE_URL: &str = "https://connect.klereo.fr";
pub const DEFAULT_KEYCHAIN_SERVICE: &str = "mcp-klereo";
/// The `version` and `app` fields of the sign-in. The web app sends its build number with
/// a `-W` suffix and `Web`; third-party clients send their own tag and `api`.
pub const DEFAULT_CLIENT_VERSION: &str = "100-MCP";
pub const CLIENT_APP: &str = "api";
pub const DEFAULT_USER_AGENT: &str = concat!("mcp-klereo/", env!("CARGO_PKG_VERSION"));
pub const DEFAULT_TIMEOUT_SECS: u64 = 20;

#[derive(Debug, Clone)]
pub struct Config {
    pub base_url: String,
    /// Account name from `KLEREO_LOGIN`, if set.
    pub login: Option<String>,
    /// Password from `KLEREO_PASSWORD`, if set. Otherwise the keychain is used.
    pub password: Option<String>,
    pub keychain_service: String,
    pub user_agent: String,
    pub client_version: String,
    pub timeout_secs: u64,
    /// `KLEREO_ALLOW_WRITE`, or the embedding host's own setting: expose the tools that change what the pool equipment does.
    pub allow_write: bool,
}

impl Default for Config {
    /// The defaults of the binary with an empty environment: no account, read-only.
    fn default() -> Self {
        Self {
            base_url: DEFAULT_BASE_URL.to_owned(),
            login: None,
            password: None,
            keychain_service: DEFAULT_KEYCHAIN_SERVICE.to_owned(),
            user_agent: DEFAULT_USER_AGENT.to_owned(),
            client_version: DEFAULT_CLIENT_VERSION.to_owned(),
            timeout_secs: DEFAULT_TIMEOUT_SECS,
            allow_write: false,
        }
    }
}

impl Config {
    pub fn from_env() -> Self {
        Self {
            base_url: var("KLEREO_BASE_URL")
                .unwrap_or_else(|| DEFAULT_BASE_URL.to_owned())
                .trim_end_matches('/')
                .to_owned(),
            login: var("KLEREO_LOGIN"),
            password: var("KLEREO_PASSWORD"),
            keychain_service: var("KLEREO_KEYCHAIN_SERVICE")
                .unwrap_or_else(|| DEFAULT_KEYCHAIN_SERVICE.to_owned()),
            user_agent: var("KLEREO_USER_AGENT").unwrap_or_else(|| DEFAULT_USER_AGENT.to_owned()),
            client_version: var("KLEREO_CLIENT_VERSION")
                .unwrap_or_else(|| DEFAULT_CLIENT_VERSION.to_owned()),
            timeout_secs: var("KLEREO_TIMEOUT_SECS")
                .and_then(|v| v.parse().ok())
                .unwrap_or(DEFAULT_TIMEOUT_SECS),
            allow_write: var("KLEREO_ALLOW_WRITE")
                .is_some_and(|v| matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "yes")),
        }
    }
}

fn var(name: &str) -> Option<String> {
    env::var(name)
        .ok()
        .map(|v| v.trim().to_owned())
        // An unset optional field of a Claude Desktop extension may arrive as the raw
        // `${user_config.x}` placeholder: treat it as unset.
        .filter(|v| !v.is_empty() && !v.starts_with("${"))
}

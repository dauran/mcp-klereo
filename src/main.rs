//! mcp-klereo: a small local MCP server (stdio) for Klereo Connect.

mod client;
mod config;
mod control;
mod history;
#[cfg(test)]
mod mock;
mod pool;
mod server;
mod session;
mod util;

use std::io::{self, BufRead, IsTerminal, Write};

use rmcp::{ServiceExt, transport::stdio};

use crate::{
    client::{Client, Origin},
    config::Config,
    server::KlereoServer,
    session::Credentials,
};

const HELP: &str = concat!(
    "mcp-klereo ",
    env!("CARGO_PKG_VERSION"),
    "\n\n",
    "Local MCP server (stdio) for Klereo Connect (pool automation).\n",
    "Without options, speaks the Model Context Protocol on stdin/stdout.\n\n",
    "Options:\n",
    "  --login                ask for the account name and password, sign in, store them (keychain)\n",
    "  --logout               remove the stored account\n",
    "  --check                use the stored session or sign in, print the pools' status\n",
    "  --tool <name> [json]   run a tool as an MCP client would, e.g.\n",
    "                         --tool get_history '{\"hours\":48}'\n",
    "  --call <Endpoint> [k=v]…  raw call of a read endpoint (Get…), prints the JSON\n",
    "                         (reverse-engineering aid); {pool} or {pool:Name} stands for a\n",
    "                         pool's id\n",
    "  --version              print version\n\n",
    "Environment (all optional; the account defaults to the macOS keychain):\n",
    "  KLEREO_LOGIN             account name (with KLEREO_PASSWORD, or to prefill --login)\n",
    "  KLEREO_PASSWORD          password: nothing is stored, the session stays in memory\n",
    "  KLEREO_ALLOW_WRITE       1 to expose the control tools (default: off)\n",
    "  KLEREO_KEYCHAIN_SERVICE  keychain service name (default: mcp-klereo)\n",
    "  KLEREO_USER_AGENT        User-Agent (default: mcp-klereo/<version>)\n",
    "  KLEREO_CLIENT_VERSION    `version` field of the sign-in (default: 100-MCP)\n",
    "  KLEREO_BASE_URL          Klereo Connect (default: https://connect.klereo.fr)\n",
    "  KLEREO_TIMEOUT_SECS      HTTP timeout (default: 20)\n",
);

fn main() {
    if let Err(e) = run() {
        eprintln!("mcp-klereo: {e}");
        std::process::exit(1);
    }
}

type CliResult = Result<(), Box<dyn std::error::Error>>;

fn run() -> CliResult {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("-h" | "--help") => {
            print!("{HELP}");
            return Ok(());
        }
        Some("-V" | "--version") => {
            println!("mcp-klereo {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        Some("--login" | "--logout" | "--check" | "--tool" | "--call") | None => {}
        Some(a) => return Err(format!("unknown option {a} (see --help)").into()),
    }

    if !args.is_empty() {
        // CLI modes: die quietly on a closed pipe (`… | head`) like any Unix tool, instead
        // of panicking in println! (which aborts with panic = "abort"). Server mode keeps
        // Rust's default (SIGPIPE ignored, write errors handled).
        // SAFETY: called before any thread is spawned; only resets a signal disposition.
        unsafe {
            libc::signal(libc::SIGPIPE, libc::SIG_DFL);
        }
    }

    // Single-threaded runtime: the server mostly waits on stdin and on Klereo Connect.
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    rt.block_on(async {
        let cfg = Config::from_env();
        match args.first().map(String::as_str) {
            Some("--login") => login(cfg).await,
            Some("--logout") => logout(cfg),
            Some("--check") => check(&Client::new(cfg)?).await,
            Some("--tool") => tool(&Client::new(cfg)?, &args[1..]).await,
            Some("--call") => call(&Client::new(cfg)?, &args[1..]).await,
            _ => {
                // Nothing is fetched before the first tool call: a missing or refused
                // account shows up there, as a tool error the model can relay.
                let service = KlereoServer::new(Client::new(cfg)?).serve(stdio()).await?;
                service.waiting().await?;
                Ok(())
            }
        }
    })
}

/// `--login`: the only place the password is typed. Its SHA-1 is what Klereo Connect's
/// sign-in takes and, once accepted, what is stored in the keychain with the session.
async fn login(mut cfg: Config) -> CliResult {
    if cfg.password.take().is_some() {
        eprintln!("note: KLEREO_PASSWORD is ignored by --login (the password is asked for)");
    }
    let account = cfg.login.take();
    let service = cfg.keychain_service.clone();
    let client = Client::new(cfg)?;
    if !cfg!(target_os = "macos") {
        return Err(
            "--login stores the account in the macOS keychain: on this platform, set \
             KLEREO_LOGIN and KLEREO_PASSWORD instead"
                .into(),
        );
    }

    let login = match account {
        Some(login) => {
            eprintln!("Klereo Connect account name: {login}");
            login
        }
        None => prompt("Klereo Connect account name: ", false)?
            .trim()
            .to_owned(),
    };
    let password = prompt("Password: ", true)?;
    if login.is_empty() || password.is_empty() {
        return Err("the account name and the password are both needed".into());
    }

    let info = client.sign_in(&Credentials::new(&login, &password)).await?;
    eprintln!(
        "ok: Klereo Connect accepted the sign-in (session valid for {} days)",
        // A fresh token has a few seconds less than a whole week: round, do not truncate.
        (info.expires_in + 43_200) / 86_400
    );
    eprintln!(
        "ok: stored in the keychain (service '{service}'); the server signs in again by itself"
    );
    match server::status(&client, None).await {
        Ok(status) => println!("{status}"),
        // Seen by other clients: an e-mail address signs in, then lists no pool.
        Err(e) if e.contains("no pool") && login.contains('@') => {
            return Err(format!(
                "{e}: Klereo Connect lists pools under the account name, not the e-mail \
                 address. Run --login again with the account name"
            )
            .into());
        }
        Err(e) => return Err(e.into()),
    }
    Ok(())
}

fn logout(cfg: Config) -> CliResult {
    let service = cfg.keychain_service.clone();
    let store = session::Store::from_config(&cfg)?;
    if !store.persistent() {
        return Err("nothing to remove: the account comes from KLEREO_PASSWORD".into());
    }
    if store.clear()? {
        eprintln!("ok: account removed from the keychain (service '{service}')");
    } else {
        eprintln!("nothing stored in the keychain (service '{service}')");
    }
    Ok(())
}

/// `--check`: sanity test from a terminal, before wiring the server into a client.
async fn check(client: &Client) -> CliResult {
    let status = server::status(client, None).await?;
    if let Some(info) = client.session_info().await {
        let how = match info.origin {
            Origin::Stored => "stored session".to_owned(),
            Origin::SignedIn(why) => format!("signed in: {why}"),
        };
        eprintln!(
            "ok: {how} (valid for {} more hours)",
            info.expires_in / 3600
        );
    }
    eprintln!(
        "control tools: {}",
        if client.config().allow_write {
            "enabled (KLEREO_ALLOW_WRITE)"
        } else {
            "disabled"
        }
    );
    println!("{status}");
    Ok(())
}

/// `--tool <name> [json]`: what a tool returns, without an MCP client in between.
async fn tool(client: &Client, args: &[String]) -> CliResult {
    let name = args
        .first()
        .ok_or("usage: --tool <name> ['{\"argument\": \"value\"}']")?;
    let arguments = args.get(1).map_or("{}", String::as_str);
    println!("{}", server::run(client, name, arguments).await?);
    Ok(())
}

/// `--call <Endpoint> k=v…`: one raw call, pretty-printed. The output is the API's own
/// (ids, address, serial numbers): keep it out of bug reports and commits.
///
/// Only the endpoints that read (`Get…`) are allowed. `{pool}` in a value stands for the
/// id of the account's only pool, `{pool:Name}` for the id of the pool with that name:
/// ids never need copying around.
async fn call(client: &Client, args: &[String]) -> CliResult {
    let usage = "usage: --call <Endpoint> [key=value]…";
    let endpoint = args.first().ok_or(usage)?;
    if !readable(endpoint) {
        return Err(format!(
            "'{endpoint}': --call only reads (GetIndex, GetPoolDetails, GetHisto…)"
        )
        .into());
    }
    let mut values: Vec<String> = args[1..].to_vec();
    if values.iter().any(|a| a.contains("{pool")) {
        let index = server::index(client).await?;
        let pools = pool::pools(&index);
        for value in &mut values {
            *value = fill_pool(value, &pools)?;
        }
    }
    let mut fields = Vec::new();
    for a in &values {
        let pair = a
            .split_once('=')
            .ok_or_else(|| format!("expected key=value, got '{a}'"))?;
        fields.push(pair);
    }
    let v = client.post(endpoint, &fields).await?;
    println!("{}", serde_json::to_string_pretty(&v)?);
    Ok(())
}

/// Whether `--call` may reach this endpoint: the ones that read, and not the sign-in.
fn readable(endpoint: &str) -> bool {
    endpoint.starts_with("Get")
        && endpoint != "GetJWT"
        && endpoint.chars().all(|c| c.is_ascii_alphanumeric())
}

/// Replace every `{pool}` / `{pool:Name}` of `text` with the pool's id.
fn fill_pool(text: &str, pools: &[pool::Pool<'_>]) -> Result<String, String> {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("{pool") {
        let end = start
            + rest[start..]
                .find('}')
                .ok_or_else(|| format!("'{text}': unclosed {{pool…}}"))?;
        let name = match &rest[start + "{pool".len()..end] {
            "" => None,
            named => Some(
                named
                    .strip_prefix(':')
                    .ok_or_else(|| format!("'{text}': expected {{pool}} or {{pool:Name}}"))?,
            ),
        };
        let pool = pool::pick(pools, name)?;
        out.push_str(&rest[..start]);
        out.push_str(&pool.id().ok_or("this pool has no id in GetIndex")?);
        rest = &rest[end + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

/// Ask one line on the terminal (prompt on stderr, echo off for a secret). When stdin is
/// not a terminal, the line is read from it as is: `printf '%s\n' "$PW" | … --login`.
fn prompt(label: &str, secret: bool) -> io::Result<String> {
    let stdin = io::stdin();
    let tty = stdin.is_terminal();
    if tty {
        eprint!("{label}");
        io::stderr().flush()?;
    }
    let saved = if tty && secret { echo_off() } else { None };
    let mut line = String::new();
    let read = stdin.lock().read_line(&mut line);
    if let Some(saved) = saved {
        echo_restore(&saved);
        eprintln!();
    }
    read?;
    Ok(line.trim_end_matches(['\n', '\r']).to_owned())
}

/// Turn the terminal echo off; returns the settings to restore.
fn echo_off() -> Option<libc::termios> {
    // SAFETY: plain termios calls on stdin with a zero-initialised struct that
    // `tcgetattr` fills before it is read.
    unsafe {
        let mut term: libc::termios = std::mem::zeroed();
        if libc::tcgetattr(libc::STDIN_FILENO, &mut term) != 0 {
            return None;
        }
        let saved = term;
        term.c_lflag &= !libc::ECHO;
        if libc::tcsetattr(libc::STDIN_FILENO, libc::TCSAFLUSH, &term) != 0 {
            return None;
        }
        Some(saved)
    }
}

fn echo_restore(saved: &libc::termios) {
    // SAFETY: restores settings previously read by `tcgetattr` on the same descriptor.
    unsafe {
        libc::tcsetattr(libc::STDIN_FILENO, libc::TCSAFLUSH, saved);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn call_only_reads() {
        for ok in ["GetIndex", "GetPoolDetails", "GetHisto", "GetAlerts"] {
            assert!(readable(ok), "{ok}");
        }
        for no in [
            "SetOut",
            "SetParam",
            "WaitCommand",
            "GetJWT",
            "Get/../SetOut",
            "",
            "getIndex",
        ] {
            assert!(!readable(no), "{no}");
        }
    }

    #[test]
    fn fills_pool_placeholders() {
        let mut index = pool::fixtures::index();
        let pools = pool::pools(&index);
        assert_eq!(fill_pool("poolID={pool}", &pools).unwrap(), "poolID=4242");
        assert_eq!(
            fill_pool("poolID={pool:pool}", &pools).unwrap(),
            "poolID=4242"
        );
        assert_eq!(fill_pool("lang=fr", &pools).unwrap(), "lang=fr");
        assert!(
            fill_pool("{pool:Spa}", &pools)
                .unwrap_err()
                .contains("'Spa'")
        );
        assert!(fill_pool("{poolX}", &pools).is_err());
        assert!(fill_pool("{pool", &pools).is_err());
        // Several pools: `{pool}` alone is ambiguous.
        let spa = serde_json::json!({"idSystem": 4343, "poolNickname": "Spa"});
        index.as_array_mut().unwrap().push(spa);
        let pools = pool::pools(&index);
        assert!(fill_pool("{pool}", &pools).unwrap_err().contains("several"));
        assert_eq!(fill_pool("{pool:Spa}", &pools).unwrap(), "4343");
    }
}

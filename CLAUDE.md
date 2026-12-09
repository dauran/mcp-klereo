# mcp-klereo

Local stdio MCP server (Rust, rmcp) for the undocumented Klereo Connect API (pool automation), as the web app at connect.klereo.fr uses it.

- Docs, comments and commit messages in English. Conventional Commits (`feat:`, `fix:`, `docs:`, `refactor:`, `test:`, `ci:`, `chore:`).
- Keep it light: single-threaded Tokio runtime, no background tasks, no polling, no new heavy dependencies (no chrono, no tz database, no crypto crate: SHA-1 is hand-rolled in `util.rs`).
- API knowledge lives in `docs/klereo-api.md`: update it whenever an endpoint or a behaviour is verified (🔍 → ✅, with the date). Examples there and test fixtures use made-up values, never real ids, names, addresses or readings.
- Tool outputs: compact JSON, readable keys, numbers not numeric strings. `GetPoolDetails` carries the pool's address, coordinates, serial number, PIN and installer: none of it, and no pool id, ever reaches a tool output or an error message. Pools are designated by the name the user gave them.
- A tool is only built on an endpoint once its real answer has been seen with `--call`: other clients' notes describe shapes that drift.
- This is real pool equipment. Write tools stay behind `KLEREO_ALLOW_WRITE`, default to `dry_run`, only send the fields and values the web app sends for the same action, and follow the command with `WaitCommand` before reading the pool back. Every change goes through a `control::Plan` and `server::apply`: no tool builds a request itself. A command that was queued is never sent a second time.
- The outputs that dose chemicals (pH corrector, disinfectant, flocculant, hybrid disinfectant) are never written, whatever the account's access level. No tool changes dosing set points, calibrations or thresholds.
- `--call` only reaches `Get…` endpoints.
- Stay close to what the web app does: same parameters, at least 0.5 s between requests, no polling. Klereo's servers refresh a pool about every 10 minutes: asking more often brings nothing.
- The session token (a JWT, valid a week) is kept in the keychain and reused across processes: sign in only when it is about to expire or rejected.
- Only the SHA-1 of the password is stored (it is what the sign-in takes). It still signs in: treat it as a password. Never log or return it, the account name or the token; reqwest errors go through `without_url()`.
- Times are Unix seconds on the wire and the machine's local time in tool outputs (no tz database), assumed to be the pool's.
- A new tool goes in `server.rs` (router and `run`), in `mcpb/manifest.json` and in the README table.
- The crate is a library (`lib.rs`) and a binary: `main.rs` only holds the CLI and the stdio transport. The library never reads the environment on its own (`Config::from_env` is the binary's) and takes a host's `session::SecretStore` in place of the keychain.
- Before committing: `cargo fmt`, `cargo clippy --all-targets -- -D warnings`, `cargo test`.

# mcp-klereo

A small, local [MCP](https://modelcontextprotocol.io) server for **Klereo Connect**, the cloud service behind Klereo pool automation boxes, built on the API of the web app at [connect.klereo.fr](https://connect.klereo.fr).

It gives an AI assistant the pool's readings (water and air temperature, pH, redox or chlorine, filter pressure), what the equipment is doing, a week of history, and, if you enable it, control of the filtration, heating, light and auxiliaries.

> 🚧 **Work in progress.** The server signs in and reads the status and the history of a real pool. Of its control tools, setting time slots and switching an output on and off are confirmed on a real pool; putting an output on schedule or regulation and changing the water set point are not yet.

> ⚠️ The Klereo Connect API is **undocumented**. What is known about it comes from the web app's code and from other open-source clients, and is recorded in [`docs/klereo-api.md`](docs/klereo-api.md), where each item is marked as verified or not. It may break when Klereo changes its backend.

## Tools

| Tool | What it returns |
|---|---|
| `get_status` | Current state of each pool: readings, set points, regulation mode (normal, eco, wintering…), how the pool is equipped, and for each output whether it is on, what drives it and how long it ran today |
| `get_history` | Readings over time, in rows of 10 minutes to a day, with min / max / average per series. **Klereo only serves the last 7 days** to an end-user account |

Control tools, **off by default** (see [Control](#control)):

| Tool | What it does |
|---|---|
| `set_output` | Set the filtration, the heating, the light or an auxiliary to `off`, `on`, `schedule` or `regulation` |
| `set_schedule` | Replace the daily time slots of the filtration or of the light (quarters of an hour) |
| `set_water_setpoint` | Change the water temperature the heating aims at |

Outputs are compact JSON without internal ids. Example:

```json
{"pools":[{"name":"Pool","access":"user","box_last_seen_min":0,"data_age_min":9,
  "mode":"normal","treatment":"salt_electrolysis","ph_correction":"ph_minus","heater":"standard","frost_protection":true,
  "readings":{"water_c":24.3,"ph":7.31,"redox_mv":655.0,"air_c":18.4},"readings_age_min":9,
  "setpoints":{"water_c":27.0,"ph":7.2,"redox_mv":650.0},"limits":{"water_setpoint_c":[0.0,40.0],"step_c":0.5},
  "outputs":[{"output":"light","on":false,"mode":"off"},{"output":"filtration","on":true,"mode":"regulation","ran_today_h":2.5},
             {"output":"heating","on":false,"mode":"regulation","ran_today_h":0.0}],
  "alerts":0}]}
```

## Good to know

- Klereo's servers refresh a pool's data about **every 10 minutes**. Asking more often returns the same values; `data_age_min` says how old they are.
- **History is 7 days deep**, not more. To keep a season of water temperatures, something has to read it at least once a week and keep it elsewhere; this server does not.
- The probes sit in the plumbing: pH, redox and even the **water temperature** only reflect the pool while the filtration runs; once the pump stops, they drift towards the technical room's. `get_status` reports the value the regulation keeps, and `get_history` only keeps the readings taken while filtering (Klereo flags them), unless asked for `raw`.
- The address, coordinates, serial number and PIN that Klereo Connect returns with a pool never leave the server.

## Why it's light

- Single static Rust binary, no runtime to install.
- Single-threaded Tokio runtime, no background task, no polling: a few HTTPS requests when asked, spaced by half a second.
- No date, time-zone or crypto crate: the little that is needed is hand-written.

## Install

Requires a Rust toolchain (`rustup`). From a clone:

```sh
cargo install --path .
# → ~/.cargo/bin/mcp-klereo
```

## Sign in

The server signs in with a Klereo Connect account, as the web app does: no API key exists. Sign in once from a terminal:

```sh
mcp-klereo --login
# Klereo Connect account name: jane
# Password:
# ok: Klereo Connect accepted the sign-in (session valid for 7 days)
# ok: stored in the keychain (service 'mcp-klereo'); the server signs in again by itself
# {"pools":[…]}
```

Use the **account name**, not the e-mail address: other clients report that an e-mail address signs in but then lists no pool.

What is stored in the macOS keychain:

- the account name and the **SHA-1 of the password**, which is what Klereo Connect's sign-in takes. The password itself is not kept. That hash is still enough to sign in, so it is protected like a password;
- the session token (valid a week), so that the server does not sign in at every start.

`mcp-klereo --check` prints the pools' status and how the session was obtained; `mcp-klereo --logout` removes both items.

Without a keychain (Linux), set `KLEREO_LOGIN` and `KLEREO_PASSWORD`: nothing is stored.

## Use it

### Claude Desktop: one-click extension (recommended)

```sh
./scripts/pack-mcpb.sh        # needs cargo + npx; builds target/mcp-klereo.mcpb
open target/mcp-klereo.mcpb
```

Claude Desktop shows an install dialog. There is nothing to fill in; "Enable control tools" is off unless you turn it on. Update the extension by re-running the script and opening the new bundle.

### Claude Desktop: manual config

Quit Claude Desktop first (⌘Q): it rewrites this file itself. Then edit `~/Library/Application Support/Claude/claude_desktop_config.json`:

```json
{
  "mcpServers": {
    "klereo": { "command": "/Users/you/.cargo/bin/mcp-klereo" }
  }
}
```

Use an absolute path (no `~`).

### Claude Code

```sh
claude mcp add klereo -- ~/.cargo/bin/mcp-klereo
```

### From a terminal

```sh
mcp-klereo --tool get_status
mcp-klereo --tool get_history '{"series": ["water_c", "air_c"], "hours": 48}'
mcp-klereo --tool get_history '{"from": "yesterday", "step_minutes": 60}'
```

## Control

The control tools act on real pool equipment. They are not registered unless `KLEREO_ALLOW_WRITE=1` is set (in the extension: the "Enable control tools" setting).

- **Dry run by default.** A call returns what would change and the current state without sending anything; it has to be repeated with `dry_run: false` to act.
- **Never the dosing pumps.** The pH corrector, the disinfectant, the flocculant and the hybrid disinfectant cannot be driven from here, whatever the account is allowed to do. No tool touches pH, redox or chlorine set points, calibrations or alarm thresholds.
- **Only what the web app offers.** Light and auxiliaries: `off`, `on`, `schedule`. Filtration: those and `regulation`. Heating: `off` and `regulation`. The water set point stays within the range the app allows and the pool's own thresholds, in steps of 0.5 °C.
- **No needless write.** A value that is already set is not sent.
- **Followed and read back.** Klereo queues a command for the box: the server waits for its verdict (`command`: `done`, `pending` or the failure), then reads the pool again and says whether it shows the change (`applied`). A queued command is never sent twice.
- **Notes.** The answer flags what can surprise: a forced mode stays until changed back, stopping the filtration stops treatment and heating, a set point does nothing while heating is off.

```sh
KLEREO_ALLOW_WRITE=1 mcp-klereo --tool set_output '{"output": "light", "mode": "on"}'
# {"dry_run":true,"pool":"Pool","would_change":{"output":"light","mode":{"from":"off","to":"on"}},"current":{…},"notes":[…]}
KLEREO_ALLOW_WRITE=1 mcp-klereo --tool set_output '{"output": "light", "mode": "on", "dry_run": false}'
# {"dry_run":false,"pool":"Pool","changed":{…},"command":"done","applied":true,"before":{…},"after":{…},"notes":[…]}
```

Time slots are read and written for the filtration (single-speed pump) and the light only; the other outputs' slots and all timers are set in Klereo Connect.

## Reverse-engineering helper

`--call` sends one raw call to a read endpoint and prints the JSON, to explore it before a tool is built on it:

```sh
mcp-klereo --call GetIndex
mcp-klereo --call GetPoolDetails 'poolID={pool}' lang=fr
mcp-klereo --call GetHisto 'poolID={pool:Pool}' from=1796700000 to=1796786400 probeID1=16
```

`{pool}` stands for the id of the account's only pool and `{pool:Name}` for the id of the pool with that name, so ids never need copying around.

The output is the API's own, with your ids, address and serial numbers: keep it out of bug reports and commits. `--call` only reaches `Get…` endpoints: it never writes.

## Use it as a library

The crate is also a library (`mcp_klereo`): the same client and tools, without the stdio transport. A host such as an app brings its own secret store (the `SecretStore` trait: read, write and delete a named value) in place of the macOS login keychain, and runs the tools by name:

```rust
use mcp_klereo::{client::Client, config::Config, server, session::{Credentials, Store}};

let client = Client::with_store(Config::default(), Store::host(my_keychain))?;
// Once, from the host's sign-in form: checks the account and stores it.
client.sign_in(&Credentials::new(account_name, password)).await?;
// Then, in any later process:
let json = server::run(&client, "get_status", "{}").await?;
```

The store receives the same two items as the keychain (the account with the SHA-1 of the password, and the session token), in the same form. Nothing is read from the environment and `/usr/bin/security` is never run on that path. The control tools answer only with `allow_write: true` in the `Config`, and keep their `dry_run` default.

## Environment

All optional.

| Variable | Default | Purpose |
|---|---|---|
| `KLEREO_LOGIN` | – | Account name: with `KLEREO_PASSWORD`, or to prefill `--login` |
| `KLEREO_PASSWORD` | – | Password. Bypasses the keychain: nothing is stored |
| `KLEREO_ALLOW_WRITE` | off | `1` to expose the control tools |
| `KLEREO_KEYCHAIN_SERVICE` | `mcp-klereo` | Keychain service name |
| `KLEREO_USER_AGENT` | `mcp-klereo/<version>` | `User-Agent` sent to Klereo Connect |
| `KLEREO_CLIENT_VERSION` | `100-MCP` | `version` field of the sign-in |
| `KLEREO_BASE_URL` | `https://connect.klereo.fr` | Klereo Connect |
| `KLEREO_TIMEOUT_SECS` | `20` | HTTP timeout |

## Development

```sh
cargo fmt
cargo clippy --all-targets -- -D warnings
cargo test
```

The tests run the sign-in, the session handling and every tool against an in-process mock of Klereo Connect (`src/mock.rs`): nothing reaches Klereo.

## Roadmap

- [x] Read tools: status and 7-day history.
- [x] Control of the outputs and of the water set point behind `KLEREO_ALLOW_WRITE`, with `dry_run` by default, the command followed and a read-back.
- [x] Claude Desktop extension (`.mcpb`).
- [x] Confirm the server's sign-in on a real account and record it in the API notes.
- [x] Tell the pool's readings from the plumbing's in the history.
- [x] Confirm a write on a real pool (the filtration's time slots).
- [x] Confirm `set_output` on and off on a real pool (the light).
- [ ] Confirm the `schedule` and `regulation` modes of `set_output`, and `set_water_setpoint`.
- [ ] History of pH, redox and of the outputs once a pool is out of wintering.
- [x] Time slots of the filtration and of the light.
- [ ] Alerts in clear; time slots of the auxiliaries and of a variable-speed pump.
- [ ] CI and release workflows.

## Credits

The API knowledge owes a lot to the reverse-engineering work of [MrWaloo/jeedom-klereo](https://github.com/MrWaloo/jeedom-klereo), [JonBasse/ha-klereo](https://github.com/JonBasse/ha-klereo) and [ldousset-klr/KlereoHACS](https://github.com/ldousset-klr/KlereoHACS). No code was taken from them.

Not affiliated with Klereo.

## License

MIT

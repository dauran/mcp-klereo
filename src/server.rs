//! MCP tools. Outputs are compact JSON shaped for an LLM: readable key names, numbers not
//! numeric strings, no internal ids, address or credentials.

use std::sync::Arc;

use rmcp::{
    ServerHandler,
    handler::server::{router::tool::ToolRouter, wrapper::Parameters},
    model::{Implementation, ServerCapabilities, ServerConfig},
    tool, tool_handler, tool_router,
};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::client::Client;
use crate::control::{self, Outcome, OutputMode, Plan};
use crate::history::{self, Window};
use crate::pool::{self, Pool};
use crate::util::{Zone, now_unix};

type ToolResult = Result<String, String>;

const INSTRUCTIONS: &str = "The user's swimming pool as Klereo Connect shows it (Klereo \
pool automation box): get_status gives the current readings (water and air temperature, pH, \
redox or chlorine, filter pressure…), the set points, the pool's regulation mode and what \
each output (filtration, heating, light, dosing pumps, auxiliaries) is doing; get_history \
gives the readings over time. Klereo's servers refresh a pool's data about every 10 minutes \
(`data_age_min` says how old it is): calling again sooner returns the same values. History \
only goes back 7 days. pH and redox are only meaningful while the filtration runs; in \
wintering mode the water treatment is stopped. Temperatures are in °C, times are local. \
Control tools (set_output, set_schedule, set_water_setpoint), when the user enabled them, \
act on real \
pool equipment: they default to dry_run=true, so show the user what would change and ask \
before calling again with dry_run=false. If \
a tool reports an authentication error, tell the user to run `mcp-klereo --login` in a \
terminal, then retry.";

/// The language Klereo Connect is asked to answer in (what the web app sends).
const LANG: &str = "fr";

#[derive(Clone)]
pub struct KlereoServer {
    client: Arc<Client>,
    tool_router: ToolRouter<Self>,
}

impl KlereoServer {
    pub fn new(client: Client) -> Self {
        let mut tool_router = Self::tools();
        if client.config().allow_write {
            tool_router.merge(Self::write_tools());
        }
        Self {
            client: Arc::new(client),
            tool_router,
        }
    }
}

fn yes() -> bool {
    true
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SetOutputParams {
    /// Name of the pool. Optional when the account has only one.
    #[serde(default)]
    pub pool: Option<String>,
    /// The output, as get_status names it: `light`, `filtration`, `heating`, `aux1`…
    pub output: String,
    /// off / on: forced until changed again. schedule: the time slots set in Klereo
    /// Connect. regulation: left to the box (filtration and heating only).
    pub mode: OutputMode,
    /// When true (default), check the change and return what it would do without sending
    /// anything.
    #[serde(default = "yes")]
    pub dry_run: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SetScheduleParams {
    /// Name of the pool. Optional when the account has only one.
    #[serde(default)]
    pub pool: Option<String>,
    /// `filtration` or `light`.
    pub output: String,
    /// The whole daily schedule, as get_status shows it: time slots "HH:MM-HH:MM" on
    /// quarters of an hour, e.g. ["01:00-02:00", "09:00-12:00"]. It replaces every slot
    /// the output has: to add one, send the current ones with it.
    pub slots: Vec<String>,
    /// When true (default), check the change and return what it would do without sending
    /// anything.
    #[serde(default = "yes")]
    pub dry_run: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SetWaterSetpointParams {
    /// Name of the pool. Optional when the account has only one.
    #[serde(default)]
    pub pool: Option<String>,
    /// New water temperature target in °C, within the `limits` get_status reports, in
    /// steps of 0.5.
    pub target_c: f64,
    /// When true (default), check the change and return what it would do without sending
    /// anything.
    #[serde(default = "yes")]
    pub dry_run: bool,
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct StatusParams {
    /// Name of one pool, as the user named it in Klereo Connect (case-insensitive).
    /// Default: every pool of the account.
    #[serde(default)]
    pub pool: Option<String>,
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HistoryParams {
    /// Name of the pool. Optional when the account has only one.
    #[serde(default)]
    pub pool: Option<String>,
    /// Readings to return, by their key in get_status (`water_c`, `air_c`, `ph`,
    /// `redox_mv`…), or `water_setpoint_c`. Default: every reading the pool reports.
    #[serde(default)]
    pub series: Option<Vec<String>>,
    /// Number of hours back from now, 1 to 168. Default: 24. Not with `from`/`to`.
    #[serde(default)]
    pub hours: Option<u32>,
    /// First local day: "YYYY-MM-DD", "today" or "yesterday". At most 7 days back.
    #[serde(default)]
    pub from: Option<String>,
    /// Last local day, inclusive, same formats. Default: until now.
    #[serde(default)]
    pub to: Option<String>,
    /// Size of a row in minutes, 10 to 1440. Default: 30 up to a day, 60 up to three
    /// days, 180 beyond. At most 400 rows per call.
    #[serde(default)]
    pub step_minutes: Option<u32>,
    /// When true, keep the readings taken while the filtration was stopped. Default:
    /// false, because the water probes then read the plumbing, not the pool.
    #[serde(default)]
    pub raw: bool,
}

#[tool_router(router = tools, vis = "pub")]
impl KlereoServer {
    /// Current state of the pool(s). `readings`: what the probes measure (`water_c`,
    /// `air_c`, `ph`, `redox_mv`, `chlorine_mg_l`, `filter_pressure_mbar`…), as the
    /// regulation uses them, with `readings_age_min`. `setpoints`: the targets of the
    /// regulation; `limits`: the range a water set point may take. `mode` is the pool's
    /// regulation mode (off, eco, normal, swimming, wintering, monitoring, installation),
    /// `treatment`, `ph_correction` and `heater` say how the pool is equipped,
    /// `frost_protection` whether the filtration starts by itself when it freezes.
    /// `outputs` lists what the box drives: `on` now or not, `mode` (off / on when set by
    /// hand, schedule, timer, regulation…), `ran_today_h` and, for the filtration and the
    /// light, `schedule`: their daily time slots, which act while the mode is schedule. `alerts` counts the alerts
    /// Klereo raises on the pool. `data_age_min` is the age of all this on Klereo's
    /// servers, `box_last_seen_min` when the box last reached them.
    #[tool(annotations(title = "Pool status", read_only_hint = true, open_world_hint = true))]
    async fn get_status(&self, Parameters(p): Parameters<StatusParams>) -> ToolResult {
        status(&self.client, p.pool.as_deref()).await
    }

    /// Readings of a pool over time, as rows of `step_minutes`: `columns` names them
    /// (`time` then one per series, keys as in get_status), each cell is the mean of the
    /// measurements in the row (about three an hour), null when there is none; rows
    /// without any measurement are left out. `water_setpoint_c` is the value the set
    /// point held. `summary` gives min, max and average per series over the window,
    /// `no_data` the series the server has nothing for. Choose the window with `hours`
    /// (back from now) or with `from`/`to` (local days). Klereo keeps 7 days: older data
    /// cannot be read. The probes of the water circuit (temperature, pH, redox, chlorine,
    /// pressure) sit in the plumbing and only read the pool while the filtration runs:
    /// the series listed in `while_filtering_only` hold those readings alone, so they are
    /// empty for the hours the pump was stopped. `raw: true` returns every reading
    /// instead, plumbing included.
    #[tool(annotations(title = "Pool history", read_only_hint = true, open_world_hint = true))]
    async fn get_history(&self, Parameters(p): Parameters<HistoryParams>) -> ToolResult {
        history(&self.client, &p).await
    }
}

// ---------------------------------------------------------------------------
// Control tools (registered only with KLEREO_ALLOW_WRITE=1)
// ---------------------------------------------------------------------------

#[tool_router(router = write_tools, vis = "pub")]
impl KlereoServer {
    /// Change what drives one output of the pool: `off` or `on` (forced until changed
    /// again), `schedule` (the time slots set in Klereo Connect) or `regulation` (left to
    /// the box: filtration time from the water temperature, heating from the water set
    /// point). Light and auxiliaries take off, on, schedule; filtration takes all four;
    /// heating takes off and regulation. The outputs that dose chemicals (pH corrector,
    /// disinfectant, flocculant) cannot be driven from here. Nothing is sent for a mode
    /// that is already set. dry_run defaults to true: it returns `would_change` and
    /// `current` without touching the pool. With dry_run=false the command is sent,
    /// followed until the box has executed it (`command`: done, pending or the failure),
    /// and the pool is read again: `applied`, `before`, `after`. `notes` flag what the
    /// user should know (a forced mode stays until changed back, stopping the filtration
    /// stops treatment and heating…). This acts on real equipment: get the user's
    /// agreement on the dry run first.
    #[tool(annotations(
        title = "Set a pool output",
        read_only_hint = false,
        destructive_hint = true,
        idempotent_hint = true,
        open_world_hint = true
    ))]
    async fn set_output(&self, Parameters(p): Parameters<SetOutputParams>) -> ToolResult {
        set_output(&self.client, &p).await
    }

    /// Replace the daily time slots of the filtration or of the light: the same slots
    /// every day, on quarters of an hour. `slots` is the whole schedule (get_status shows
    /// the current one as `schedule`): to add or remove a slot, send the full list as it
    /// should be. The slots only act while the output's mode is `schedule` (set_output).
    /// Not for a variable-speed pump. dry_run defaults to true and returns `would_change`
    /// (`from` and `to`) and `current` without touching the pool; with dry_run=false the
    /// command is sent, followed until the box has executed it, and read back
    /// (`command`, `applied`, `before`, `after`). The filtration's run time decides how
    /// well the water is treated: get the user's agreement on the dry run first.
    #[tool(annotations(
        title = "Set an output's time slots",
        read_only_hint = false,
        destructive_hint = true,
        idempotent_hint = true,
        open_world_hint = true
    ))]
    async fn set_schedule(&self, Parameters(p): Parameters<SetScheduleParams>) -> ToolResult {
        set_schedule(&self.client, &p).await
    }

    /// Change the water temperature the heating aims at, in °C. Only for a pool whose
    /// heater takes a set point; the value must be within the `limits` of get_status, in
    /// steps of 0.5. It only acts while the heating output is on regulation. dry_run
    /// defaults to true and returns `would_change` and `current` without touching the
    /// pool; with dry_run=false the command is sent, followed until the box has executed
    /// it, and read back (`command`, `applied`, `before`, `after`). This acts on real
    /// equipment and heating a pool costs energy: get the user's agreement on the dry
    /// run first.
    #[tool(annotations(
        title = "Set the water set point",
        read_only_hint = false,
        destructive_hint = true,
        idempotent_hint = true,
        open_world_hint = true
    ))]
    async fn set_water_setpoint(
        &self,
        Parameters(p): Parameters<SetWaterSetpointParams>,
    ) -> ToolResult {
        set_water_setpoint(&self.client, &p).await
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for KlereoServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("mcp-klereo", env!("CARGO_PKG_VERSION")))
            .with_instructions(INSTRUCTIONS)
    }
}

/// `--tool`: run a tool by name with its arguments as a JSON object, as an MCP client
/// would.
pub async fn run(client: &Client, name: &str, arguments: &str) -> ToolResult {
    fn parse<T: serde::de::DeserializeOwned>(arguments: &str) -> Result<T, String> {
        serde_json::from_str(arguments).map_err(|e| format!("arguments: {e}"))
    }
    match name {
        "get_status" => {
            let p: StatusParams = parse(arguments)?;
            status(client, p.pool.as_deref()).await
        }
        "get_history" => history(client, &parse(arguments)?).await,
        "set_output" => set_output(client, &parse(arguments)?).await,
        "set_schedule" => set_schedule(client, &parse(arguments)?).await,
        "set_water_setpoint" => set_water_setpoint(client, &parse(arguments)?).await,
        other => Err(format!(
            "unknown tool '{other}' (get_status, get_history, set_output, set_schedule, \
             set_water_setpoint)"
        )),
    }
}

/// The account's pools.
pub async fn index(client: &Client) -> Result<Value, String> {
    client
        .post("GetIndex", &[])
        .await
        .map_err(|e| e.to_string())
}

/// One pool in full; the answer is checked to hold exactly one.
async fn details(client: &Client, pool: &Pool<'_>) -> Result<Value, String> {
    let id = pool.id().ok_or("this pool has no id in GetIndex")?;
    let response = client
        .post("GetPoolDetails", &[("poolID", &id), ("lang", LANG)])
        .await
        .map_err(|e| e.to_string())?;
    pool::details(&response)?;
    Ok(response)
}

/// `get_status`, also what `--login` and `--check` print.
pub async fn status(client: &Client, name: Option<&str>) -> ToolResult {
    let index = index(client).await?;
    let pools = pool::pools(&index);
    let chosen: Vec<&Pool<'_>> = match name.map(str::trim).filter(|n| !n.is_empty()) {
        Some(name) => vec![pool::pick(&pools, Some(name))?],
        None if pools.is_empty() => return Err("this account has no pool".to_owned()),
        None => pools.iter().collect(),
    };
    let mut out = Vec::with_capacity(chosen.len());
    for pool in chosen {
        let response = details(client, pool).await?;
        out.push(pool::shape(pool.0, pool::details(&response)?));
    }
    Ok(json!({ "pools": out }).to_string())
}

/// `get_history`.
pub async fn history(client: &Client, p: &HistoryParams) -> ToolResult {
    let zone = Zone::Local;
    let window = Window::resolve(
        p.from.as_deref(),
        p.to.as_deref(),
        p.hours,
        p.step_minutes,
        now_unix(),
        zone,
    )?;
    let index = index(client).await?;
    let pools = pool::pools(&index);
    let pool = pool::pick(&pools, p.pool.as_deref())?;
    let response = details(client, pool).await?;
    let details = pool::details(&response)?;
    let probes = pool::probes(details);
    let has_setpoint = pool::water_setpoint_range(pool.0, details).is_some();
    let series = history::select(&probes, p.series.as_deref(), has_setpoint, p.raw)?;

    let id = pool.id().ok_or("this pool has no id in GetIndex")?;
    let (from, to) = (window.from.to_string(), window.to.to_string());
    let mut data = vec![Vec::new(); series.len()];
    for fields in history::requests(&series) {
        let mut form: Vec<(&str, &str)> = vec![("poolID", &id), ("from", &from), ("to", &to)];
        form.extend(fields.iter().map(|(k, v)| (k.as_str(), v.as_str())));
        let answer = client
            .post("GetHisto", &form)
            .await
            .map_err(|e| e.to_string())?;
        for (s, points) in series.iter().zip(&mut data) {
            if points.is_empty() {
                *points = history::points(&answer, s);
            }
        }
    }
    Ok(history::shape(pool.name(), &window, zone, &series, &data).to_string())
}

/// `set_output`.
pub async fn set_output(client: &Client, p: &SetOutputParams) -> ToolResult {
    apply(client, p.pool.as_deref(), p.dry_run, |entry, details| {
        control::output(entry, details, &p.output, p.mode)
    })
    .await
}

/// `set_schedule`.
pub async fn set_schedule(client: &Client, p: &SetScheduleParams) -> ToolResult {
    apply(client, p.pool.as_deref(), p.dry_run, |entry, details| {
        control::schedule(entry, details, &p.output, &p.slots)
    })
    .await
}

/// `set_water_setpoint`.
pub async fn set_water_setpoint(client: &Client, p: &SetWaterSetpointParams) -> ToolResult {
    apply(client, p.pool.as_deref(), p.dry_run, |entry, details| {
        control::water_setpoint(entry, details, p.target_c)
    })
    .await
}

const WRITES_DISABLED: &str = "control is disabled: set KLEREO_ALLOW_WRITE=1 (or enable it in \
                               the extension's settings) to let this server change what the \
                               pool equipment does";
const NOT_SHOWN_YET: &str = "the box executed the command but Klereo Connect does not show the \
                             change yet: check get_status in a few minutes";
const STILL_PENDING: &str = "the command is queued for the box and had not been executed when \
                             the wait ended: check get_status in a few minutes, do not send it \
                             again";

/// `WaitCommand` holds the request until the box has answered: the web app gives it 30 s.
const WAIT_COMMAND_SECS: u64 = 40;
/// How long to wait before each read-back of the pool after a command (two at most).
#[cfg(not(test))]
const READ_BACK_SECS: [u64; 2] = [1, 5];
#[cfg(test)]
const READ_BACK_SECS: [u64; 2] = [0, 0];

/// Plan a change on one pool, then either describe it (`dry_run`) or send it, follow the
/// command and read the pool back.
async fn apply(
    client: &Client,
    name: Option<&str>,
    dry_run: bool,
    plan: impl Fn(&Value, &Value) -> Result<Plan, String>,
) -> ToolResult {
    if !client.config().allow_write {
        return Err(WRITES_DISABLED.to_owned());
    }
    let index = index(client).await?;
    let pools = pool::pools(&index);
    let pool = pool::pick(&pools, name)?;
    let response = details(client, pool).await?;
    let before_details = pool::details(&response)?;
    let plan = plan(pool.0, before_details)?;
    let before = control::snapshot(pool.0, before_details);

    let mut out = Map::new();
    out.insert("dry_run".into(), dry_run.into());
    out.insert("pool".into(), pool.name().into());
    let mut notes = plan.notes.clone();
    let Some((endpoint, fields)) = plan.request().filter(|_| !dry_run) else {
        if !plan.is_noop() {
            out.insert("would_change".into(), plan.changes.clone());
        }
        out.insert("current".into(), before);
        out.insert("notes".into(), notes.into());
        return Ok(Value::Object(out).to_string());
    };

    let id = pool.id().ok_or("this pool has no id in GetIndex")?;
    let mut form: Vec<(&str, &str)> = vec![("poolID", &id)];
    form.extend(fields.iter().map(|(k, v)| (*k, v.as_str())));
    let queued = client
        .post(endpoint, &form)
        .await
        .map_err(|e| e.to_string())?;
    let command = control::command_id(&queued).ok_or_else(|| {
        format!("{endpoint}: Klereo Connect accepted the request but gave no command id")
    })?;

    // From here on the command exists: whatever happens next, it is never sent again.
    let outcome = match client
        .post_within(
            "WaitCommand",
            &[("cmdID", &command.to_string())],
            WAIT_COMMAND_SECS,
        )
        .await
    {
        Ok(answer) => control::outcome(&answer, command).unwrap_or(Outcome::Pending),
        Err(e) => {
            notes.push(format!("could not follow the command: {e}"));
            Outcome::Pending
        }
    };
    out.insert("changed".into(), plan.changes.clone());
    if let Outcome::Failed(why) = outcome {
        out.insert("command".into(), format!("failed: {why}").into());
        out.insert("applied".into(), false.into());
        out.insert("before".into(), before);
        out.insert("notes".into(), notes.into());
        return Ok(Value::Object(out).to_string());
    }
    out.insert(
        "command".into(),
        if outcome == Outcome::Done {
            "done"
        } else {
            "pending"
        }
        .into(),
    );

    let (mut applied, mut after) = (false, Value::Null);
    for wait in READ_BACK_SECS {
        tokio::time::sleep(std::time::Duration::from_secs(wait)).await;
        match details(client, pool).await {
            Ok(response) => {
                if let Ok(now) = pool::details(&response) {
                    applied = plan.applied(now);
                    after = control::snapshot(pool.0, now);
                }
            }
            Err(e) => after = json!({ "read_back_error": e }),
        }
        if applied {
            break;
        }
    }
    if !applied {
        notes.push(
            if outcome == Outcome::Done {
                NOT_SHOWN_YET
            } else {
                STILL_PENDING
            }
            .to_owned(),
        );
    }
    out.insert("applied".into(), applied.into());
    out.insert("before".into(), before);
    out.insert("after".into(), after);
    out.insert("notes".into(), notes.into());
    Ok(Value::Object(out).to_string())
}

#[cfg(test)]
pub mod testing {
    //! A stand-in for the API, shared by the tests of the tools.

    use std::sync::{Arc, Mutex};

    use serde_json::Value;

    use crate::client::{Client, testing::signed_in};
    use crate::mock::{self, Request, Response};
    use crate::pool::fixtures;

    pub struct Api {
        pub index: Value,
        pub details: Value,
        /// What `GetHisto` answers.
        pub histo: Value,
        /// Every request, as `(endpoint, form body)`.
        pub requests: Vec<(String, String)>,
        /// Handles the endpoints the fixtures do not cover (the writes).
        pub extra: Option<Extra>,
    }

    pub type Extra = Box<dyn FnMut(&mut Api, &Request) -> Option<Response> + Send>;

    impl Api {
        pub fn sent(&self, endpoint: &str) -> Vec<&str> {
            self.requests
                .iter()
                .filter(|(e, _)| e == endpoint)
                .map(|(_, body)| body.as_str())
                .collect()
        }
    }

    pub fn ok(response: &Value) -> Response {
        Response::json(
            200,
            &serde_json::json!({"status": "ok", "response": response}).to_string(),
        )
    }

    fn handle(api: &mut Api, req: Request) -> Response {
        assert_eq!(req.header("authorization"), Some("Bearer test-token"));
        assert_eq!(req.method, "POST");
        let endpoint = req
            .path
            .strip_prefix("/php/")
            .and_then(|p| p.strip_suffix(".php"))
            .expect("an endpoint under /php/")
            .to_owned();
        api.requests.push((endpoint.clone(), req.body.clone()));
        match endpoint.as_str() {
            "GetIndex" => ok(&api.index),
            "GetPoolDetails" => {
                assert_eq!(req.form("poolID").as_deref(), Some(fixtures::POOL_ID));
                assert_eq!(req.form("lang").as_deref(), Some("fr"));
                ok(&api.details)
            }
            "GetHisto" => {
                assert_eq!(req.form("poolID").as_deref(), Some(fixtures::POOL_ID));
                ok(&api.histo)
            }
            other => {
                let mut extra = api.extra.take();
                let answer = extra.as_mut().and_then(|f| f(api, &req));
                api.extra = extra;
                answer.unwrap_or_else(|| panic!("unexpected request to {other}"))
            }
        }
    }

    pub async fn fixture(
        allow_write: bool,
        tweak: impl FnOnce(&mut Api),
    ) -> (Arc<Mutex<Api>>, Client) {
        let mut api = Api {
            index: fixtures::index(),
            details: fixtures::details(),
            histo: Value::Null,
            requests: Vec::new(),
            extra: None,
        };
        tweak(&mut api);
        let api = Arc::new(Mutex::new(api));
        let shared = api.clone();
        let base = mock::serve(move |req| handle(&mut shared.lock().unwrap(), req)).await;
        (api, signed_in(&base, allow_write).await)
    }
}

#[cfg(test)]
mod tests {
    use super::testing::fixture;
    use super::*;
    use crate::util::query_param;

    #[tokio::test]
    async fn status_lists_every_pool_without_ids() {
        let (api, client) = fixture(false, |_| {}).await;
        let out: Value = serde_json::from_str(&status(&client, None).await.unwrap()).unwrap();
        assert_eq!(out["pools"].as_array().unwrap().len(), 1);
        assert_eq!(out["pools"][0]["name"], "Pool");
        assert_eq!(out["pools"][0]["readings"]["water_c"], 24.3);
        assert!(!out.to_string().contains("4242"));
        let api = api.lock().unwrap();
        assert_eq!(api.requests.len(), 2);
        assert_eq!(api.sent("GetIndex"), [""]);
    }

    #[tokio::test]
    async fn status_of_an_unknown_pool_asks_nothing_more() {
        let (api, client) = fixture(false, |_| {}).await;
        let err = status(&client, Some("Spa")).await.unwrap_err();
        assert!(err.contains("no pool named 'Spa'"), "{err}");
        assert_eq!(api.lock().unwrap().requests.len(), 1);
        let (_, client) = fixture(false, |api| api.index = json!([])).await;
        assert!(status(&client, None).await.unwrap_err().contains("no pool"));
    }

    #[tokio::test]
    async fn history_asks_for_the_series_and_shapes_the_points() {
        let now = now_unix();
        let (api, client) = fixture(false, |api| {
            api.histo = json!({
                "_P16": [{"D": now - 3000, "K": 1, "V": 24.5}, {"D": now - 900, "K": 1, "V": 24.75},
                         {"D": now - 300, "K": 0, "V": 19.0}],
                "_P17": null,
                "ConsigneEau": [{"D": now - 5 * 3600, "V": 27}]
            });
        })
        .await;
        let p: HistoryParams = serde_json::from_str(
            r#"{"series": ["water_c", "ph", "water_setpoint_c"], "hours": 2, "step_minutes": 120}"#,
        )
        .unwrap();
        let out: Value = serde_json::from_str(&history(&client, &p).await.unwrap()).unwrap();
        assert_eq!(
            out["columns"],
            json!(["time", "water_c", "water_setpoint_c"])
        );
        assert_eq!(out["no_data"], json!(["ph"]));
        assert_eq!(out["summary"]["water_c"]["points"], 2);
        assert_eq!(out["while_filtering_only"], json!(["water_c"]));
        assert_eq!(out["summary"]["water_c"]["max"], 24.8);
        assert!(!out["rows"].as_array().unwrap().is_empty());

        let api = api.lock().unwrap();
        let sent = api.sent("GetHisto");
        assert_eq!(sent.len(), 1, "three series fit one request");
        let field = |key: &str| query_param(sent[0], key);
        assert_eq!(field("probeID1").as_deref(), Some("16"));
        assert_eq!(field("probeID2").as_deref(), Some("17"));
        assert_eq!(field("paramName1").as_deref(), Some("ConsigneEau"));
        let (from, to): (i64, i64) = (
            field("from").unwrap().parse().unwrap(),
            field("to").unwrap().parse().unwrap(),
        );
        assert!((to - now).abs() <= 5 && (7200..=4 * 3600).contains(&(to - from)));
    }

    #[tokio::test]
    async fn a_bad_history_request_reaches_nobody() {
        let (api, client) = fixture(false, |_| {}).await;
        let p: HistoryParams = serde_json::from_str(r#"{"hours": 500}"#).unwrap();
        assert!(history(&client, &p).await.is_err());
        assert!(api.lock().unwrap().requests.is_empty());
        // An unknown series is caught before GetHisto.
        let p: HistoryParams = serde_json::from_str(r#"{"series": ["salt"]}"#).unwrap();
        assert!(
            history(&client, &p)
                .await
                .unwrap_err()
                .contains("no series")
        );
        assert!(api.lock().unwrap().sent("GetHisto").is_empty());
    }

    /// The write endpoints: `SetOut` and `SetParam` change the fixture and queue command
    /// 77, `WaitCommand` answers with `status`.
    fn writes(status: i64, apply: bool) -> testing::Extra {
        Box::new(move |api, req| {
            let field = |key: &str| req.form(key);
            match req.path.as_str() {
                "/php/SetOut.php" => {
                    assert_eq!(field("poolID").as_deref(), Some("4242"));
                    assert_eq!(field("comMode").as_deref(), Some("1"));
                    if apply {
                        let index: i64 = field("outIdx").unwrap().parse().unwrap();
                        let mode: i64 = field("newMode").unwrap().parse().unwrap();
                        let state: i64 = field("newState").unwrap().parse().unwrap();
                        for out in api.details[0]["outs"].as_array_mut().unwrap() {
                            if out["index"] == index {
                                out["mode"] = mode.into();
                                out["status"] = i64::from(state == 1).into();
                            }
                        }
                    }
                    Some(testing::ok(&json!([{"cmdID": 77}])))
                }
                "/php/SetParam.php" => {
                    assert_eq!(field("paramID").as_deref(), Some("ConsigneEau"));
                    if apply {
                        let value: f64 = field("newValue").unwrap().parse().unwrap();
                        api.details[0]["params"]["ConsigneEau"] = value.into();
                    }
                    Some(testing::ok(&json!([{"cmdID": 77}])))
                }
                "/php/SetPlages.php" => {
                    assert_eq!(field("comMode").as_deref(), Some("1"));
                    if apply {
                        let plan: i64 = field("planIdx").unwrap().parse().unwrap();
                        let hex = field("slots").unwrap();
                        let bytes: Vec<u8> = (0..hex.len())
                            .step_by(2)
                            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
                            .collect();
                        assert_eq!(bytes.len(), 12);
                        use base64::Engine;
                        let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
                        for entry in api.details[0]["plans"].as_array_mut().unwrap() {
                            if entry["index"] == plan {
                                entry["plan64"] = encoded.clone().into();
                            }
                        }
                    }
                    Some(testing::ok(&json!([{"cmdID": 77}])))
                }
                "/php/WaitCommand.php" => {
                    assert_eq!(field("cmdID").as_deref(), Some("77"));
                    Some(testing::ok(&json!({"cmdID": 77, "status": status})))
                }
                _ => None,
            }
        })
    }

    async fn set(client: &Client, arguments: &str) -> Value {
        let p: SetOutputParams = serde_json::from_str(arguments).unwrap();
        serde_json::from_str(&set_output(client, &p).await.unwrap()).unwrap()
    }

    #[tokio::test]
    async fn a_dry_run_sends_nothing() {
        let (api, client) = fixture(true, |_| {}).await;
        // dry_run is the default.
        let out = set(&client, r#"{"output": "light", "mode": "on"}"#).await;
        assert_eq!(
            out,
            json!({
                "dry_run": true, "pool": "Pool",
                "would_change": {"output": "light", "mode": {"from": "off", "to": "on"}},
                "current": {
                    "outputs": {"light": "off", "filtration": "regulation",
                                "heating": "regulation", "aux1": "schedule"},
                    "schedules": {"light": ["20:00-22:00"], "filtration": ["09:00-12:00"]},
                    "water_setpoint_c": 27.0
                },
                "notes": ["'light' stays on until it is changed again: nothing switches it off by itself"]
            })
        );
        let api = api.lock().unwrap();
        assert_eq!(api.requests.len(), 2, "GetIndex and GetPoolDetails only");
        assert!(!out.to_string().contains("4242"));
    }

    #[tokio::test]
    async fn a_change_is_sent_once_followed_and_read_back() {
        let (api, client) = fixture(true, |api| api.extra = Some(writes(9, true))).await;
        let out = set(
            &client,
            r#"{"output": "light", "mode": "on", "dry_run": false}"#,
        )
        .await;
        assert_eq!(
            (&out["command"], &out["applied"]),
            (&json!("done"), &json!(true))
        );
        assert_eq!(
            out["changed"],
            json!({"output": "light", "mode": {"from": "off", "to": "on"}})
        );
        assert_eq!(out["before"]["outputs"]["light"], "off");
        assert_eq!(out["after"]["outputs"]["light"], "on");
        let api = api.lock().unwrap();
        assert_eq!(
            api.sent("SetOut"),
            ["poolID=4242&outIdx=0&newMode=0&newState=1&comMode=1"]
        );
        assert_eq!(api.sent("WaitCommand"), ["cmdID=77"]);
        assert_eq!(
            api.sent("GetPoolDetails").len(),
            2,
            "before, and one read-back"
        );
    }

    #[tokio::test]
    async fn what_is_already_set_is_not_sent() {
        let (api, client) = fixture(true, |_| {}).await;
        let out = set(
            &client,
            r#"{"output": "filtration", "mode": "regulation", "dry_run": false}"#,
        )
        .await;
        assert_eq!(out["notes"], json!([control::ALREADY_SET]));
        assert!(out.get("applied").is_none() && out.get("would_change").is_none());
        assert!(api.lock().unwrap().sent("SetOut").is_empty());
    }

    #[tokio::test]
    async fn a_refused_plan_never_leaves() {
        let (api, client) = fixture(true, |_| {}).await;
        for arguments in [
            r#"{"output": "disinfectant", "mode": "off", "dry_run": false}"#,
            r#"{"output": "heating", "mode": "on", "dry_run": false}"#,
            r#"{"output": "jacuzzi", "mode": "on", "dry_run": false}"#,
        ] {
            let p: SetOutputParams = serde_json::from_str(arguments).unwrap();
            set_output(&client, &p).await.unwrap_err();
        }
        let p: SetWaterSetpointParams =
            serde_json::from_str(r#"{"target_c": 45, "dry_run": false}"#).unwrap();
        let err = set_water_setpoint(&client, &p).await.unwrap_err();
        assert!(err.contains("0 to 40"), "{err}");
        let api = api.lock().unwrap();
        assert!(api.sent("SetOut").is_empty() && api.sent("SetParam").is_empty());
    }

    #[tokio::test]
    async fn the_water_setpoint_goes_through_set_param() {
        let (api, client) = fixture(true, |api| api.extra = Some(writes(9, true))).await;
        let p: SetWaterSetpointParams =
            serde_json::from_str(r#"{"target_c": 28.5, "dry_run": false}"#).unwrap();
        let out: Value =
            serde_json::from_str(&set_water_setpoint(&client, &p).await.unwrap()).unwrap();
        assert_eq!(out["applied"], true);
        assert_eq!(
            out["changed"],
            json!({"water_setpoint_c": {"from": 27.0, "to": 28.5}})
        );
        assert_eq!(out["after"]["water_setpoint_c"], 28.5);
        assert_eq!(
            api.lock().unwrap().sent("SetParam"),
            ["poolID=4242&paramID=ConsigneEau&newValue=28.5&comMode=1"]
        );
    }

    #[tokio::test]
    async fn a_schedule_is_replaced_and_read_back() {
        let (api, client) = fixture(true, |api| api.extra = Some(writes(9, true))).await;
        let arguments = r#"{"output": "filtration", "slots": ["01:00-02:00", "09:00-12:00"]}"#;
        let p: SetScheduleParams = serde_json::from_str(arguments).unwrap();
        let out: Value = serde_json::from_str(&set_schedule(&client, &p).await.unwrap()).unwrap();
        assert_eq!(out["dry_run"], true);
        assert_eq!(
            out["would_change"]["schedule"],
            json!({"from": ["09:00-12:00"], "to": ["01:00-02:00", "09:00-12:00"]})
        );
        assert!(api.lock().unwrap().sent("SetPlages").is_empty());

        let p = SetScheduleParams {
            dry_run: false,
            ..p
        };
        let out: Value = serde_json::from_str(&set_schedule(&client, &p).await.unwrap()).unwrap();
        assert_eq!(
            (&out["command"], &out["applied"]),
            (&json!("done"), &json!(true))
        );
        assert_eq!(
            out["after"]["schedules"]["filtration"],
            json!(["01:00-02:00", "09:00-12:00"])
        );
        assert_eq!(out["after"]["schedules"]["light"], json!(["20:00-22:00"]));
        assert_eq!(
            api.lock().unwrap().sent("SetPlages"),
            ["poolID=4242&planIdx=1&slots=f0000000f0ff000000000000&comMode=1"]
        );
        // Sent again as it now is: nothing leaves.
        let out: Value = serde_json::from_str(&set_schedule(&client, &p).await.unwrap()).unwrap();
        assert_eq!(out["notes"], json!([control::ALREADY_SET]));
        assert_eq!(api.lock().unwrap().sent("SetPlages").len(), 1);
    }

    #[tokio::test]
    async fn a_failed_command_is_reported_and_not_retried() {
        let (api, client) = fixture(true, |api| api.extra = Some(writes(17, false))).await;
        let out = set(
            &client,
            r#"{"output": "light", "mode": "on", "dry_run": false}"#,
        )
        .await;
        assert_eq!(out["command"], "failed: the pool's box is not connected");
        assert_eq!(out["applied"], false);
        assert!(out.get("after").is_none());
        let api = api.lock().unwrap();
        assert_eq!(api.sent("SetOut").len(), 1);
        assert_eq!(api.sent("GetPoolDetails").len(), 1, "no read-back");
    }

    #[tokio::test]
    async fn a_command_still_queued_is_reported_as_pending() {
        let (api, client) = fixture(true, |api| api.extra = Some(writes(1, false))).await;
        let out = set(
            &client,
            r#"{"output": "light", "mode": "on", "dry_run": false}"#,
        )
        .await;
        assert_eq!(
            (&out["command"], &out["applied"]),
            (&json!("pending"), &json!(false))
        );
        assert_eq!(out["after"]["outputs"]["light"], "off");
        let notes = out["notes"].as_array().unwrap();
        assert!(notes.iter().any(|n| n == STILL_PENDING));
        assert_eq!(api.lock().unwrap().sent("SetOut").len(), 1);
    }

    #[tokio::test]
    async fn a_command_done_but_not_shown_says_so() {
        let (api, client) = fixture(true, |api| api.extra = Some(writes(9, false))).await;
        let out = set(
            &client,
            r#"{"output": "light", "mode": "on", "dry_run": false}"#,
        )
        .await;
        assert_eq!(
            (&out["command"], &out["applied"]),
            (&json!("done"), &json!(false))
        );
        assert!(
            out["notes"]
                .as_array()
                .unwrap()
                .iter()
                .any(|n| n == NOT_SHOWN_YET)
        );
        let api = api.lock().unwrap();
        assert_eq!(api.sent("SetOut").len(), 1);
        assert_eq!(
            api.sent("GetPoolDetails").len(),
            3,
            "before, and two read-backs"
        );
    }

    #[tokio::test]
    async fn a_write_the_server_refuses_is_an_error() {
        let refuse: testing::Extra = Box::new(|_, req| {
            (req.path == "/php/SetOut.php").then(|| {
                crate::mock::Response::json(
                    200,
                    r#"{"status":"error","detail":"Droits insuffisants"}"#,
                )
            })
        });
        let (api, client) = fixture(true, |api| api.extra = Some(refuse)).await;
        let p: SetOutputParams =
            serde_json::from_str(r#"{"output": "light", "mode": "on", "dry_run": false}"#).unwrap();
        let err = set_output(&client, &p).await.unwrap_err();
        assert!(
            err.contains("Droits insuffisants") && !err.contains("4242"),
            "{err}"
        );
        assert!(api.lock().unwrap().sent("WaitCommand").is_empty());
    }

    #[tokio::test]
    async fn control_is_off_unless_enabled() {
        let (api, client) = fixture(false, |_| {}).await;
        let p: SetOutputParams =
            serde_json::from_str(r#"{"output": "light", "mode": "on", "dry_run": false}"#).unwrap();
        let err = set_output(&client, &p).await.unwrap_err();
        assert!(err.contains("KLEREO_ALLOW_WRITE"), "{err}");
        assert!(api.lock().unwrap().requests.is_empty());
        // And the tools are not even listed.
        let names = |server: &KlereoServer| -> Vec<String> {
            let mut names: Vec<String> = server
                .tool_router
                .list_all()
                .into_iter()
                .map(|t| t.name.to_string())
                .collect();
            names.sort();
            names
        };
        assert_eq!(
            names(&KlereoServer::new(client)),
            ["get_history", "get_status"]
        );
        let (_, client) = fixture(true, |_| {}).await;
        assert_eq!(
            names(&KlereoServer::new(client)),
            [
                "get_history",
                "get_status",
                "set_output",
                "set_schedule",
                "set_water_setpoint"
            ]
        );
    }

    #[test]
    fn tool_arguments_are_checked() {
        let p: SetOutputParams =
            serde_json::from_str(r#"{"output": "light", "mode": "schedule"}"#).unwrap();
        assert!(p.dry_run && p.mode == OutputMode::Schedule);
        // A misspelt argument or an unknown mode is an error, not a silent default.
        assert!(
            serde_json::from_str::<SetOutputParams>(r#"{"output": "light", "mode": "auto"}"#)
                .is_err()
        );
        assert!(
            serde_json::from_str::<SetOutputParams>(
                r#"{"output": "light", "mode": "on", "dryrun": false}"#
            )
            .is_err()
        );
        assert!(serde_json::from_str::<SetWaterSetpointParams>(r#"{"target": 28}"#).is_err());
        assert!(serde_json::from_str::<HistoryParams>(r#"{"step": 5}"#).is_err());
    }

    #[tokio::test]
    async fn tools_run_by_name() {
        let (_, client) = fixture(false, |_| {}).await;
        assert!(run(&client, "get_status", "{}").await.is_ok());
        assert!(
            run(&client, "get_status", r#"{"poool": "x"}"#)
                .await
                .is_err()
        );
        let err = run(&client, "nope", "{}").await.unwrap_err();
        assert!(err.contains("get_status"), "{err}");
    }
}

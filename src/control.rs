//! Changes to what the pool equipment does: one output's mode, the water set point.
//!
//! Every change goes through a `Plan`: checked against the pool as `GetPoolDetails`
//! describes it, reduced to nothing when the value is already set, and sent with the
//! fields and values the web app sends for the same action, nothing more:
//!
//! - `SetOut.php`: `outIdx`, `newMode`, `newState`, `comMode=1`;
//! - `SetParam.php`: `paramID`, `newValue`, `comMode=1`;
//! - `SetPlages.php`: `planIdx`, `slots` (the plan's 12 bytes in hex), `comMode=1`.
//!
//! All three queue a command for the box and answer its `cmdID`; `WaitCommand.php` then says
//! how it ended.
//!
//! The outputs that dose chemicals into the water (pH corrector, disinfectant,
//! flocculant, hybrid disinfectant) are never written, whatever the account may do.

use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::pool::{
    self, ACCESS_USER, MODE_MANUAL, MODE_REGULATION, MODE_SCHEDULE, OUT_FILTRATION, OUT_HEATING,
    Output, Pool, Slots,
};

/// What an output can be asked to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OutputMode {
    /// Forced off, until changed again.
    Off,
    /// Forced on, until changed again.
    On,
    /// Follows the time slots set in Klereo Connect.
    Schedule,
    /// Driven by the box's regulation (filtration time from the water temperature,
    /// heating from the water set point).
    Regulation,
}

impl OutputMode {
    fn name(self) -> &'static str {
        match self {
            OutputMode::Off => "off",
            OutputMode::On => "on",
            OutputMode::Schedule => "schedule",
            OutputMode::Regulation => "regulation",
        }
    }

    /// `(newMode, newState)` as the web app sends them for this choice on that output.
    fn wire(self, output: i64) -> (i64, i64) {
        match self {
            OutputMode::Off => (MODE_MANUAL, 0),
            OutputMode::On => (MODE_MANUAL, 1),
            OutputMode::Schedule => (MODE_SCHEDULE, 2),
            // The app keeps its radio value (15) for the filtration and sends 1 for
            // every other output.
            OutputMode::Regulation if output == OUT_FILTRATION => (MODE_REGULATION, 15),
            OutputMode::Regulation => (MODE_REGULATION, 1),
        }
    }

    /// Whether `output` is already set this way.
    fn is_set(self, output: &Output) -> bool {
        match self {
            OutputMode::Off => output.mode == MODE_MANUAL && !output.on,
            OutputMode::On => output.mode == MODE_MANUAL && output.on,
            OutputMode::Schedule => output.mode == MODE_SCHEDULE,
            OutputMode::Regulation => output.mode == MODE_REGULATION,
        }
    }
}

/// The modes the web app offers an end user for an output.
fn offered(output: i64) -> &'static [OutputMode] {
    use OutputMode::{Off, On, Regulation, Schedule};
    match output {
        OUT_FILTRATION => &[Off, On, Schedule, Regulation],
        OUT_HEATING => &[Off, Regulation],
        _ => &[Off, On, Schedule],
    }
}

/// What is to be sent.
#[derive(Debug, Clone, PartialEq)]
enum Change {
    Output { index: i64, mode: OutputMode },
    WaterSetpoint(f64),
    Schedule { plan: i64, slots: Slots },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    /// What changes, for the user: `{"output": "light", "mode": {"from": "off", "to": "on"}}`.
    pub changes: Value,
    /// What the user should know before agreeing.
    pub notes: Vec<String>,
    /// `None` when the value is already set.
    change: Option<Change>,
}

pub const ALREADY_SET: &str = "nothing to change: already set";

impl Plan {
    pub fn is_noop(&self) -> bool {
        self.change.is_none()
    }

    /// The endpoint and its fields, `poolID` aside.
    pub fn request(&self) -> Option<(&'static str, Vec<(&'static str, String)>)> {
        match self.change.as_ref()? {
            Change::Output { index, mode } => {
                let (new_mode, new_state) = mode.wire(*index);
                Some((
                    "SetOut",
                    vec![
                        ("outIdx", index.to_string()),
                        ("newMode", new_mode.to_string()),
                        ("newState", new_state.to_string()),
                        ("comMode", "1".to_owned()),
                    ],
                ))
            }
            Change::WaterSetpoint(target) => Some((
                "SetParam",
                vec![
                    ("paramID", "ConsigneEau".to_owned()),
                    ("newValue", target.to_string()),
                    ("comMode", "1".to_owned()),
                ],
            )),
            Change::Schedule { plan, slots } => Some((
                "SetPlages",
                vec![
                    ("planIdx", plan.to_string()),
                    ("slots", hex(slots)),
                    ("comMode", "1".to_owned()),
                ],
            )),
        }
    }

    /// Whether the pool, read again, shows the change.
    pub fn applied(&self, details: &Value) -> bool {
        match &self.change {
            None => true,
            Some(Change::Output { index, mode }) => pool::outputs(details)
                .iter()
                .find(|o| o.index == *index)
                .is_some_and(|o| mode.is_set(o)),
            Some(Change::WaterSetpoint(target)) => {
                pool::water_setpoint(details).is_some_and(|now| (now - target).abs() < 0.01)
            }
            Some(Change::Schedule { plan, slots }) => {
                pool::slots(details, *plan).is_some_and(|now| now == *slots)
            }
        }
    }
}

/// A plan as `SetPlages` takes it: its 12 bytes in lowercase hex, slot `i` being bit
/// `i % 8` of byte `i / 8`.
fn hex(slots: &Slots) -> String {
    slots
        .chunks(8)
        .map(|byte| {
            let value = byte
                .iter()
                .enumerate()
                .fold(0u8, |acc, (bit, on)| acc | (u8::from(*on) << bit));
            format!("{value:02x}")
        })
        .collect()
}

/// `"HH:MM-HH:MM"` on quarters of an hour, the end after the start and at most `24:00`:
/// the slots it covers.
fn parse_range(text: &str) -> Result<std::ops::Range<usize>, String> {
    let bad = || {
        format!("'{text}': expected \"HH:MM-HH:MM\" on quarters of an hour, e.g. \"01:00-02:30\"")
    };
    let slot = |time: &str| -> Option<usize> {
        let (hours, minutes) = time.trim().split_once(':')?;
        let (hours, minutes): (usize, usize) = (hours.parse().ok()?, minutes.parse().ok()?);
        (minutes % 15 == 0 && minutes < 60 && hours * 4 + minutes / 15 <= 96)
            .then_some(hours * 4 + minutes / 15)
    };
    let (from, to) = text.split_once('-').ok_or_else(bad)?;
    let (from, to) = (slot(from).ok_or_else(bad)?, slot(to).ok_or_else(bad)?);
    if to <= from {
        return Err(format!("'{text}': the end must be after the start"));
    }
    Ok(from..to)
}

/// Plan a new daily schedule for the output called `name`: `ranges` replaces every time
/// slot it has.
pub fn schedule(
    entry: &Value,
    details: &Value,
    name: &str,
    ranges: &[String],
) -> Result<Plan, String> {
    may_write(entry)?;
    let outputs = pool::outputs(details);
    let wanted = name.trim().to_ascii_lowercase();
    let output = outputs
        .iter()
        .find(|o| o.name == wanted)
        .ok_or_else(|| format!("no output '{}' on this pool", name.trim()))?;
    let plan = pool::plan_of(output.index).ok_or_else(|| {
        format!(
            "'{}': this server only sets the time slots of the light and of the filtration",
            output.name
        )
    })?;
    if output.index == OUT_FILTRATION && pool::variable_speed_pump(details) {
        return Err(
            "this pool has a variable-speed pump: its time slots carry a speed, which this \
             server does not write"
                .to_owned(),
        );
    }
    let current = pool::slots(details, plan)
        .ok_or_else(|| format!("'{}' has no time slots this server can read", output.name))?;

    let mut slots = [false; 96];
    for text in ranges {
        for slot in parse_range(text)? {
            slots[slot] = true;
        }
    }
    let mut notes = Vec::new();
    if slots == current {
        notes.push(ALREADY_SET.to_owned());
        return Ok(Plan {
            changes: Value::Null,
            notes,
            change: None,
        });
    }
    if output.mode != MODE_SCHEDULE {
        notes.push(format!(
            "'{}' is on {}, not on schedule: the time slots only act once it is (set_output)",
            output.name,
            output.mode_name()
        ));
    }
    if !slots.contains(&true) {
        notes.push(format!(
            "no time slot left: on schedule, '{}' would never run",
            output.name
        ));
    }
    if output.index == OUT_FILTRATION {
        let hours = slots.iter().filter(|s| **s).count() as f64 / 4.0;
        notes.push(format!(
            "with these slots the filtration runs {hours} h a day on schedule; water \
             treatment and heating only work while it runs"
        ));
    }
    Ok(Plan {
        changes: json!({
            "output": output.name,
            "schedule": {"from": pool::ranges(&current), "to": pool::ranges(&slots)}
        }),
        notes,
        change: Some(Change::Schedule { plan, slots }),
    })
}

fn may_write(entry: &Value) -> Result<(), String> {
    if Pool(entry).access() < ACCESS_USER {
        return Err("this account can only read this pool".to_owned());
    }
    if pool::int(entry, "suspended").unwrap_or(0) != 0 {
        return Err("this pool is suspended in Klereo Connect".to_owned());
    }
    Ok(())
}

fn wintering(entry: &Value) -> bool {
    entry
        .get("RegulModes")
        .and_then(|modes| pool::int(modes, "PoolMode"))
        == Some(4)
}

/// Plan a change of mode on the output called `name`.
pub fn output(
    entry: &Value,
    details: &Value,
    name: &str,
    mode: OutputMode,
) -> Result<Plan, String> {
    may_write(entry)?;
    let outputs = pool::outputs(details);
    let wanted = name.trim().to_ascii_lowercase();
    let output = outputs.iter().find(|o| o.name == wanted).ok_or_else(|| {
        let names: Vec<&str> = outputs
            .iter()
            .filter(|o| !pool::doses_chemicals(o.index))
            .map(|o| o.name)
            .collect();
        format!(
            "no output '{}' on this pool (it has {})",
            name.trim(),
            names.join(", ")
        )
    })?;
    if pool::doses_chemicals(output.index) {
        return Err(format!(
            "'{}' doses chemicals into the water: this server never drives it, use Klereo \
             Connect",
            output.name
        ));
    }
    let offered = offered(output.index);
    if !offered.contains(&mode) {
        let names: Vec<&str> = offered.iter().map(|m| m.name()).collect();
        return Err(format!(
            "'{}' cannot be set to {}: {}",
            output.name,
            mode.name(),
            names.join(", ")
        ));
    }

    let mut notes = Vec::new();
    if mode.is_set(output) {
        notes.push(ALREADY_SET.to_owned());
        return Ok(Plan {
            changes: Value::Null,
            notes,
            change: None,
        });
    }
    match (output.index, mode) {
        (OUT_FILTRATION, OutputMode::Off) => notes.push(
            "this stops the filtration until it is changed again: water treatment and heating \
             stop with it, and nothing circulates if it freezes"
                .to_owned(),
        ),
        (_, OutputMode::On) => notes.push(format!(
            "'{}' stays on until it is changed again: nothing switches it off by itself",
            output.name
        )),
        (_, OutputMode::Off) if output.mode != MODE_MANUAL => notes.push(format!(
            "'{}' leaves its {} mode: it stays off until it is changed again",
            output.name,
            output.mode_name()
        )),
        (OUT_HEATING, OutputMode::Regulation) if pool::water_setpoint(details).is_none() => {
            notes.push("heating has no water set point: set one with set_water_setpoint".to_owned())
        }
        _ => {}
    }
    if mode == OutputMode::Schedule {
        notes.push(
            "the output will follow the time slots set in Klereo Connect; this server does not \
             read or change them"
                .to_owned(),
        );
    }
    if wintering(entry) && output.index == OUT_FILTRATION {
        notes.push("the pool is in wintering mode".to_owned());
    }
    Ok(Plan {
        changes: json!({
            "output": output.name,
            "mode": {"from": output.mode_name(), "to": mode.name()}
        }),
        notes,
        change: Some(Change::Output {
            index: output.index,
            mode,
        }),
    })
}

/// Plan a new water set point, in °C.
pub fn water_setpoint(entry: &Value, details: &Value, target: f64) -> Result<Plan, String> {
    may_write(entry)?;
    let (min, max) = pool::water_setpoint_range(entry, details)
        .ok_or("this pool has no heater that takes a water set point")?;
    if !target.is_finite() || !(min..=max).contains(&target) {
        return Err(format!(
            "target_c {target}: this pool takes {min} to {max} °C"
        ));
    }
    if (target * 2.0).fract() != 0.0 {
        return Err(format!("target_c {target}: steps of 0.5 °C"));
    }
    let current = pool::water_setpoint(details);
    let mut notes = Vec::new();
    if current.is_some_and(|now| (now - target).abs() < 0.01) {
        notes.push(ALREADY_SET.to_owned());
        return Ok(Plan {
            changes: Value::Null,
            notes,
            change: None,
        });
    }
    let heating = pool::outputs(details)
        .into_iter()
        .find(|o| o.index == OUT_HEATING);
    match heating {
        Some(heating) if heating.mode != MODE_REGULATION => notes.push(format!(
            "heating is {}: the set point only acts once heating is on regulation \
             (set_output)",
            heating.mode_name()
        )),
        None => notes.push("this pool shows no heating output".to_owned()),
        _ => {}
    }
    if wintering(entry) {
        notes.push("the pool is in wintering mode".to_owned());
    }
    Ok(Plan {
        changes: json!({ "water_setpoint_c": {"from": current, "to": target} }),
        notes,
        change: Some(Change::WaterSetpoint(target)),
    })
}

/// What a write can change, before and after: the outputs this server may drive and the
/// water set point.
pub fn snapshot(entry: &Value, details: &Value) -> Value {
    let outputs: Map<String, Value> = pool::outputs(details)
        .iter()
        .filter(|o| !pool::doses_chemicals(o.index))
        .map(|o| (o.name.to_owned(), o.mode_name().into()))
        .collect();
    let schedules: Map<String, Value> = pool::outputs(details)
        .iter()
        .filter_map(|o| {
            Some((
                o.name.to_owned(),
                pool::ranges(&pool::schedule(details, o.index)?).into(),
            ))
        })
        .collect();
    let mut out = Map::new();
    out.insert("outputs".into(), outputs.into());
    if !schedules.is_empty() {
        out.insert("schedules".into(), schedules.into());
    }
    if pool::water_setpoint_range(entry, details).is_some() {
        out.insert(
            "water_setpoint_c".into(),
            pool::water_setpoint(details).map_or(Value::Null, Value::from),
        );
    }
    Value::Object(out)
}

/// How a queued command ended (`COMMAND_*` in the web app).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// The box executed it.
    Done,
    /// Still queued or on its way when the wait ended.
    Pending,
    /// It failed, and why.
    Failed(&'static str),
}

/// Read the status of command `id` in a `WaitCommand` answer: one object for the web
/// app, a list of recent commands for other clients.
pub fn outcome(response: &Value, id: i64) -> Option<Outcome> {
    let entry = match response {
        Value::Array(list) => list.iter().find(|c| pool::int(c, "cmdID") == Some(id))?,
        Value::Object(_) => response,
        _ => return None,
    };
    Some(match pool::int(entry, "status")? {
        9 => Outcome::Done,
        0 | 1 => Outcome::Pending,
        10 => Outcome::Failed("the box did not answer"),
        11 => Outcome::Failed("the box refused the parameters"),
        12 => Outcome::Failed("the box does not know this command"),
        13 => Outcome::Failed("this account is not allowed to do that"),
        15 => Outcome::Failed("the command timed out"),
        16 => Outcome::Failed("the command was aborted"),
        17 => Outcome::Failed("the pool's box is not connected"),
        18 => Outcome::Failed("Klereo Connect's command service is unavailable"),
        19 => Outcome::Failed("the box needs a firmware update first"),
        _ => Outcome::Failed("Klereo Connect reports an unknown command status"),
    })
}

/// The `cmdID` a `SetOut` / `SetParam` answer carries.
pub fn command_id(response: &Value) -> Option<i64> {
    match response {
        Value::Array(list) => list.first().and_then(|c| pool::int(c, "cmdID")),
        Value::Object(_) => pool::int(response, "cmdID"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pool::fixtures;

    fn pool() -> (Value, Value) {
        (fixtures::index()[0].clone(), fixtures::details()[0].clone())
    }

    fn fields(plan: &Plan) -> (&'static str, String) {
        let (endpoint, fields) = plan.request().unwrap();
        let text = fields
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("&");
        (endpoint, text)
    }

    #[test]
    fn outputs_go_out_as_the_app_sends_them() {
        let (entry, details) = pool();
        for (name, mode, wire) in [
            (
                "light",
                OutputMode::On,
                "outIdx=0&newMode=0&newState=1&comMode=1",
            ),
            (
                "light",
                OutputMode::Schedule,
                "outIdx=0&newMode=1&newState=2&comMode=1",
            ),
            (
                "filtration",
                OutputMode::Off,
                "outIdx=1&newMode=0&newState=0&comMode=1",
            ),
            (
                "filtration",
                OutputMode::On,
                "outIdx=1&newMode=0&newState=1&comMode=1",
            ),
            (
                "filtration",
                OutputMode::Schedule,
                "outIdx=1&newMode=1&newState=2&comMode=1",
            ),
            (
                "heating",
                OutputMode::Off,
                "outIdx=4&newMode=0&newState=0&comMode=1",
            ),
            (
                "AUX1 ",
                OutputMode::On,
                "outIdx=5&newMode=0&newState=1&comMode=1",
            ),
        ] {
            let plan = output(&entry, &details, name, mode).unwrap();
            assert_eq!(
                fields(&plan),
                ("SetOut", wire.to_owned()),
                "{name} {mode:?}"
            );
        }
        // Regulation: 15 for the filtration, 1 elsewhere.
        let mut manual = details.clone();
        manual["outs"][1]["mode"] = json!(0);
        manual["outs"][4]["mode"] = json!(0);
        let plan = output(&entry, &manual, "filtration", OutputMode::Regulation).unwrap();
        assert_eq!(fields(&plan).1, "outIdx=1&newMode=3&newState=15&comMode=1");
        let plan = output(&entry, &manual, "heating", OutputMode::Regulation).unwrap();
        assert_eq!(fields(&plan).1, "outIdx=4&newMode=3&newState=1&comMode=1");
    }

    #[test]
    fn a_plan_says_what_changes_and_what_to_know() {
        let (entry, details) = pool();
        let plan = output(&entry, &details, "filtration", OutputMode::Off).unwrap();
        assert_eq!(
            plan.changes,
            json!({"output": "filtration", "mode": {"from": "regulation", "to": "off"}})
        );
        assert!(plan.notes[0].contains("stops the filtration"));
        let plan = output(&entry, &details, "light", OutputMode::On).unwrap();
        assert!(plan.notes[0].contains("stays on"));
        let plan = output(&entry, &details, "aux1", OutputMode::Off).unwrap();
        assert!(plan.notes[0].contains("leaves its schedule mode"));
        let plan = output(&entry, &details, "light", OutputMode::Schedule).unwrap();
        assert!(plan.notes[0].contains("time slots"));
    }

    #[test]
    fn what_is_already_set_is_a_noop() {
        let (entry, details) = pool();
        for (name, mode) in [
            ("light", OutputMode::Off),
            ("filtration", OutputMode::Regulation),
            ("aux1", OutputMode::Schedule),
        ] {
            let plan = output(&entry, &details, name, mode).unwrap();
            assert!(plan.is_noop() && plan.request().is_none(), "{name}");
            assert_eq!(plan.notes, [ALREADY_SET]);
        }
        let plan = water_setpoint(&entry, &details, 27.0).unwrap();
        assert!(plan.is_noop());
    }

    #[test]
    fn dosing_outputs_are_never_written() {
        let (mut entry, details) = pool();
        // Even with a professional access.
        entry["access"] = json!(20);
        for name in ["ph_corrector", "disinfectant", "hybrid_disinfectant"] {
            let err = output(&entry, &details, name, OutputMode::Off).unwrap_err();
            assert!(err.contains("doses chemicals"), "{err}");
        }
        // And they are not suggested either.
        let err = output(&entry, &details, "pump", OutputMode::Off).unwrap_err();
        assert_eq!(
            err,
            "no output 'pump' on this pool (it has light, filtration, heating, aux1)"
        );
    }

    #[test]
    fn only_the_modes_the_app_offers() {
        let (entry, details) = pool();
        let err = output(&entry, &details, "heating", OutputMode::On).unwrap_err();
        assert_eq!(err, "'heating' cannot be set to on: off, regulation");
        let err = output(&entry, &details, "light", OutputMode::Regulation).unwrap_err();
        assert!(err.contains("off, on, schedule"), "{err}");
    }

    #[test]
    fn a_read_only_or_suspended_pool_is_left_alone() {
        let (mut entry, details) = pool();
        entry["access"] = json!(5);
        assert!(
            output(&entry, &details, "light", OutputMode::On)
                .unwrap_err()
                .contains("only read")
        );
        assert!(
            water_setpoint(&entry, &details, 26.0)
                .unwrap_err()
                .contains("only read")
        );
        entry["access"] = json!(10);
        entry["suspended"] = json!(1);
        assert!(
            output(&entry, &details, "light", OutputMode::On)
                .unwrap_err()
                .contains("suspended")
        );
    }

    #[test]
    fn the_water_setpoint_is_checked_and_sent() {
        let (entry, details) = pool();
        let plan = water_setpoint(&entry, &details, 28.5).unwrap();
        assert_eq!(
            fields(&plan),
            (
                "SetParam",
                "paramID=ConsigneEau&newValue=28.5&comMode=1".to_owned()
            )
        );
        assert_eq!(
            plan.changes,
            json!({"water_setpoint_c": {"from": 27.0, "to": 28.5}})
        );
        assert!(plan.notes.is_empty());
        assert_eq!(
            fields(&water_setpoint(&entry, &details, 26.0).unwrap()).1,
            "paramID=ConsigneEau&newValue=26&comMode=1"
        );
        for (target, needle) in [
            (41.0, "0 to 40"),
            (-1.0, "0 to 40"),
            (27.3, "0.5"),
            (f64::NAN, "0 to 40"),
        ] {
            let err = water_setpoint(&entry, &details, target).unwrap_err();
            assert!(err.contains(needle), "{err}");
        }
    }

    #[test]
    fn setpoint_notes_and_missing_heater() {
        let (mut entry, mut details) = pool();
        details["outs"][4]["mode"] = json!(0);
        let plan = water_setpoint(&entry, &details, 28.0).unwrap();
        assert!(plan.notes[0].contains("heating is off"));
        // No target yet: `from` is null, and turning the heating on says so.
        details["params"]["ConsigneEau"] = json!(-2000);
        let plan = water_setpoint(&entry, &details, 28.0).unwrap();
        assert_eq!(plan.changes["water_setpoint_c"]["from"], Value::Null);
        let plan = output(&entry, &details, "heating", OutputMode::Regulation).unwrap();
        assert!(plan.notes[0].contains("no water set point"));
        entry["RegulModes"]["HeaterMode"] = json!(0);
        assert!(
            water_setpoint(&entry, &details, 28.0)
                .unwrap_err()
                .contains("no heater")
        );
    }

    #[test]
    fn applied_compares_with_the_pool_read_again() {
        let (entry, mut details) = pool();
        let plan = output(&entry, &details, "light", OutputMode::On).unwrap();
        assert!(!plan.applied(&details));
        details["outs"][0]["status"] = json!(1);
        assert!(plan.applied(&details));
        let plan = water_setpoint(&entry, &details, 28.5).unwrap();
        assert!(!plan.applied(&details));
        details["params"]["ConsigneEau"] = json!(28.5);
        assert!(plan.applied(&details));
    }

    #[test]
    fn the_snapshot_leaves_dosing_out() {
        let (entry, details) = pool();
        assert_eq!(
            snapshot(&entry, &details),
            json!({
                "outputs": {"light": "off", "filtration": "regulation", "heating": "regulation",
                            "aux1": "schedule"},
                "schedules": {"light": ["20:00-22:00"], "filtration": ["09:00-12:00"]},
                "water_setpoint_c": 27.0
            })
        );
    }

    fn ranges(list: &[&str]) -> Vec<String> {
        list.iter().map(|r| (*r).to_owned()).collect()
    }

    #[test]
    fn a_schedule_goes_out_as_the_plan_in_hex() {
        let (entry, details) = pool();
        // The fixture's slots (09:00-12:00) plus one hour at 01:00.
        let plan = schedule(
            &entry,
            &details,
            "filtration",
            &ranges(&["01:00-02:00", "09:00-12:00"]),
        )
        .unwrap();
        assert_eq!(
            fields(&plan),
            (
                "SetPlages",
                "planIdx=1&slots=f0000000f0ff000000000000&comMode=1".to_owned()
            )
        );
        assert_eq!(
            plan.changes,
            json!({"output": "filtration", "schedule": {
                "from": ["09:00-12:00"], "to": ["01:00-02:00", "09:00-12:00"]}})
        );
        // The fixture's filtration is on regulation: said, with the daily total.
        assert!(plan.notes[0].contains("not on schedule"));
        assert!(plan.notes[1].contains("runs 4 h a day"));
        // Overlapping and unordered ranges merge; the light is plan 0.
        let plan = schedule(
            &entry,
            &details,
            "Light",
            &ranges(&["22:00-24:00", "21:30-22:15"]),
        )
        .unwrap();
        assert_eq!(
            fields(&plan).1,
            "planIdx=0&slots=00000000000000000000c0ff&comMode=1"
        );
    }

    #[test]
    fn a_schedule_is_checked_before_it_leaves() {
        let (entry, mut details) = pool();
        // Same slots, written differently: nothing to send.
        let plan = schedule(
            &entry,
            &details,
            "filtration",
            &ranges(&["09:00-10:00", "10:00-12:00"]),
        )
        .unwrap();
        assert!(plan.is_noop());
        for bad in [
            "9h-12h",
            "09:10-12:00",
            "12:00-09:00",
            "09:00-09:00",
            "23:00-24:15",
            "09:00",
            "25:00-26:00",
        ] {
            let err = schedule(&entry, &details, "filtration", &ranges(&[bad])).unwrap_err();
            assert!(err.contains(bad), "{err}");
        }
        for (name, needle) in [
            ("heating", "only sets"),
            ("aux1", "only sets"),
            ("disinfectant", "only sets"),
            ("spa", "no output"),
        ] {
            let err = schedule(&entry, &details, name, &ranges(&["01:00-02:00"])).unwrap_err();
            assert!(err.contains(needle), "{err}");
        }
        // An empty schedule is allowed, and flagged.
        let plan = schedule(&entry, &details, "light", &[]).unwrap();
        assert_eq!(
            fields(&plan).1,
            "planIdx=0&slots=000000000000000000000000&comMode=1"
        );
        assert!(plan.notes.iter().any(|n| n.contains("never run")));
        // A variable-speed pump's plan is another format.
        details["PumpMaxSpeed"] = json!(3);
        let err = schedule(&entry, &details, "filtration", &ranges(&["01:00-02:00"])).unwrap_err();
        assert!(err.contains("variable-speed"), "{err}");
    }

    #[test]
    fn a_schedule_is_applied_when_the_plan_reads_back() {
        let (entry, mut details) = pool();
        let plan = schedule(&entry, &details, "filtration", &ranges(&["01:00-02:00"])).unwrap();
        assert!(!plan.applied(&details));
        // 01:00-02:00 is the high half of the first byte.
        details["plans"][1]["plan64"] = json!("8AAAAAAAAAAAAAAA");
        assert!(plan.applied(&details));
    }

    #[test]
    fn command_answers_are_read_in_both_shapes() {
        assert_eq!(command_id(&json!([{"cmdID": 77}])), Some(77));
        assert_eq!(command_id(&json!({"cmdID": "78"})), Some(78));
        assert_eq!(command_id(&json!([])), None);
        assert_eq!(command_id(&Value::Null), None);

        assert_eq!(
            outcome(&json!({"cmdID": 77, "status": 9}), 77),
            Some(Outcome::Done)
        );
        assert_eq!(outcome(&json!({"status": 1}), 77), Some(Outcome::Pending));
        // A list, most recent first: the right command is picked.
        let list = json!([{"cmdID": 78, "status": 9}, {"cmdID": 77, "status": 17}]);
        assert_eq!(
            outcome(&list, 77),
            Some(Outcome::Failed("the pool's box is not connected"))
        );
        assert_eq!(outcome(&list, 5), None);
        assert_eq!(
            outcome(&json!({"status": 13}), 1),
            Some(Outcome::Failed("this account is not allowed to do that"))
        );
        assert!(matches!(
            outcome(&json!({"status": 42}), 1),
            Some(Outcome::Failed(_))
        ));
        assert_eq!(outcome(&json!({}), 1), None);
    }
}

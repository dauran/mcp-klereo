//! What `GetIndex` and `GetPoolDetails` say about a pool, under readable names.
//!
//! `GetIndex` lists the account's pools (name, access level, regulation modes, when the
//! box was last heard). `GetPoolDetails` gives one pool in full: probes, outputs and some
//! 150 parameters. Only what a person would look at is passed on; the rest (address,
//! coordinates, serial numbers, PIN, installer) never leaves this module.

use serde_json::{Map, Value, json};

use crate::util::{b64_decode, round};

/// Probe types (`TYPE_CAPTEUR_*` in the web app): the key a reading goes under, and how
/// many decimals it is worth.
const PROBE_TYPES: [(i64, &str, i32); 14] = [
    (0, "technical_room_c", 1),
    (1, "air_c", 1),
    (2, "water_level_pct", 0),
    (3, "ph", 2),
    (4, "redox_mv", 0),
    (5, "water_c", 1),
    (6, "filter_pressure_mbar", 0),
    (8, "salt_g_l", 1),
    (10, "generic_pct", 0),
    (11, "flow_m3_h", 1),
    (12, "container_level_pct", 0),
    (13, "cover_pct", 0),
    (14, "chlorine_mg_l", 2),
    (9, "turbidity", 1),
];

/// Outputs by index (`SCHED_*` in the web app).
const OUTPUTS: [(i64, &str); 16] = [
    (0, "light"),
    (1, "filtration"),
    (2, "ph_corrector"),
    (3, "disinfectant"),
    (4, "heating"),
    (5, "aux1"),
    (6, "aux2"),
    (7, "aux3"),
    (8, "flocculant"),
    (9, "aux4"),
    (10, "aux5"),
    (11, "aux6"),
    (12, "aux7"),
    (13, "aux8"),
    (14, "aux9"),
    (15, "hybrid_disinfectant"),
];

pub const OUT_FILTRATION: i64 = 1;
pub const OUT_HEATING: i64 = 4;

/// Output modes (`MODE_*` in the web app).
pub const MODE_MANUAL: i64 = 0;
pub const MODE_SCHEDULE: i64 = 1;
pub const MODE_REGULATION: i64 = 3;
const MODES: [(i64, &str); 8] = [
    (MODE_MANUAL, "manual"),
    (MODE_SCHEDULE, "schedule"),
    (2, "timer"),
    (MODE_REGULATION, "regulation"),
    (4, "follows_another_output"),
    (5, "special"),
    (6, "test"),
    (8, "pulse"),
];

/// Readings at or below this are placeholders: -1000 not available, -2000 off, -3000
/// ignored.
const NO_VALUE: f64 = -1000.0;

/// Access levels (`PRIV_*`): what the account may do on this pool.
pub const ACCESS_USER: i64 = 10;

fn access_name(level: i64) -> &'static str {
    match level {
        i64::MIN..=4 => "none",
        5..=9 => "read_only",
        10..=15 => "user",
        16..=19 => "advanced_user",
        _ => "professional",
    }
}

/// A number, whether the API wrote it as one or as a numeric string.
pub fn num(value: &Value, key: &str) -> Option<f64> {
    match value.get(key)? {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

pub fn int(value: &Value, key: &str) -> Option<i64> {
    num(value, key).map(|n| n.round() as i64)
}

/// A real reading, or `None` for a placeholder.
fn reading(value: &Value, key: &str) -> Option<f64> {
    num(value, key).filter(|v| *v > NO_VALUE)
}

/// One pool of the account, as `GetIndex` lists it.
#[derive(Debug, Clone, Copy)]
pub struct Pool<'a>(pub &'a Value);

impl<'a> Pool<'a> {
    pub fn name(&self) -> &'a str {
        self.0
            .get("poolNickname")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .unwrap_or("Pool")
    }

    /// The `poolID` the other endpoints take. Never part of a tool's output.
    pub fn id(&self) -> Option<String> {
        int(self.0, "idSystem").map(|id| id.to_string())
    }

    pub fn access(&self) -> i64 {
        int(self.0, "access").unwrap_or(0)
    }
}

/// The pools of a `GetIndex` answer that can be addressed.
pub fn pools(index: &Value) -> Vec<Pool<'_>> {
    index
        .as_array()
        .into_iter()
        .flatten()
        .map(Pool)
        .filter(|p| p.id().is_some())
        .collect()
}

/// The pool called `name` (case-insensitive), or the only one when no name is given.
pub fn pick<'a, 'b>(pools: &'b [Pool<'a>], name: Option<&str>) -> Result<&'b Pool<'a>, String> {
    let names = || {
        pools
            .iter()
            .map(|p| format!("'{}'", p.name()))
            .collect::<Vec<_>>()
            .join(", ")
    };
    match name.map(str::trim).filter(|n| !n.is_empty()) {
        Some(name) => pools
            .iter()
            .find(|p| {
                p.name().eq_ignore_ascii_case(name)
                    || p.name().to_lowercase() == name.to_lowercase()
            })
            .ok_or_else(|| format!("no pool named '{name}' (the account has {})", names())),
        None => match pools {
            [] => Err("this account has no pool".to_owned()),
            [only] => Ok(only),
            _ => Err(format!(
                "the account has several pools ({}): say which one with `pool`",
                names()
            )),
        },
    }
}

/// The one pool of a `GetPoolDetails` answer.
pub fn details(response: &Value) -> Result<&Value, String> {
    response
        .as_array()
        .and_then(|list| list.first())
        .filter(|d| d.is_object())
        .ok_or_else(|| "unexpected answer from GetPoolDetails".to_owned())
}

/// A probe that currently reports something.
#[derive(Debug, Clone, PartialEq)]
pub struct Probe {
    /// The key its reading goes under: `water_c`, `ph`, `air_c`…, with `_2`, `_3` for
    /// further probes of the same type.
    pub key: String,
    /// Its slot on the box: what `GetHisto` calls `probeID`.
    pub index: i64,
    pub decimals: i32,
    /// The filtered value, which the regulation uses; the direct one when there is none.
    pub value: f64,
    /// Seconds since that value was taken.
    pub age_secs: Option<i64>,
    /// Whether it measures the water in the plumbing (temperature, pH, redox, chlorine,
    /// pressure, flow…): such a probe only reads the pool while the filtration runs.
    pub in_water: bool,
}

/// Probe types that sit in the filtration circuit.
fn in_water(kind: i64) -> bool {
    matches!(kind, 3 | 4 | 5 | 6 | 8 | 9 | 11 | 14)
}

/// The probes of a pool that have a value, the ones the regulation uses first.
pub fn probes(details: &Value) -> Vec<Probe> {
    let assigned: Vec<i64> = ["EauCapteur", "pHCapteur", "TraitCapteur", "PressionCapteur"]
        .iter()
        .filter_map(|key| int(details, key))
        .filter(|index| *index >= 0)
        .collect();
    // `(not used by the regulation, probe under its type's bare key)`.
    let mut found: Vec<(bool, Probe)> = details
        .get("probes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|probe| {
            let index = int(probe, "index")?;
            let kind = int(probe, "type")?;
            let (_, key, decimals) = PROBE_TYPES.iter().find(|(t, _, _)| *t == kind)?;
            let (value, age) = match reading(probe, "filteredValue") {
                Some(v) => (v, int(probe, "filteredTime")),
                None => (reading(probe, "directValue")?, int(probe, "directTime")),
            };
            Some((
                !assigned.contains(&index),
                Probe {
                    key: (*key).to_owned(),
                    index,
                    decimals: *decimals,
                    value: round(value, *decimals),
                    age_secs: age.filter(|a| *a >= 0),
                    in_water: in_water(kind),
                },
            ))
        })
        .collect();
    // Regulation probes first, then by slot: the first of a type keeps the bare key.
    found.sort_by_key(|(unassigned, probe)| (*unassigned, probe.index));
    let mut out: Vec<Probe> = Vec::with_capacity(found.len());
    for (_, mut probe) in found {
        let twins = out
            .iter()
            .filter(|p| p.key == probe.key || p.key.starts_with(&format!("{}_", probe.key)))
            .count();
        if twins > 0 {
            probe.key = format!("{}_{}", probe.key, twins + 1);
        }
        out.push(probe);
    }
    out
}

/// An output the pool has.
#[derive(Debug, Clone, PartialEq)]
pub struct Output {
    pub index: i64,
    pub name: &'static str,
    pub mode: i64,
    pub on: bool,
}

impl Output {
    /// `off`, `on` or the automatic mode driving the output.
    pub fn mode_name(&self) -> &'static str {
        match (self.mode, self.on) {
            (MODE_MANUAL, false) => "off",
            (MODE_MANUAL, true) => "on",
            (mode, _) => MODES
                .iter()
                .find(|(m, _)| *m == mode)
                .map_or("unknown", |(_, name)| name),
        }
    }
}

pub fn outputs(details: &Value) -> Vec<Output> {
    details
        .get("outs")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|out| {
            let index = int(out, "index")?;
            let (_, name) = OUTPUTS.iter().find(|(i, _)| *i == index)?;
            Some(Output {
                index,
                name,
                mode: int(out, "mode")?,
                on: int(out, "status").unwrap_or(0) != 0,
            })
        })
        .collect()
}

/// A daily schedule: 96 slots of a quarter of an hour, from midnight.
pub type Slots = [bool; 96];

/// The plan holding an output's time slots (`PLAN_*` in the web app), for the outputs
/// whose plan was checked against a real pool: the light and the filtration.
pub fn plan_of(output: i64) -> Option<i64> {
    match output {
        0 => Some(0),
        OUT_FILTRATION => Some(1),
        _ => None,
    }
}

/// A variable-speed pump: its plan holds a speed per slot, in another format.
pub fn variable_speed_pump(details: &Value) -> bool {
    int(details, "PumpMaxSpeed").unwrap_or(1) > 1
}

/// The time slots of plan `plan`: 12 bytes, slot `i` being bit `i % 8` (least significant
/// first) of byte `i / 8`. `None` when the pool has no such plan or in another format.
pub fn slots(details: &Value, plan: i64) -> Option<Slots> {
    let entry = details
        .get("plans")?
        .as_array()?
        .iter()
        .find(|p| int(p, "index") == Some(plan))?;
    let bytes: Vec<u8> = match entry.get("plan64").and_then(Value::as_str) {
        Some(encoded) => b64_decode(encoded)?,
        // Older answers: the bytes as the characters of a string.
        None => entry
            .get("plan")?
            .as_str()?
            .chars()
            .map(|c| u8::try_from(u32::from(c)).ok())
            .collect::<Option<Vec<u8>>>()?,
    };
    if bytes.len() != 12 {
        return None;
    }
    let mut slots = [false; 96];
    for (i, slot) in slots.iter_mut().enumerate() {
        *slot = bytes[i / 8] >> (i % 8) & 1 == 1;
    }
    Some(slots)
}

/// `["09:00-12:00", …]`: the runs of slots that are on.
pub fn ranges(slots: &Slots) -> Vec<String> {
    let stamp = |slot: usize| format!("{:02}:{:02}", slot / 4, slot % 4 * 15);
    let mut out = Vec::new();
    let mut start = None;
    // One step past the end closes a run that reaches midnight.
    for (i, on) in slots.iter().copied().chain([false]).enumerate() {
        match (on, start) {
            (true, None) => start = Some(i),
            (false, Some(from)) => {
                out.push(format!("{}-{}", stamp(from), stamp(i)));
                start = None;
            }
            _ => {}
        }
    }
    out
}

/// The time slots of an output, when this server can read them.
pub fn schedule(details: &Value, output: i64) -> Option<Slots> {
    if output == OUT_FILTRATION && variable_speed_pump(details) {
        return None;
    }
    slots(details, plan_of(output)?)
}

/// Outputs that dose chemicals into the water: never written by this server.
pub fn doses_chemicals(index: i64) -> bool {
    matches!(index, 2 | 3 | 8 | 15)
}

/// The water set point in °C; `None` when heating has no target (`-2000`).
pub fn water_setpoint(details: &Value) -> Option<f64> {
    reading(details.get("params")?, "ConsigneEau").map(|v| round(v, 1))
}

/// `HeaterMode` of `GetIndex`: 0 means the pool has no heater wired to the box.
fn heater(entry: &Value) -> i64 {
    regul_mode(entry, "HeaterMode")
}

fn regul_mode(entry: &Value, key: &str) -> i64 {
    entry
        .get("RegulModes")
        .and_then(|modes| int(modes, key))
        .unwrap_or(-1)
}

/// The range the web app offers for the water set point, narrowed by the pool's own
/// alarm thresholds: `[min, max]` in °C, or `None` without a heater that takes a target.
pub fn water_setpoint_range(entry: &Value, details: &Value) -> Option<(f64, f64)> {
    let (mut min, mut max): (f64, f64) = match heater(entry) {
        1 | 2 => (0.0, 40.0),
        4 => (18.0, 40.0),
        _ => return None,
    };
    if let Some(params) = details.get("params") {
        if let Some(low) = reading(params, "EauMin") {
            min = min.max(low);
        }
        if let Some(high) = reading(params, "EauMax") {
            max = max.min(high);
        }
    }
    (min < max).then_some((min, max))
}

/// What `get_status` says about one pool: `entry` is its `GetIndex` entry, `details` its
/// `GetPoolDetails`.
pub fn shape(entry: &Value, details: &Value) -> Value {
    let pool = Pool(entry);
    let params = details.get("params").unwrap_or(&Value::Null);
    let mut out = Map::new();
    out.insert("name".into(), pool.name().into());
    out.insert("access".into(), access_name(pool.access()).into());
    if int(entry, "suspended").unwrap_or(0) != 0 {
        out.insert("suspended".into(), true.into());
    }
    if let Some(ping) = int(entry, "lastPing").filter(|p| *p >= 0) {
        out.insert("box_last_seen_min".into(), minutes(ping).into());
    }
    if let Some(age) = int(details, "infosTime").filter(|a| *a >= 0) {
        out.insert("data_age_min".into(), minutes(age).into());
    }

    out.insert(
        "mode".into(),
        match regul_mode(entry, "PoolMode") {
            0 => "off",
            1 => "eco",
            2 => "normal",
            3 => "monitoring",
            4 => "wintering",
            5 => "swimming",
            6 => "installation",
            _ => "unknown",
        }
        .into(),
    );
    out.insert(
        "treatment".into(),
        match regul_mode(entry, "TraitMode") {
            0 => "none",
            1 => "liquid_chlorine",
            2 | 3 | 6 | 8 => "salt_electrolysis",
            4 => "active_oxygen",
            5 => "bromine",
            _ => "unknown",
        }
        .into(),
    );
    out.insert(
        "ph_correction".into(),
        match regul_mode(entry, "pHMode") {
            0 => "none",
            1 => "ph_minus",
            2 => "ph_plus",
            _ => "unknown",
        }
        .into(),
    );
    out.insert(
        "heater".into(),
        match heater(entry) {
            0 => "none",
            1 | 3 => "standard",
            2 | 4 => "klereo_heat_pump",
            _ => "unknown",
        }
        .into(),
    );
    if let Some(frost) = int(details, "HorsGel") {
        out.insert("frost_protection".into(), (frost != 0).into());
    }

    let probes = probes(details);
    let mut readings = Map::new();
    for probe in &probes {
        readings.insert(probe.key.clone(), probe.value.into());
    }
    out.insert("readings".into(), readings.into());
    // One age for all when they agree (they usually do), else one per reading.
    let ages: Vec<(String, i64)> = probes
        .iter()
        .filter_map(|p| Some((p.key.clone(), minutes(p.age_secs?))))
        .collect();
    if let Some((_, first)) = ages.first() {
        if ages.iter().all(|(_, age)| age == first) {
            out.insert("readings_age_min".into(), (*first).into());
        } else {
            let per_reading: Map<String, Value> =
                ages.into_iter().map(|(k, age)| (k, age.into())).collect();
            out.insert("readings_age_min".into(), per_reading.into());
        }
    }

    let mut setpoints = Map::new();
    if heater(entry) > 0 {
        setpoints.insert(
            "water_c".into(),
            water_setpoint(details).map_or(Value::Null, Value::from),
        );
    }
    if regul_mode(entry, "pHMode") > 0
        && let Some(ph) = reading(params, "ConsignePH")
    {
        setpoints.insert("ph".into(), round(ph, 2).into());
    }
    let treatment_probe = int(details, "TraitCapteur");
    let treatment_key = probes
        .iter()
        .find(|p| Some(p.index) == treatment_probe)
        .map(|p| p.key.as_str());
    match treatment_key {
        Some(key) if key.starts_with("redox") => {
            if let Some(redox) = reading(params, "ConsigneRedox") {
                setpoints.insert("redox_mv".into(), round(redox, 0).into());
            }
        }
        Some(key) if key.starts_with("chlorine") => {
            if let Some(chlorine) = reading(params, "ConsigneChlore") {
                setpoints.insert("chlorine_mg_l".into(), round(chlorine, 2).into());
            }
        }
        _ => {}
    }
    if !setpoints.is_empty() {
        out.insert("setpoints".into(), setpoints.into());
    }
    if let Some((min, max)) = water_setpoint_range(entry, details) {
        out.insert(
            "limits".into(),
            json!({ "water_setpoint_c": [min, max], "step_c": 0.5 }),
        );
    }

    let outputs: Vec<Value> = outputs(details)
        .iter()
        .map(|output| {
            let mut o = Map::new();
            o.insert("output".into(), output.name.into());
            o.insert("on".into(), output.on.into());
            o.insert("mode".into(), output.mode_name().into());
            let today = match output.index {
                OUT_FILTRATION => "Filtration_TodayTime",
                2 => "PHMinus_TodayTime",
                3 => "ElectroChlore_TodayTime",
                OUT_HEATING => "Chauff_TodayTime",
                15 => "HybChl_TodayTime",
                _ => "",
            };
            if let Some(secs) = num(params, today).filter(|s| *s >= 0.0) {
                o.insert("ran_today_h".into(), round(secs / 3600.0, 2).into());
            }
            if let Some(slots) = schedule(details, output.index) {
                o.insert("schedule".into(), ranges(&slots).into());
            }
            Value::Object(o)
        })
        .collect();
    out.insert("outputs".into(), outputs.into());

    if let Some(count) = int(entry, "alertCount") {
        out.insert("alerts".into(), count.into());
    }
    Value::Object(out)
}

fn minutes(secs: i64) -> i64 {
    (secs + 30) / 60
}

/// Replace every `{pool}` / `{pool:Name}` of `text` with the pool's id.
pub fn fill_pool(text: &str, pools: &[Pool<'_>]) -> Result<String, String> {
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
        let pool = pick(pools, name)?;
        out.push_str(&rest[..start]);
        out.push_str(&pool.id().ok_or("this pool has no id in GetIndex")?);
        rest = &rest[end + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

#[cfg(test)]
pub mod fixtures {
    //! A made-up account: one pool with a salt chlorinator, a pH pump and a heater. The
    //! shapes are the ones seen on a real account (2026-12-09); every value is invented.

    use serde_json::{Value, json};

    pub const POOL_ID: &str = "4242";

    pub fn index() -> Value {
        json!([{
            "idSystem": 4242, "idLinked": null, "poolNickname": "Pool", "access": 10,
            "Now": 1796800000, "lastPing": 20, "infosTime": 540, "device": 0, "suspended": 0,
            "idAddress": 99999, "tabHW": 119, "pin": "0000-0000", "compta": "X", "ProductIdx": 6,
            "RegulModes": {"PoolMode": 2, "TraitMode": 8, "pHMode": 1, "HeaterMode": 1},
            "PressionCapteur": -1, "EauCapteur": 16, "pHCapteur": 17, "TraitCapteur": 18,
            "probes": [],
            "isLowSalt": 0, "PumpType": 0, "FRelCount": 1, "alertCount": 0, "notifyCount": 0
        }])
    }

    pub fn details() -> Value {
        let probe = |index: i64, kind: i64, filtered: f64, direct: f64| {
            json!({
                "index": index, "type": kind, "status": 1, "updated": 0,
                "filteredValue": filtered, "filteredTime": 560, "directValue": direct,
                "directTime": 560, "updateTime": 540, "seuilMin": 0, "seuilMax": 50,
                "calib1": 0, "calib2": 0, "calib3": 0
            })
        };
        let out = |index: i64, mode: i64, status: i64| {
            json!({
                "index": index, "type": 0, "mode": mode, "status": status, "totalTime": 0,
                "offDelay": 30, "flags": 0, "map": 0, "cloneSrc": 1, "updateTime": 400,
                "realStatus": status, "recurMode": 3, "recurDate": 0
            })
        };
        json!([{
            "idSystem": 4242, "poolNickname": "Pool", "access": 10, "podSerial": "SERIAL-0000",
            "infosTime": 540, "Now": 1796800000, "suspended": 0,
            "PressionCapteur": -1, "EauCapteur": 16, "pHCapteur": 17, "TraitCapteur": 18,
            "params": {
                "ConsigneChlore": 1.5, "ConsignePH": 7.199999809265137, "ConsigneRedox": 650,
                "ConsigneEau": 27, "EauMin": 0, "EauMax": 40,
                "Filtration_TodayTime": 9000, "PHMinus_TodayTime": 180,
                "ElectroChlore_TodayTime": 5400, "Chauff_TodayTime": 0,
                "HybChl_TodayTime": 0, "RegulModes": 4484
            },
            "probes": [
                probe(0, 1, -1000.0, -1000.0),
                probe(1, 1, 18.44921, 18.5),
                probe(16, 5, 24.26172, 24.3),
                probe(17, 3, 7.3125, 7.31),
                probe(18, 4, 655.2, 660.0),
                probe(21, 6, -1000.0, 843.6)
            ],
            "HorsGel": 1,
            "outs": [
                out(0, 0, 0), out(1, 3, 1), out(2, 3, 0), out(3, 3, 1), out(4, 3, 0),
                out(5, 1, 0), out(15, 3, 0)
            ],
            "PumpMaxSpeed": 1,
            "plans": [
                {"index": 0, "plan": "", "updateTime": 400, "plan64": "AAAAAAAAAAAAAP8A"},
                {"index": 1, "plan": "", "updateTime": 400, "plan64": "AAAAAPD/AAAAAAAA"},
                {"index": 255, "plan": "", "updateTime": 400, "plan64": "AAAAAAAAAAAAAAAA"}
            ],
            "register": {"pin": "0000-0000", "proID": 1},
            "Address": {"street": "1 rue de l'Exemple", "zipcode": "00000", "city": "Exempleville",
                        "latitude": 48.0, "longitude": 2.0},
            "IORename": []
        }])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_reads_like_the_app() {
        let (index, response) = (fixtures::index(), fixtures::details());
        let out = shape(&index[0], details(&response).unwrap());
        assert_eq!(
            out,
            json!({
                "name": "Pool", "access": "user", "box_last_seen_min": 0, "data_age_min": 9,
                "mode": "normal", "treatment": "salt_electrolysis", "ph_correction": "ph_minus",
                "heater": "standard", "frost_protection": true,
                "readings": {"water_c": 24.3, "ph": 7.31, "redox_mv": 655.0, "air_c": 18.4,
                             "filter_pressure_mbar": 844.0},
                "readings_age_min": 9,
                "setpoints": {"water_c": 27.0, "ph": 7.2, "redox_mv": 650.0},
                "limits": {"water_setpoint_c": [0.0, 40.0], "step_c": 0.5},
                "outputs": [
                    {"output": "light", "on": false, "mode": "off", "schedule": ["20:00-22:00"]},
                    {"output": "filtration", "on": true, "mode": "regulation", "ran_today_h": 2.5,
                     "schedule": ["09:00-12:00"]},
                    {"output": "ph_corrector", "on": false, "mode": "regulation", "ran_today_h": 0.05},
                    {"output": "disinfectant", "on": true, "mode": "regulation", "ran_today_h": 1.5},
                    {"output": "heating", "on": false, "mode": "regulation", "ran_today_h": 0.0},
                    {"output": "aux1", "on": false, "mode": "schedule"},
                    {"output": "hybrid_disinfectant", "on": false, "mode": "regulation", "ran_today_h": 0.0}
                ],
                "alerts": 0
            })
        );
    }

    #[test]
    fn nothing_personal_gets_out() {
        let (index, response) = (fixtures::index(), fixtures::details());
        let text = shape(&index[0], details(&response).unwrap()).to_string();
        for private in ["4242", "SERIAL", "0000-0000", "Exemple", "48.0", "99999"] {
            assert!(!text.contains(private), "{private} in {text}");
        }
    }

    #[test]
    fn absent_probes_are_skipped_and_twins_are_numbered() {
        let mut response = fixtures::details();
        // A second air probe that works, and a pressure probe with no value at all.
        response[0]["probes"][0]["filteredValue"] = json!(12.5);
        response[0]["probes"][5]["directValue"] = json!(-1000);
        let keys: Vec<(String, i64)> = probes(&response[0])
            .into_iter()
            .map(|p| (p.key, p.index))
            .collect();
        let wet: Vec<bool> = probes(&response[0]).iter().map(|p| p.in_water).collect();
        assert_eq!(wet, [true, true, true, false, false]);
        assert_eq!(
            keys,
            [
                ("water_c".to_owned(), 16),
                ("ph".to_owned(), 17),
                ("redox_mv".to_owned(), 18),
                ("air_c".to_owned(), 0),
                ("air_c_2".to_owned(), 1)
            ]
        );
    }

    #[test]
    fn a_heater_without_target_shows_no_water_setpoint() {
        let (index, mut response) = (fixtures::index(), fixtures::details());
        response[0]["params"]["ConsigneEau"] = json!(-2000);
        let out = shape(&index[0], &response[0]);
        assert_eq!(out["setpoints"]["water_c"], Value::Null);
        // No heater at all: no set point, no limits.
        let mut index = index;
        index[0]["RegulModes"]["HeaterMode"] = json!(0);
        let out = shape(&index[0], &response[0]);
        assert!(out["setpoints"].get("water_c").is_none() && out.get("limits").is_none());
        assert_eq!(out["heater"], "none");
    }

    #[test]
    fn the_setpoint_range_follows_the_heater_and_the_thresholds() {
        let (mut index, mut response) = (fixtures::index(), fixtures::details());
        assert_eq!(
            water_setpoint_range(&index[0], &response[0]),
            Some((0.0, 40.0))
        );
        response[0]["params"]["EauMax"] = json!(32);
        response[0]["params"]["EauMin"] = json!(5);
        assert_eq!(
            water_setpoint_range(&index[0], &response[0]),
            Some((5.0, 32.0))
        );
        index[0]["RegulModes"]["HeaterMode"] = json!(4);
        assert_eq!(
            water_setpoint_range(&index[0], &response[0]),
            Some((18.0, 32.0))
        );
        index[0]["RegulModes"]["HeaterMode"] = json!(3);
        assert_eq!(water_setpoint_range(&index[0], &response[0]), None);
    }

    #[test]
    fn pools_are_picked_by_name() {
        let mut index = fixtures::index();
        let pools_ = pools(&index);
        assert_eq!(pick(&pools_, None).unwrap().id().as_deref(), Some("4242"));
        assert_eq!(pick(&pools_, Some(" pool ")).unwrap().name(), "Pool");
        assert!(pick(&pools_, Some("Spa")).unwrap_err().contains("'Pool'"));
        let second = json!({"idSystem": 4343, "poolNickname": "Spa", "access": 5});
        index.as_array_mut().unwrap().push(second);
        index
            .as_array_mut()
            .unwrap()
            .push(json!({"poolNickname": "No id"}));
        let pools_ = pools(&index);
        assert_eq!(pools_.len(), 2);
        assert!(pick(&pools_, None).unwrap_err().contains("several"));
        assert_eq!(pick(&pools_, Some("SPA")).unwrap().access(), 5);
        assert!(pick(&[], None).unwrap_err().contains("no pool"));
    }

    #[test]
    fn output_modes_have_names() {
        let response = fixtures::details();
        let outs = outputs(&response[0]);
        assert_eq!(outs.len(), 7);
        assert_eq!((outs[0].name, outs[0].mode_name()), ("light", "off"));
        assert_eq!(outs[1].mode_name(), "regulation");
        let on = Output {
            index: 5,
            name: "aux1",
            mode: MODE_MANUAL,
            on: true,
        };
        assert_eq!(on.mode_name(), "on");
        assert!(doses_chemicals(2) && doses_chemicals(15) && !doses_chemicals(1));
    }

    #[test]
    fn plans_are_decoded_into_ranges() {
        let mut response = fixtures::details();
        let filtration = slots(&response[0], 1).unwrap();
        assert_eq!(filtration.iter().filter(|s| **s).count(), 12);
        assert!(filtration[36] && filtration[47] && !filtration[35] && !filtration[48]);
        assert_eq!(ranges(&filtration), ["09:00-12:00"]);
        assert_eq!(ranges(&schedule(&response[0], 0).unwrap()), ["20:00-22:00"]);
        assert_eq!(
            ranges(&slots(&response[0], 255).unwrap()),
            Vec::<String>::new()
        );
        assert!(slots(&response[0], 7).is_none());
        // Several runs, one of them ending at midnight.
        let mut some = [false; 96];
        for i in [4, 5, 6, 7, 40, 94, 95] {
            some[i] = true;
        }
        assert_eq!(ranges(&some), ["01:00-02:00", "10:00-10:15", "23:30-24:00"]);
        // The bytes as characters, when there is no base64.
        response[0]["plans"][1] = json!({"index": 1, "plan": "\u{0}\u{0}\u{0}\u{0}\u{f0}\u{ff}\u{0}\u{0}\u{0}\u{0}\u{0}\u{0}"});
        assert_eq!(ranges(&slots(&response[0], 1).unwrap()), ["09:00-12:00"]);
        // Another format (a variable-speed pump's 36 bytes) is not guessed at.
        response[0]["plans"][1] =
            json!({"index": 1, "plan64": "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"});
        assert!(slots(&response[0], 1).is_none());
        let mut response = fixtures::details();
        response[0]["PumpMaxSpeed"] = json!(3);
        assert!(schedule(&response[0], OUT_FILTRATION).is_none());
        assert!(schedule(&response[0], 0).is_some());
        assert!(schedule(&response[0], 5).is_none());
    }

    #[test]
    fn numbers_may_come_as_strings() {
        let v = json!({"a": "12.5", "b": 3, "c": "x", "d": null});
        assert_eq!(num(&v, "a"), Some(12.5));
        assert_eq!(int(&v, "b"), Some(3));
        assert_eq!(num(&v, "c"), None);
        assert_eq!(num(&v, "d"), None);
        assert_eq!(num(&v, "e"), None);
    }

    #[test]
    fn fills_pool_placeholders() {
        let mut index = fixtures::index();
        let pools = super::pools(&index);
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
        let pools = super::pools(&index);
        assert!(fill_pool("{pool}", &pools).unwrap_err().contains("several"));
        assert_eq!(fill_pool("{pool:Spa}", &pools).unwrap(), "4343");
    }
}

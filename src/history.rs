//! `GetHisto`: the readings Klereo Connect keeps, as the web app's charts ask for them.
//!
//! The request names a window in Unix seconds and up to a few series (`probeID1`…,
//! `paramName1`…); the answer has one list of points per series, `_P<slot>` for a probe
//! and the parameter's name for a parameter, or `null` when it has nothing. Points come
//! at irregular intervals (about three an hour). With an end-user account the server only
//! answers for the last seven days.
//!
//! A point of a probe carries a flag, `K`: 1 when it was taken with the filtration
//! running. The probes of the water circuit sit in the plumbing: with the pump stopped
//! they read the technical room, not the pool. Their `K = 0` points are left out unless
//! the caller asks for the raw readings.

use serde_json::{Map, Value, json};

use crate::pool::{Probe, num};
use crate::util::{Date, Zone, round};

/// How far back an end-user account can read: seven days, less a margin so that a window
/// starting "seven days ago" is still inside when the request reaches the server.
pub const RETENTION_SECS: i64 = 7 * 86_400 - 300;
/// At most this many rows per call.
pub const MAX_ROWS: i64 = 400;
/// Probes per request: what was seen working in one call.
const PROBES_PER_REQUEST: usize = 3;
/// The one parameter offered as a series: the water set point.
pub const SETPOINT_KEY: &str = "water_setpoint_c";
const SETPOINT_PARAM: &str = "ConsigneEau";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Window {
    /// Unix seconds, `from` aligned on a row boundary.
    pub from: i64,
    pub to: i64,
    pub step_secs: i64,
    /// The window asked for started before what the server keeps.
    pub clamped: bool,
}

impl Window {
    /// `hours` back from now, or the local days `from`..=`to` ("YYYY-MM-DD", "today",
    /// "yesterday"). Default: the last 24 hours.
    pub fn resolve(
        from: Option<&str>,
        to: Option<&str>,
        hours: Option<u32>,
        step_minutes: Option<u32>,
        now: i64,
        zone: Zone,
    ) -> Result<Self, String> {
        let (today, _) = zone.date_and_minute(now);
        let day = |text: &str| -> Result<Date, String> {
            match text.trim().to_ascii_lowercase().as_str() {
                "today" => Ok(today),
                "yesterday" => Ok(today.add_days(-1)),
                other => Date::parse(other).ok_or_else(|| {
                    format!("'{text}': expected YYYY-MM-DD, \"today\" or \"yesterday\"")
                }),
            }
        };
        let (mut start, end) = match (from, to, hours) {
            (None, None, hours) => {
                let hours = i64::from(hours.unwrap_or(24));
                if !(1..=168).contains(&hours) {
                    return Err("hours: 1 to 168 (seven days)".to_owned());
                }
                (now - hours * 3600, now)
            }
            (_, _, Some(_)) => {
                return Err("give either `hours` or `from`/`to`, not both".to_owned());
            }
            (from, to, None) => {
                let first = day(from.or(to).unwrap_or("today"))?;
                let last = match to {
                    Some(to) => day(to)?,
                    None => today,
                };
                if first > today {
                    return Err(format!("{first} is in the future"));
                }
                if last < first {
                    return Err(format!("`to` ({last}) is before `from` ({first})"));
                }
                (
                    zone.midnight(first),
                    zone.midnight(last.add_days(1)).min(now),
                )
            }
        };
        let oldest = now - RETENTION_SECS;
        if end <= oldest {
            return Err(
                "Klereo Connect only keeps the last 7 days of history for this kind of account"
                    .to_owned(),
            );
        }
        // An hour of slack: "the last 168 hours" is not worth a note.
        let clamped = start < oldest - 3600;
        start = start.max(oldest);

        let span = end - start;
        let step_minutes = match step_minutes {
            Some(step) if (10..=1440).contains(&step) => i64::from(step),
            Some(_) => return Err("step_minutes: 10 to 1440".to_owned()),
            None if span <= 86_400 => 30,
            None if span <= 3 * 86_400 => 60,
            None => 180,
        };
        let step_secs = step_minutes * 60;
        // Rows start on round local times: align on the step, counted from local midnight.
        let (start_day, _) = zone.date_and_minute(start);
        let midnight = zone.midnight(start_day);
        let aligned = midnight + (start - midnight).div_euclid(step_secs) * step_secs;
        let rows = (end - aligned + step_secs - 1) / step_secs;
        if rows > MAX_ROWS {
            return Err(format!(
                "{rows} rows of {step_minutes} min: at most {MAX_ROWS} per call, use a larger \
                 step_minutes or a shorter window"
            ));
        }
        Ok(Window {
            from: aligned.max(oldest),
            to: end,
            step_secs,
            clamped,
        })
    }

    /// Start of the first row: `from`, back on its step boundary.
    fn first_row(&self, zone: Zone) -> i64 {
        let (day, _) = zone.date_and_minute(self.from);
        let midnight = zone.midnight(day);
        midnight + (self.from - midnight).div_euclid(self.step_secs) * self.step_secs
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Source {
    /// A probe, by its slot on the box.
    Probe(i64),
    /// A parameter of the regulation, by its name in the API.
    Param(&'static str),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Series {
    /// Column name: the reading's key in `get_status`, or `water_setpoint_c`.
    pub key: String,
    pub source: Source,
    pub decimals: i32,
    /// Only keep the points taken while the filtration ran.
    pub filtering_only: bool,
}

impl Series {
    /// The key of this series in the answer.
    fn answer_key(&self) -> String {
        match &self.source {
            Source::Probe(index) => format!("_P{index}"),
            Source::Param(name) => (*name).to_owned(),
        }
    }

    /// A parameter holds its value until it is changed: a step, not a curve.
    fn holds(&self) -> bool {
        matches!(self.source, Source::Param(_))
    }
}

/// The series to fetch: the ones asked for, or every probe that reports something.
///
/// With `raw`, the probes of the water circuit keep the points taken while the filtration
/// was stopped.
pub fn select(
    probes: &[Probe],
    wanted: Option<&[String]>,
    has_setpoint: bool,
    raw: bool,
) -> Result<Vec<Series>, String> {
    let of_probe = |p: &Probe| Series {
        key: p.key.clone(),
        source: Source::Probe(p.index),
        decimals: p.decimals,
        filtering_only: p.in_water && !raw,
    };
    let setpoint = || Series {
        key: SETPOINT_KEY.to_owned(),
        source: Source::Param(SETPOINT_PARAM),
        decimals: 1,
        filtering_only: false,
    };
    let available = || {
        let mut keys: Vec<&str> = probes.iter().map(|p| p.key.as_str()).collect();
        if has_setpoint {
            keys.push(SETPOINT_KEY);
        }
        keys.join(", ")
    };
    let Some(wanted) = wanted.filter(|w| !w.is_empty()) else {
        if probes.is_empty() {
            return Err("this pool has no probe reporting a value".to_owned());
        }
        return Ok(probes.iter().map(of_probe).collect());
    };
    let mut out: Vec<Series> = Vec::new();
    for name in wanted {
        let name = name.trim().to_ascii_lowercase();
        let series = if name == SETPOINT_KEY && has_setpoint {
            setpoint()
        } else {
            probes
                .iter()
                .find(|p| p.key == name)
                .map(of_probe)
                .ok_or_else(|| {
                    format!("no series '{name}' on this pool (it has {})", available())
                })?
        };
        if !out.contains(&series) {
            out.push(series);
        }
    }
    Ok(out)
}

/// The series fields of each `GetHisto` request needed for `series` (`poolID`, `from`
/// and `to` are added by the caller).
pub fn requests(series: &[Series]) -> Vec<Vec<(String, String)>> {
    let probes: Vec<i64> = series
        .iter()
        .filter_map(|s| match s.source {
            Source::Probe(index) => Some(index),
            Source::Param(_) => None,
        })
        .collect();
    let params: Vec<&str> = series
        .iter()
        .filter_map(|s| match s.source {
            Source::Param(name) => Some(name),
            Source::Probe(_) => None,
        })
        .collect();
    let mut out: Vec<Vec<(String, String)>> = probes
        .chunks(PROBES_PER_REQUEST)
        .map(|chunk| {
            chunk
                .iter()
                .enumerate()
                .map(|(i, index)| (format!("probeID{}", i + 1), index.to_string()))
                .collect()
        })
        .collect();
    if !params.is_empty() {
        if out.is_empty() {
            out.push(Vec::new());
        }
        for (i, name) in params.iter().enumerate() {
            out[0].push((format!("paramName{}", i + 1), (*name).to_owned()));
        }
    }
    out
}

/// The points of one series in a `GetHisto` answer, oldest first: `(unix, value)`.
pub fn points(response: &Value, series: &Series) -> Vec<(i64, f64)> {
    let mut points: Vec<(i64, f64)> = response
        .get(series.answer_key())
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        // A point without the flag is kept: better a doubtful reading than none.
        .filter(|p| !series.filtering_only || num(p, "K") != Some(0.0))
        .filter_map(|p| {
            let at = num(p, "D")?.round() as i64;
            let value = num(p, "V").filter(|v| *v > -1000.0)?;
            Some((at, value))
        })
        .collect();
    points.sort_by_key(|(at, _)| *at);
    points
}

/// Rows of `step` with one column per series: the mean of the points that fall in the
/// row, or for a parameter the value it held.
pub fn shape(
    pool: &str,
    window: &Window,
    zone: Zone,
    series: &[Series],
    data: &[Vec<(i64, f64)>],
) -> Value {
    let first = window.first_row(zone);
    let mut columns = vec![Value::from("time")];
    let mut no_data: Vec<&str> = Vec::new();
    let mut kept: Vec<(&Series, &Vec<(i64, f64)>)> = Vec::new();
    for (s, points) in series.iter().zip(data) {
        if points.is_empty() {
            no_data.push(&s.key);
        } else {
            columns.push(s.key.as_str().into());
            kept.push((s, points));
        }
    }

    let mut rows: Vec<Value> = Vec::new();
    let mut start = first;
    while start < window.to && !kept.is_empty() {
        let end = start + window.step_secs;
        let mut row = vec![Value::from(zone.stamp(start))];
        let mut any = false;
        for (s, points) in &kept {
            let cell = if s.holds() {
                points
                    .iter()
                    .rev()
                    .find(|(at, _)| *at < end)
                    .map(|(_, v)| *v)
            } else {
                let inside: Vec<f64> = points
                    .iter()
                    .filter(|(at, _)| (start..end).contains(at))
                    .map(|(_, v)| *v)
                    .collect();
                (!inside.is_empty()).then(|| inside.iter().sum::<f64>() / inside.len() as f64)
            };
            any |= cell.is_some() && !s.holds();
            row.push(cell.map_or(Value::Null, |v| round(v, s.decimals).into()));
        }
        // A row is worth listing when a probe has something in it, or when there are
        // only parameters.
        if any || kept.iter().all(|(s, _)| s.holds()) {
            rows.push(row.into());
        }
        start = end;
    }

    let mut summary = Map::new();
    for (s, points) in &kept {
        if s.holds() {
            continue;
        }
        let values = points.iter().map(|(_, v)| *v);
        let min = values.clone().fold(f64::INFINITY, f64::min);
        let max = values.clone().fold(f64::NEG_INFINITY, f64::max);
        let avg = values.sum::<f64>() / points.len() as f64;
        summary.insert(
            s.key.clone(),
            json!({
                "min": round(min, s.decimals), "max": round(max, s.decimals),
                "avg": round(avg, s.decimals), "points": points.len()
            }),
        );
    }

    let mut out = Map::new();
    out.insert("pool".into(), pool.into());
    out.insert("from".into(), zone.stamp(window.from).into());
    out.insert("to".into(), zone.stamp(window.to).into());
    out.insert("step_minutes".into(), (window.step_secs / 60).into());
    out.insert("columns".into(), columns.into());
    out.insert("rows".into(), rows.into());
    if !summary.is_empty() {
        out.insert("summary".into(), summary.into());
    }
    let filtered: Vec<&str> = kept
        .iter()
        .filter(|(s, _)| s.filtering_only)
        .map(|(s, _)| s.key.as_str())
        .collect();
    if !filtered.is_empty() {
        out.insert("while_filtering_only".into(), filtered.into());
    }
    if !no_data.is_empty() {
        out.insert("no_data".into(), no_data.into());
    }
    if window.clamped {
        out.insert(
            "note".into(),
            "Klereo Connect keeps 7 days of history: the window starts there".into(),
        );
    }
    Value::Object(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ZONE: Zone = Zone::Fixed(3600);

    /// 2026-12-09 10:10 at UTC+1.
    fn now() -> i64 {
        ZONE.midnight(Date::new(2026, 12, 9).unwrap()) + 10 * 3600 + 600
    }

    fn probe(key: &str, index: i64, decimals: i32) -> Probe {
        Probe {
            key: key.to_owned(),
            index,
            decimals,
            value: 0.0,
            age_secs: None,
            in_water: !key.starts_with("air"),
        }
    }

    fn pool_probes() -> Vec<Probe> {
        vec![
            probe("water_c", 16, 1),
            probe("ph", 17, 2),
            probe("redox_mv", 18, 0),
            probe("air_c", 1, 1),
        ]
    }

    fn resolve(
        from: Option<&str>,
        to: Option<&str>,
        hours: Option<u32>,
        step: Option<u32>,
    ) -> Result<Window, String> {
        Window::resolve(from, to, hours, step, now(), ZONE)
    }

    #[test]
    fn the_default_window_is_the_last_24_hours() {
        let w = resolve(None, None, None, None).unwrap();
        assert_eq!(w.to, now());
        assert_eq!(w.step_secs, 1800);
        // 10:10 the day before, back on the half hour.
        assert_eq!(ZONE.stamp(w.from), "2026-12-08 10:00");
        assert!(!w.clamped);
    }

    #[test]
    fn days_are_local_and_today_stops_now() {
        let w = resolve(Some("yesterday"), None, None, None).unwrap();
        assert_eq!(ZONE.stamp(w.from), "2026-12-08 00:00");
        assert_eq!(w.to, now());
        assert_eq!(w.step_secs, 3600);
        let w = resolve(Some("2026-12-07"), Some("2026-12-07"), None, None).unwrap();
        assert_eq!(
            (ZONE.stamp(w.from), ZONE.stamp(w.to), w.step_secs),
            ("2026-12-07 00:00".into(), "2026-12-08 00:00".into(), 1800)
        );
        // `to` alone: that day.
        let w = resolve(None, Some("2026-12-06"), None, None).unwrap();
        assert_eq!(ZONE.stamp(w.from), "2026-12-06 00:00");
        assert_eq!(ZONE.stamp(w.to), "2026-12-07 00:00");
    }

    #[test]
    fn the_window_stays_within_what_the_server_keeps() {
        // Seven days ago at midnight is a little too far: clamped, and said so.
        let w = resolve(Some("2026-12-02"), None, None, None).unwrap();
        assert!(w.clamped);
        assert_eq!(w.from, now() - RETENTION_SECS);
        assert_eq!(w.step_secs, 3 * 3600);
        let w = resolve(None, None, Some(168), None).unwrap();
        assert!(!w.clamped);
        assert_eq!(w.from, now() - RETENTION_SECS);
        // Entirely out of reach.
        let err = resolve(Some("2026-11-20"), Some("2026-11-21"), None, None).unwrap_err();
        assert!(err.contains("7 days"), "{err}");
    }

    #[test]
    fn bad_windows_are_refused() {
        for (from, to, hours, step, needle) in [
            (Some("2026-12-08"), Some("2026-12-07"), None, None, "before"),
            (Some("2026-12-10"), None, None, None, "future"),
            (Some("12/08"), None, None, None, "YYYY-MM-DD"),
            (Some("today"), None, Some(6), None, "either"),
            (None, None, Some(0), None, "1 to 168"),
            (None, None, Some(169), None, "1 to 168"),
            (None, None, None, Some(5), "10 to 1440"),
            (None, None, Some(168), Some(10), "at most 400"),
        ] {
            let err = resolve(from, to, hours, step).unwrap_err();
            assert!(err.contains(needle), "{err}");
        }
    }

    #[test]
    fn series_are_chosen_by_key() {
        let probes = pool_probes();
        let all = select(&probes, None, true, false).unwrap();
        assert_eq!(all.len(), 4, "the set point is only fetched when asked for");
        let wanted = [
            "Water_C".to_owned(),
            SETPOINT_KEY.to_owned(),
            "water_c".to_owned(),
        ];
        let some = select(&probes, Some(&wanted), true, false).unwrap();
        assert_eq!(some.len(), 2);
        assert_eq!(some[1].source, Source::Param("ConsigneEau"));
        let err = select(&probes, Some(&["salt".to_owned()]), true, false).unwrap_err();
        assert!(
            err.contains("water_c, ph, redox_mv, air_c, water_setpoint_c"),
            "{err}"
        );
        // No heater: no set point to ask for.
        assert!(select(&probes, Some(&[SETPOINT_KEY.to_owned()]), false, false).is_err());
        assert!(select(&[], None, false, false).is_err());
    }

    #[test]
    fn requests_take_three_probes_each() {
        let probes = pool_probes();
        let mut series = select(&probes, None, true, false).unwrap();
        series.extend(select(&probes, Some(&[SETPOINT_KEY.to_owned()]), true, false).unwrap());
        let fields = requests(&series);
        let pair = |k: &str, v: &str| (k.to_owned(), v.to_owned());
        assert_eq!(
            fields,
            [
                vec![
                    pair("probeID1", "16"),
                    pair("probeID2", "17"),
                    pair("probeID3", "18"),
                    pair("paramName1", "ConsigneEau")
                ],
                vec![pair("probeID1", "1")]
            ]
        );
        // A parameter alone still makes a request.
        assert_eq!(
            requests(&series[4..]),
            [vec![pair("paramName1", "ConsigneEau")]]
        );
    }

    #[test]
    fn points_are_read_sorted_and_cleaned() {
        // The shape of a real answer (2026-12-09), with made-up values.
        let response = json!({
            "_P16": [{"D": 2000, "K": 1, "V": 24.5}, {"D": 1000, "K": 0, "V": "24.25"},
                     {"D": 3000, "K": 0, "V": -1000}, {"K": 0}],
            "_P17": null,
            "ConsigneEau": [{"D": 1500, "V": 27}]
        });
        let series = select(&pool_probes(), None, true, false).unwrap();
        // The point taken with the filtration stopped (K = 0) is the plumbing's.
        assert_eq!(points(&response, &series[0]), [(2000, 24.5)]);
        let raw = select(&pool_probes(), None, true, true).unwrap();
        assert!(!raw[0].filtering_only);
        assert_eq!(points(&response, &raw[0]), [(1000, 24.25), (2000, 24.5)]);
        // The air probe is not in the water: every point counts.
        assert!(series[0].filtering_only && !series[3].filtering_only);
        let air = json!({"_P1": [{"D": 10, "K": 0, "V": 3.5}, {"D": 20, "V": 4}]});
        assert_eq!(points(&air, &series[3]), [(10, 3.5), (20, 4.0)]);
        assert!(points(&response, &series[1]).is_empty());
        assert!(points(&response, &series[3]).is_empty());
        assert!(points(&Value::Null, &series[0]).is_empty());
    }

    #[test]
    fn rows_average_probes_and_hold_parameters() {
        let midnight = ZONE.midnight(Date::new(2026, 12, 9).unwrap());
        let window = Window {
            from: midnight,
            to: midnight + 4 * 3600,
            step_secs: 3600,
            clamped: true,
        };
        let probes = pool_probes();
        let wanted = [
            "water_c".to_owned(),
            "ph".to_owned(),
            SETPOINT_KEY.to_owned(),
        ];
        let series = select(&probes, Some(&wanted), true, false).unwrap();
        let data = vec![
            // Two points in the first hour, none in the second, one in the third.
            vec![
                (midnight + 60, 24.0),
                (midnight + 1800, 24.5),
                (midnight + 2 * 3600 + 5, 25.04),
            ],
            vec![],
            // Changed during the second hour.
            vec![(midnight - 500, 27.0), (midnight + 3600 + 900, 28.5)],
        ];
        let out = shape("Pool", &window, ZONE, &series, &data);
        assert_eq!(
            out,
            json!({
                "pool": "Pool", "from": "2026-12-09 00:00", "to": "2026-12-09 04:00",
                "step_minutes": 60,
                "columns": ["time", "water_c", "water_setpoint_c"],
                "rows": [
                    ["2026-12-09 00:00", 24.3, 27.0],
                    ["2026-12-09 02:00", 25.0, 28.5]
                ],
                "summary": {"water_c": {"min": 24.0, "max": 25.0, "avg": 24.5, "points": 3}},
                "while_filtering_only": ["water_c"],
                "no_data": ["ph"],
                "note": "Klereo Connect keeps 7 days of history: the window starts there"
            })
        );
    }

    #[test]
    fn a_window_without_any_point_has_no_row() {
        let w = resolve(None, None, Some(6), None).unwrap();
        let series = select(&pool_probes(), None, false, false).unwrap();
        let data = vec![vec![]; series.len()];
        let out = shape("Pool", &w, ZONE, &series, &data);
        assert_eq!(out["rows"], json!([]));
        assert_eq!(out["columns"], json!(["time"]));
        assert_eq!(out["no_data"].as_array().unwrap().len(), 4);
        assert!(out.get("summary").is_none() && out.get("note").is_none());
    }

    #[test]
    fn parameters_alone_are_listed_row_by_row() {
        let midnight = ZONE.midnight(Date::new(2026, 12, 9).unwrap());
        let window = Window {
            from: midnight,
            to: midnight + 2 * 3600,
            step_secs: 3600,
            clamped: false,
        };
        let series = select(
            &pool_probes(),
            Some(&[SETPOINT_KEY.to_owned()]),
            true,
            false,
        )
        .unwrap();
        let out = shape(
            "Pool",
            &window,
            ZONE,
            &series,
            &[vec![(midnight + 4000, 26.0)]],
        );
        assert_eq!(
            out["rows"],
            json!([["2026-12-09 00:00", null], ["2026-12-09 01:00", 26.0]])
        );
    }
}

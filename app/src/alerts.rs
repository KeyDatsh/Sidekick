//! Air raid alerts in Poltava district (Полтавський район), for the deck and the HUD.
//!
//! From siren.pp.ua/api/v3/alerts, a public feed with no token, every 30 seconds: whether the district
//! (or the whole oblast) is under an alert, the threat, red or yellow, and since when.
//! When an alert starts or ends Sidekick chimes and says so (not in the Off mode), and keeps today's
//! alerts in a small file to count them.

use std::{
    sync::Mutex,
    thread,
    time::Duration,
};

use chrono::{Local, NaiveDateTime};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tauri::{AppHandle, Emitter, Manager};

use crate::App;

const EVERY: Duration = Duration::from_secs(30);
/// The places whose alerts count: the district, and the oblast when it is alerted as a whole.
const PLACES: [&str; 2] = ["Полтавський район", "Полтавська область"];
const PLACE_EN: &str = "Poltava district";
const SIREN: &str = "https://siren.pp.ua/api/v3/alerts";
const LOG_FILE: &str = "air_alerts.json";

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct District {
    pub name: String,
    /// "Air", "Artillery", …
    pub threats: Vec<String>,
    /// "Red" or "Yellow".
    pub level: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Alert {
    pub start: String,
    /// Empty while it goes on.
    pub end: String,
}

#[derive(Serialize, Clone, Debug, Default)]
pub struct View {
    pub region: String,
    /// `None` before the first answer.
    pub active: Option<bool>,
    /// When the state last changed (local, ISO).
    pub since: String,
    pub districts: Vec<District>,
    /// Today's alerts, the latest last.
    pub today: Vec<Alert>,
    pub checked: String,
    pub error: String,
}

static VIEW: Mutex<Option<View>> = Mutex::new(None);

pub fn view() -> View {
    VIEW.lock().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_else(|| View { region: PLACE_EN.into(), ..View::default() })
}

fn get(url: &str) -> Result<Value, String> {
    ureq::get(url)
        .header("user-agent", "Sidekick desktop assistant")
        .config()
        .timeout_global(Some(Duration::from_secs(10)))
        .build()
        .call()
        .map_err(|e| e.to_string())?
        .body_mut()
        .read_json()
        .map_err(|e| e.to_string())
}

fn title(s: &str) -> String {
    let lower = s.to_lowercase().replace('_', " ");
    let mut c = lower.chars();
    c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
}

/// The places under an alert.
fn districts(feed: &Value) -> Vec<District> {
    let Some(regions) = feed.as_array() else { return vec![] };
    regions
        .iter()
        .filter(|r| {
            let name = r["regionName"].as_str().unwrap_or_default();
            PLACES.contains(&name)
        })
        .filter_map(|r| {
            let alerts = r["activeAlerts"].as_array().filter(|a| !a.is_empty())?;
            let threats = alerts.iter().filter_map(|a| a["type"].as_str()).map(title).collect();
            let red = alerts.iter().flat_map(|a| a["activeAlertLevels"].as_array().cloned().unwrap_or_default())
                .any(|l| l["alertLevel"].as_str() == Some("Red"));
            let level = if red { "Red" } else { "Yellow" }.to_owned();
            // The oblast is yellow whenever any of its districts has an alert: it means the district only
            // when the whole oblast is red.
            if !red && r["regionName"].as_str() != Some(PLACES[0]) {
                return None;
            }
            Some(District { name: r["regionName"].as_str().unwrap_or_default().to_owned(), threats, level })
        })
        .collect()
}

/// When the earliest red level still on began (local, ISO).
fn started(feed: &Value) -> Option<String> {
    feed.as_array()?
        .iter()
        .filter(|r| PLACES.contains(&r["regionName"].as_str().unwrap_or_default()))
        .flat_map(|r| r["activeAlerts"].as_array().cloned().unwrap_or_default())
        .flat_map(|a| a["activeAlertLevels"].as_array().cloned().unwrap_or_default())
        .filter(|l| l["alertLevel"].as_str() == Some("Red"))
        .filter_map(|l| chrono::DateTime::parse_from_rfc3339(l["createdAt"].as_str()?).ok())
        .min()
        .map(|t| t.with_timezone(&Local).naive_local().format("%Y-%m-%dT%H:%M:%S").to_string())
}

fn now() -> String {
    Local::now().naive_local().format("%Y-%m-%dT%H:%M:%S").to_string()
}

fn last_end() -> String {
    std::fs::read_to_string(log_path())
        .ok()
        .and_then(|t| serde_json::from_str::<Vec<Alert>>(&t).ok())
        .and_then(|l| l.last().map(|a| a.end.clone()))
        .unwrap_or_default()
}

fn log_path() -> std::path::PathBuf {
    crate::limits::dir().join(LOG_FILE)
}

/// Today's alerts, with the one starting or ending now.
fn log(active: bool, since: &str) -> Vec<Alert> {
    let today = Local::now().date_naive().to_string();
    let mut list: Vec<Alert> =
        std::fs::read_to_string(log_path()).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    // An alert going on since yesterday counts today too.
    list.retain(|a| a.start.starts_with(&today) || a.end.is_empty() || a.end.starts_with(&today));
    let open = list.last().is_some_and(|a| a.end.is_empty());
    // The feed may give an earlier start than the one first logged.
    if let (true, true, Some(a)) = (active, open, list.last_mut()) {
        if !since.is_empty() && since < a.start.as_str() {
            a.start = since.to_owned();
        }
    }
    if active && !open {
        list.push(Alert { start: if since.is_empty() { now() } else { since.to_owned() }, end: String::new() });
    } else if !active && open {
        if let Some(a) = list.last_mut() {
            // The feed's time of the change, unless it is older than the start (a feed out of step).
            a.end = if since.is_empty() || since < a.start.as_str() { now() } else { since.to_owned() };
        }
    }
    if let Ok(text) = serde_json::to_string(&list) {
        let _ = std::fs::write(log_path(), text);
    }
    list
}

fn check(handle: &AppHandle) {
    let before = view().active;
    let previous = view();
    let (active, since, districts, error) = match get(SIREN) {
        Ok(feed) => {
            let districts = districts(&feed);
            // Red is the siren; yellow, a lesser danger, is listed but does not count as an alert.
            let on = districts.iter().any(|d| d.level == "Red");
            let since = match (on, before) {
                (true, _) => started(&feed).unwrap_or_else(|| if before == Some(true) { previous.since.clone() } else { now() }),
                // The all clear: now, as seen. At start-up, the end of the last alert logged, if any.
                (false, Some(true)) => now(),
                (false, Some(false)) => previous.since.clone(),
                (false, None) => last_end(),
            };
            (Some(on), since, districts, String::new())
        }
        Err(e) => (before, previous.since.clone(), previous.districts.clone(), format!("Alerts: {e}")),
    };
    let today = match active {
        Some(on) => log(on, &since),
        None => view().today,
    };
    *VIEW.lock().unwrap_or_else(|e| e.into_inner()) =
        Some(View { region: PLACE_EN.into(), active, since, districts, today, checked: now(), error });
    // Said only on a change seen while running: not at start-up.
    if let (Some(was), Some(is)) = (before, active) {
        if was != is {
            announce(handle, is);
            let _ = handle.emit("changed", ());
        }
    }
}

fn announce(handle: &AppHandle, on: bool) {
    if crate::protocols::mode(&handle.state::<App>()).mode == "off" {
        return;
    }
    crate::cues::play(crate::cues::Cue::Alert);
    crate::tts::say(if on { "Air raid alert in Poltava district." } else { "All clear in Poltava district." });
}

pub fn start(handle: AppHandle) {
    thread::spawn(move || loop {
        check(&handle);
        thread::sleep(EVERY);
    });
}

/// How long an alert lasted, or has lasted so far, in minutes.
pub fn minutes(a: &Alert) -> i64 {
    let at = |s: &str| NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S").ok();
    match (at(&a.start), if a.end.is_empty() { Some(Local::now().naive_local()) } else { at(&a.end) }) {
        (Some(s), Some(e)) => (e - s).num_minutes().max(0),
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_poltava_district_counts() {
        let siren = json!([
            { "regionName": "Полтавський район", "regionType": "District", "activeAlerts": [
                { "type": "AIR", "activeAlertLevels": [{ "alertLevel": "Red", "createdAt": "2026-12-23T11:06:43Z" }] }] },
            { "regionName": "Миргородський район", "regionType": "District", "activeAlerts": [{ "type": "AIR" }] },
            { "regionName": "Харківський район", "regionType": "District", "activeAlerts": [{ "type": "AIR" }] }
        ]);
        assert_eq!(districts(&siren), vec![District { name: "Полтавський район".into(), threats: vec!["Air".into()], level: "Red".into() }]);
        assert!(started(&siren).is_some());
        assert!(districts(&json!([{ "regionName": "Полтавський район", "activeAlerts": [] }])).is_empty());
        let yellow = |name: &str| json!([{ "regionName": name, "activeAlerts": [{ "type": "AIR", "activeAlertLevels": [{ "alertLevel": "Yellow" }] }] }]);
        assert!(districts(&yellow("Полтавська область")).is_empty(), "an alert elsewhere in the oblast");
        assert_eq!(districts(&yellow("Полтавський район"))[0].level, "Yellow");
        assert_eq!(title("URBAN_FIGHTS"), "Urban fights");
    }

    #[test]
    fn an_alert_lasts_until_its_end() {
        let a = Alert { start: "2026-12-23T10:00:00".into(), end: "2026-12-23T10:45:00".into() };
        assert_eq!(minutes(&a), 45);
    }
}

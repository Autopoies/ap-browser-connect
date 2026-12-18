//! Profile discovery, sticky default state, and status shaping.
//!
//! This is the single place that knows how a profile's extension capability
//! (online + usable window) maps into CLI output. Callers pass discovered
//! profiles/current selection; transport probing stays in `socket_client`.

use crate::socket_client;
use anyhow::{Context, Result};
use ap_browser_core::transport;
use serde_json::{json, Value};
use std::io::Read;
use std::time::Duration;

pub const ENV_OVERRIDE: &str = "AP_BROWSER_PROFILE";
pub const CURRENT_FILE: &str = ".ap-browser/current";

#[derive(Debug, serde::Serialize, Clone, Copy, PartialEq, Eq)]
pub struct WindowCapability {
    pub count: u64,
    pub has_window: bool,
}

#[derive(Debug, serde::Serialize, Clone)]
pub struct ProfileInfo {
    pub instance_id: String,
    pub label: Option<String>,
    pub active_tab_url: Option<String>,
    pub active_tab_title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub windows: Option<WindowCapability>,
}

#[derive(Debug, serde::Serialize, Clone)]
pub struct ProbeFailure {
    pub instance_id: String,
    pub stage: &'static str,
    pub error: String,
}

pub fn discover_profiles_with_errors() -> Result<(Vec<ProfileInfo>, Vec<ProbeFailure>)> {
    let ids = transport::list_instance_ids().context("list instances")?;
    let mut out = Vec::new();
    let mut errors = Vec::new();
    for outcome in socket_client::probe_all_concurrent(&ids) {
        match outcome.result {
            Ok(info) => out.push(info),
            Err(e) => errors.push(ProbeFailure {
                instance_id: outcome.id,
                stage: "probe",
                error: format!("{e:#}"),
            }),
        }
    }
    Ok((out, errors))
}

pub fn discover_profiles() -> Result<Vec<ProfileInfo>> {
    let (out, errors) = discover_profiles_with_errors()?;
    for err in errors {
        eprintln!("[warn] probe {}: {}", err.instance_id, err.error);
    }
    Ok(out)
}

/// `discover_profiles_with_errors` with a bounded wait for the first socket.
pub fn discover_profiles_wait_with_errors(
    wait_secs: u64,
) -> Result<(Vec<ProfileInfo>, Vec<ProbeFailure>)> {
    let wait_secs = wait_secs.min(600);
    if wait_secs == 0 {
        return discover_profiles_with_errors();
    }
    let deadline = std::time::Instant::now() + Duration::from_secs(wait_secs);
    let mut delay = Duration::from_millis(250);
    let mut announced = false;
    loop {
        let (profiles, errors) = discover_profiles_with_errors()?;
        let now = std::time::Instant::now();
        if !profiles.is_empty() || now >= deadline {
            return Ok((profiles, errors));
        }
        if !announced {
            announced = true;
            eprintln!(
                "[ap-browser] no socket online yet; waiting up to {wait_secs}s (--wait-online / AP_BROWSER_WAIT_ONLINE)"
            );
        }
        std::thread::sleep(delay.min(deadline - now));
        delay = (delay * 2).min(Duration::from_millis(2_000));
    }
}

pub fn read_current_profile() -> Result<Option<String>> {
    if let Ok(v) = std::env::var(ENV_OVERRIDE) {
        return Ok(Some(v));
    }
    let home = dirs::home_dir().context("could not resolve home directory")?;
    let p = home.join(CURRENT_FILE);
    if !p.exists() {
        return Ok(None);
    }
    let mut s = String::new();
    std::fs::File::open(&p)?.read_to_string(&mut s)?;
    let t = s.trim().to_string();
    Ok(if t.is_empty() { None } else { Some(t) })
}

pub fn write_current_profile(id: &str) -> Result<()> {
    let home = dirs::home_dir().context("could not resolve home directory")?;
    let dir = home.join(".ap-browser");
    std::fs::create_dir_all(&dir)?;
    std::fs::write(dir.join("current"), id)?;
    Ok(())
}

pub fn match_profile<'a>(profiles: &'a [ProfileInfo], query: &str) -> Option<&'a ProfileInfo> {
    if let Some(exact) = profiles
        .iter()
        .find(|p| p.instance_id == query || p.label.as_deref() == Some(query))
    {
        return Some(exact);
    }
    if query.len() >= 4 {
        let matches: Vec<&ProfileInfo> = profiles
            .iter()
            .filter(|p| p.instance_id.starts_with(query))
            .collect();
        if matches.len() == 1 {
            return Some(matches[0]);
        }
    }
    None
}

/// Additive `current: true` marker on the profile the CLI routes to by default.
pub fn decorate_current(profiles: Vec<ProfileInfo>, current: Option<&str>) -> Vec<Value> {
    profiles
        .into_iter()
        .map(|p| {
            let is_current = current == Some(p.instance_id.as_str());
            let mut o = serde_json::to_value(&p).unwrap_or_else(|_| json!({}));
            if let Some(obj) = o.as_object_mut() {
                obj.insert("current".into(), json!(is_current));
            }
            o
        })
        .collect()
}

/// Explicit state of the sticky default selection — never conflated with
/// whether *some* extension instance is online.
pub fn default_profile_state(profiles: &[ProfileInfo], current: Option<&str>) -> Value {
    let Some(id) = current else {
        return json!({
            "id": Value::Null,
            "online": false,
            "reason": "not_selected",
        });
    };
    if let Some(profile) = profiles.iter().find(|p| p.instance_id == id) {
        let mut state = json!({
            "id": id,
            "online": true,
            "label": profile.label,
        });
        if let Some(windows) = profile.windows {
            state["has_window"] = json!(windows.has_window);
            state["window_count"] = json!(windows.count);
        }
        state
    } else {
        json!({
            "id": id,
            "online": false,
            "reason": "not_online",
            "hint": "the saved default profile is not online; inspect `ap-browser status` / `ap-browser profiles` and switch explicitly with `ap-browser use <id|label>`",
        })
    }
}

fn summary(profiles: &[ProfileInfo]) -> Value {
    let with_window = profiles
        .iter()
        .filter(|p| p.windows.is_some_and(|w| w.has_window))
        .count();
    json!({
        "extension_online": !profiles.is_empty(),
        "online_profiles": profiles.len(),
        "profiles_with_window": with_window,
        "usable_window": with_window > 0,
    })
}

/// Data payload for `ap-browser status` (both default JSON and `--json`).
pub fn status_data(
    profiles: Vec<ProfileInfo>,
    current: Option<&str>,
    probe_errors: &[ProbeFailure],
) -> Value {
    let default_profile = default_profile_state(&profiles, current);
    let summary = summary(&profiles);
    let online = decorate_current(profiles, current);
    let mut data = json!({
        "online": online,
        "default_profile": default_profile,
        "summary": summary,
    });
    if !probe_errors.is_empty() {
        data["partial"] = json!(true);
        data["errors"] = serde_json::to_value(probe_errors).unwrap_or_else(|_| json!([]));
    }
    data
}

pub fn profiles_data(profiles: Vec<ProfileInfo>, current: Option<&str>) -> Value {
    json!({"profiles": decorate_current(profiles, current)})
}

pub fn current_data(current: Option<String>) -> Value {
    json!({"current": current})
}

pub fn use_data(id: &str, label: Option<&str>) -> Value {
    json!({"current": id, "label": label})
}

/// Human warning for a saved default that is no longer online.
pub fn default_offline_warning(profiles: &[ProfileInfo], current: Option<&str>) -> Option<String> {
    let id = current?;
    if profiles.iter().any(|p| p.instance_id == id) {
        return None;
    }
    if profiles.is_empty() {
        return None;
    }
    Some(format!(
        "[warn] default profile {} is not online; {} other profile(s) online. Run `ap-browser use <id|label>` to switch explicitly.",
        id,
        profiles.len()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile(id: &str, has_window: Option<bool>) -> ProfileInfo {
        ProfileInfo {
            instance_id: id.into(),
            label: Some("Work".into()),
            active_tab_url: None,
            active_tab_title: None,
            windows: has_window.map(|has_window| WindowCapability {
                count: if has_window { 1 } else { 0 },
                has_window,
            }),
        }
    }

    #[test]
    fn status_distinguishes_default_offline_from_extension_online_and_windows() {
        let profiles = vec![profile("online", Some(false))];
        let data = status_data(profiles, Some("stale"), &[]);
        assert_eq!(data["default_profile"]["id"], "stale");
        assert_eq!(data["default_profile"]["online"], false);
        assert_eq!(data["default_profile"]["reason"], "not_online");
        assert_eq!(data["summary"]["extension_online"], true);
        assert_eq!(data["summary"]["online_profiles"], 1);
        assert_eq!(data["summary"]["usable_window"], false);
        assert_eq!(data["online"][0]["current"], false);
        assert_eq!(data["online"][0]["windows"]["has_window"], false);
    }

    #[test]
    fn matches_id_label_and_unique_prefix() {
        let profiles = vec![
            profile("a1b2c3d4-aaaa", Some(true)),
            profile("bbbbbbbb-cccc", Some(true)),
        ];
        assert_eq!(
            match_profile(&profiles, "a1b2c3d4-aaaa")
                .unwrap()
                .instance_id,
            "a1b2c3d4-aaaa"
        );
        assert_eq!(
            match_profile(&profiles, "Work").unwrap().instance_id,
            "a1b2c3d4-aaaa"
        );
        assert_eq!(
            match_profile(&profiles, "a1b2c3d4").unwrap().instance_id,
            "a1b2c3d4-aaaa"
        );
        assert!(match_profile(&profiles, "a1b2").is_some());
        assert!(match_profile(&profiles, "a1").is_none());
        assert!(match_profile(&profiles, "zzzz").is_none());
    }

    #[test]
    fn status_marks_online_default_and_usable_window() {
        let profiles = vec![profile("online", Some(true))];
        let data = status_data(profiles, Some("online"), &[]);
        assert_eq!(data["default_profile"]["online"], true);
        assert_eq!(data["default_profile"]["has_window"], true);
        assert_eq!(data["summary"]["usable_window"], true);
        assert_eq!(data["online"][0]["current"], true);
        assert!(
            default_offline_warning(&[profile("online", Some(true))], Some("online")).is_none()
        );
        assert!(default_offline_warning(&[profile("online", Some(true))], Some("stale")).is_some());
    }
}

//! The update check, as in the other apps: asks GitHub for the newest release
//! and says what every version since this one brought. Installing it is up to
//! the user: [`install_update`] on Windows and macOS, or the download page,
//! whose address is fixed here.

use std::time::Duration;

use serde::Serialize;
use serde_json::Value;
use tauri::AppHandle;
use tauri_plugin_opener::OpenerExt;

const RELEASES: &str = "https://api.github.com/repos/michi-121/quickspace";
const DOWNLOAD_PAGE: &str = "https://404canvas.ch/projects/quickspace";

const CAN_INSTALL: bool = cfg!(any(windows, target_os = "macos"));

/// The most versions and characters per version listed before an update.
const MISSED_MAX: usize = 10;
const NOTES_MAX_CHARS: usize = 8000;

#[derive(Serialize, Debug, PartialEq)]
pub struct ReleaseNotes {
    version: String,
    notes: String,
}

#[derive(Serialize, Debug)]
pub struct UpdateInfo {
    latest: String,
    newer: bool,
    /// Whether this system can install it from here (not Linux, where the
    /// package came from a package manager or a file).
    installs: bool,
    /// Every version the update brings, newest first.
    missed: Vec<ReleaseNotes>,
}

fn parse_version(v: &str) -> Option<(u64, u64, u64)> {
    let mut parts = v.split('.').map(|p| p.parse::<u64>().ok());
    let version = (parts.next()??, parts.next()??, parts.next()??);
    parts.next().is_none().then_some(version)
}

/// A published release's version and notes; `None` for drafts, pre-releases
/// and tags that are no version.
fn release(body: &Value) -> Option<ReleaseNotes> {
    if body["draft"].as_bool() == Some(true) || body["prerelease"].as_bool() == Some(true) {
        return None;
    }
    let version = body["tag_name"].as_str()?.trim().trim_start_matches('v');
    parse_version(version)?;
    Some(ReleaseNotes {
        version: version.to_string(),
        notes: body["body"]
            .as_str()
            .unwrap_or_default()
            .chars()
            .take(NOTES_MAX_CHARS)
            .collect(),
    })
}

/// The releases after `current` up to and including `latest`, newest first.
fn missed(list: &Value, current: &str, latest: &str) -> Vec<ReleaseNotes> {
    let (Some(from), Some(to)) = (parse_version(current), parse_version(latest)) else {
        return Vec::new();
    };
    let mut found: Vec<_> = list
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(release)
        .filter_map(|r| Some((parse_version(&r.version)?, r)))
        .filter(|(v, _)| *v > from && *v <= to)
        .collect();
    found.sort_by(|a, b| b.0.cmp(&a.0));
    found.into_iter().map(|(_, r)| r).take(MISSED_MAX).collect()
}

fn get(agent: &ureq::Agent, url: &str) -> Result<Value, String> {
    let mut response = agent
        .get(url)
        .header("Accept", "application/vnd.github+json")
        .call()
        .map_err(|_| "Could not reach GitHub.".to_string())?;
    match response.status().as_u16() {
        200 => {}
        404 => return Err("GitHub shows no public release of QuickSpace.".into()),
        status => return Err(format!("GitHub answered {status}. Try again later.")),
    }
    let text = response
        .body_mut()
        .read_to_string()
        .map_err(|_| "Could not reach GitHub.".to_string())?;
    serde_json::from_str(&text).map_err(|_| "GitHub gave an unexpected answer.".into())
}

fn check(base: &str, current: &str) -> Result<UpdateInfo, String> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(10)))
        .http_status_as_error(false)
        .user_agent("QuickSpace")
        .build()
        .into();
    let newest = release(&get(&agent, &format!("{base}/releases/latest"))?)
        .ok_or("GitHub gave an unexpected answer.")?;
    let latest = newest.version.clone();
    let newer = parse_version(&latest) > parse_version(current);
    let mut list = Vec::new();
    if newer {
        // Best effort: without the list, the newest release's notes still show.
        if let Ok(all) = get(&agent, &format!("{base}/releases?per_page=20")) {
            list = missed(&all, current, &latest);
        }
        if list.is_empty() {
            list.push(newest);
        }
    }
    Ok(UpdateInfo {
        latest,
        newer,
        installs: CAN_INSTALL,
        missed: list,
    })
}

#[tauri::command]
pub async fn check_update() -> Result<UpdateInfo, String> {
    tauri::async_runtime::spawn_blocking(|| check(RELEASES, env!("CARGO_PKG_VERSION")))
        .await
        .map_err(|e| e.to_string())?
}

/// How much of the download is there, in percent; -1 while its size is unknown.
#[cfg(any(windows, target_os = "macos"))]
fn percent(done: u64, total: Option<u64>) -> i64 {
    match total {
        Some(total) if total > 0 => (done.min(total) * 100 / total) as i64,
        _ => -1,
    }
}

/// Downloads the newest release, checks its signature against the key built into
/// this app (tauri.conf.json, plugins.updater.pubkey), installs it and restarts.
/// Anything not signed with the release key is refused. Progress goes out as
/// "update-progress". Only returns when it failed.
#[cfg(any(windows, target_os = "macos"))]
#[tauri::command]
pub async fn install_update(app: AppHandle) -> Result<(), String> {
    use tauri::Emitter;
    use tauri_plugin_updater::UpdaterExt;
    let update = app
        .updater()
        .map_err(|e| e.to_string())?
        .check()
        .await
        .map_err(|e| format!("Couldn't get the update: {e}"))?
        .ok_or("There is no newer version to install.")?;
    let mut done = 0;
    let progress = app.clone();
    update
        .download_and_install(
            move |chunk, total| {
                done += chunk as u64;
                let _ = progress.emit("update-progress", percent(done, total));
            },
            || {},
        )
        .await
        .map_err(|e| format!("Couldn't install the update: {e}"))?;
    app.restart()
}

#[cfg(not(any(windows, target_os = "macos")))]
#[tauri::command]
pub async fn install_update() -> Result<(), String> {
    Err("Update QuickSpace the way you installed it.".into())
}

#[tauri::command]
pub fn open_download_page(app: AppHandle) -> Result<(), String> {
    app.opener()
        .open_url(DOWNLOAD_PAGE, None::<&str>)
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::{Read, Write};

    /// A GitHub that gives these answers, one per request.
    fn github(answers: Vec<(u16, Value)>) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for (status, body) in answers {
                let (mut stream, _) = listener.accept().unwrap();
                let _ = stream.read(&mut [0; 4096]);
                let body = body.to_string();
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        base
    }

    #[test]
    fn an_update_lists_every_version_it_brings_newest_first() {
        let list = json!([
            { "tag_name": "v1.3.0", "body": "three" },
            { "tag_name": "v1.5.0-rc", "body": "no version" },
            { "tag_name": "v1.4.0", "body": "four" },
            { "tag_name": "v1.3.5", "body": "x", "draft": true },
            { "tag_name": "v1.3.6", "body": "x", "prerelease": true },
            { "tag_name": "v1.1.0", "body": "this one" },
            { "tag_name": "v1.10.0", "body": "after the latest" },
        ]);
        let base = github(vec![
            (200, json!({ "tag_name": "v1.4.0", "body": "four" })),
            (200, list),
        ]);
        let found = check(&base, "1.1.0").unwrap();
        assert!(found.newer);
        let versions: Vec<_> = found.missed.iter().map(|r| r.version.as_str()).collect();
        assert_eq!(versions, ["1.4.0", "1.3.0"]);
    }

    #[test]
    fn the_newest_notes_show_without_the_list() {
        let base = github(vec![
            (200, json!({ "tag_name": "v1.10.0", "body": "ten" })),
            (403, json!({})),
        ]);
        let found = check(&base, "1.9.0").unwrap();
        assert!(found.newer);
        assert_eq!(found.missed[0].notes, "ten");
    }

    #[test]
    fn the_same_or_an_older_release_is_no_update() {
        for tag in ["v1.1.0", "v1.0.9"] {
            let base = github(vec![(200, json!({ "tag_name": tag, "body": "" }))]);
            let found = check(&base, "1.1.0").unwrap();
            assert!(!found.newer && found.missed.is_empty());
        }
    }

    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn progress_is_a_percentage_or_unknown() {
        assert_eq!(percent(50, Some(200)), 25);
        assert_eq!(percent(300, Some(200)), 100);
        assert_eq!(percent(5, None), -1);
        assert_eq!(percent(5, Some(0)), -1);
    }

    #[test]
    fn failures_say_what_is_wrong() {
        let hidden = github(vec![(404, json!({ "message": "Not Found" }))]);
        assert!(
            check(&hidden, "1.0.0")
                .unwrap_err()
                .contains("no public release")
        );
        let limited = github(vec![(403, json!({}))]);
        assert!(check(&limited, "1.0.0").unwrap_err().contains("403"));
        let odd = github(vec![(200, json!({ "tag_name": "nightly" }))]);
        assert!(check(&odd, "1.0.0").unwrap_err().contains("unexpected"));
        assert!(
            check("http://127.0.0.1:1", "1.0.0")
                .unwrap_err()
                .contains("reach")
        );
    }
}

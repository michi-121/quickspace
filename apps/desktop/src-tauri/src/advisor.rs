//! The cleanup advisor's side of the desktop app: the OpenRouter key, the
//! settings, and the commands that run an analysis.
//!
//! Everything that touches the key lives here, in Rust. The webview hands the
//! key over once, when the user types it, and never gets it back: it can ask
//! whether one is saved and see its last four characters. The webview's CSP
//! doesn't allow network access at all, so OpenRouter is only ever reached
//! from this process.
//!
//! Like `delete_to_trash`, the commands that act on scanned items take node
//! ids. The model answers in candidate ids that [`qs_advisor`] maps back to
//! nodes, so nothing it writes can name a path.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use qs_advisor::{Advice, Client, Digest, ModelInfo, Options, Usage};
use qs_model::Tree;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager, State};

use crate::Session;

const KEY_SERVICE: &str = "dev.quickspace.desktop";
const KEY_USER: &str = "openrouter-api-key";

/// What is kept between launches, apart from the key.
#[derive(Serialize, Deserialize, Default, Clone, Debug, PartialEq)]
#[serde(default)]
struct Settings {
    /// `None` means the default model.
    model: Option<String>,
    /// The user has seen what an analysis sends and agreed to it.
    consented: bool,
}

impl Settings {
    fn model(&self) -> &str {
        self.model.as_deref().unwrap_or(qs_advisor::DEFAULT_MODEL)
    }
}

fn settings_path(app: &AppHandle) -> Result<PathBuf, String> {
    let dir = app.path().app_config_dir().map_err(|e| e.to_string())?;
    Ok(dir.join("advisor.json"))
}

/// A missing or unreadable file is the defaults: settings must never stop the
/// app from working.
fn load_settings(path: &Path) -> Settings {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

/// Written to a neighbour first and renamed over, so a crash can't leave half
/// a file.
fn save_settings(path: &Path, settings: &Settings) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(
        &tmp,
        serde_json::to_vec_pretty(settings).map_err(io::Error::other)?,
    )?;
    std::fs::rename(&tmp, path)
}

fn storage_name() -> &'static str {
    if cfg!(windows) {
        "Windows Credential Manager"
    } else if cfg!(target_os = "macos") {
        "the macOS Keychain"
    } else {
        "the system keyring"
    }
}

fn entry() -> Result<keyring::Entry, String> {
    keyring::Entry::new(KEY_SERVICE, KEY_USER)
        .map_err(|e| format!("Couldn't use {}: {e}", storage_name()))
}

fn stored_key() -> Result<Option<String>, String> {
    match entry()?.get_password() {
        Ok(key) => Ok(Some(key)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(e) => Err(format!(
            "Couldn't read the key from {}: {e}",
            storage_name()
        )),
    }
}

/// A key as a person pastes it: trimmed, and checked for what can't be part of
/// one (spaces and line breaks inside, control characters), which would
/// otherwise surface as an unreadable HTTP error.
fn clean_key(raw: &str) -> Result<String, String> {
    let key = raw.trim();
    if key.is_empty() {
        return Err("Paste your OpenRouter API key first.".into());
    }
    if key.len() > 512 || !key.bytes().all(|b| (0x21..=0x7e).contains(&b)) {
        return Err("That doesn't look like an API key: it has spaces, line breaks or other characters a key never contains.".into());
    }
    Ok(key.to_string())
}

fn hint(key: &str) -> String {
    let tail: String = key
        .chars()
        .rev()
        .take(4)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    format!("…{tail}")
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(work)
        .await
        .map_err(|e| e.to_string())?
}

#[derive(Default)]
pub struct Advisor {
    /// Bumped by every analysis and by cancel; a run whose number is stale
    /// when it finishes is discarded.
    seq: AtomicU64,
    models: Mutex<Option<Vec<ModelInfo>>>,
}

#[derive(Serialize)]
pub struct SettingsView {
    has_key: bool,
    key_hint: Option<String>,
    /// Where the key is kept, for the settings text.
    storage: &'static str,
    model: String,
    default_model: &'static str,
    consented: bool,
}

#[tauri::command]
pub async fn advisor_settings(app: AppHandle) -> Result<SettingsView, String> {
    let path = settings_path(&app)?;
    blocking(move || {
        let settings = load_settings(&path);
        let key = stored_key()?;
        Ok(SettingsView {
            has_key: key.is_some(),
            key_hint: key.as_deref().map(hint),
            storage: storage_name(),
            model: settings.model().to_string(),
            default_model: qs_advisor::DEFAULT_MODEL,
            consented: settings.consented,
        })
    })
    .await
}

#[derive(Deserialize)]
pub struct SettingsUpdate {
    /// An empty string returns to the default model.
    model: Option<String>,
    consented: Option<bool>,
}

#[tauri::command]
pub async fn advisor_save(app: AppHandle, update: SettingsUpdate) -> Result<(), String> {
    let path = settings_path(&app)?;
    blocking(move || {
        let mut settings = load_settings(&path);
        if let Some(model) = update.model {
            let model = model.trim();
            settings.model = (!model.is_empty() && model != qs_advisor::DEFAULT_MODEL)
                .then(|| model.to_string());
        }
        if let Some(consented) = update.consented {
            settings.consented = consented;
        }
        save_settings(&path, &settings).map_err(|e| format!("Couldn't save the settings: {e}"))
    })
    .await
}

/// What OpenRouter said about a key.
#[derive(Serialize)]
pub struct KeyCheck {
    /// OpenRouter answered and accepted the key.
    verified: bool,
    label: Option<String>,
    /// Credits spent so far and the key's limit, in US dollars.
    usage: Option<f64>,
    limit: Option<f64>,
    is_free_tier: Option<bool>,
    /// Why it couldn't be verified, when it couldn't.
    note: Option<String>,
}

fn check(key: &str) -> Result<KeyCheck, qs_advisor::Error> {
    let info = Client::new(key).key_info()?;
    Ok(KeyCheck {
        verified: true,
        label: info.label,
        usage: info.usage,
        limit: info.limit,
        is_free_tier: info.is_free_tier,
        note: None,
    })
}

/// A key OpenRouter rejects is an error; one that couldn't be checked (no
/// network) is still usable, so it is reported as unverified.
fn unverified(e: &qs_advisor::Error) -> KeyCheck {
    KeyCheck {
        verified: false,
        label: None,
        usage: None,
        limit: None,
        is_free_tier: None,
        note: Some(e.to_string()),
    }
}

/// Checks the key with OpenRouter and saves it in the system's credential
/// store. A key OpenRouter rejects is not saved.
#[tauri::command]
pub async fn advisor_set_key(key: String) -> Result<KeyCheck, String> {
    let key = clean_key(&key)?;
    blocking(move || {
        let result = match check(&key) {
            Ok(ok) => ok,
            Err(e) if e.is_network() => unverified(&e),
            Err(e) => return Err(e.to_string()),
        };
        entry()?
            .set_password(&key)
            .map_err(|e| format!("Couldn't save the key in {}: {e}", storage_name()))?;
        Ok(result)
    })
    .await
}

#[tauri::command]
pub async fn advisor_check_key() -> Result<KeyCheck, String> {
    blocking(|| {
        let key = stored_key()?.ok_or("No API key is saved.")?;
        match check(&key) {
            Ok(ok) => Ok(ok),
            Err(e) if e.is_network() => Ok(unverified(&e)),
            Err(e) => Err(e.to_string()),
        }
    })
    .await
}

#[tauri::command]
pub async fn advisor_clear_key() -> Result<(), String> {
    blocking(|| match entry()?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(e) => Err(format!(
            "Couldn't remove the key from {}: {e}",
            storage_name()
        )),
    })
    .await
}

/// Models that can return a structured answer, fetched once per session
/// unless `refresh`. Needs no key, so the picker works before one is saved.
#[tauri::command]
pub async fn advisor_models(
    refresh: bool,
    advisor: State<'_, Advisor>,
) -> Result<Vec<ModelInfo>, String> {
    if !refresh {
        let cached = advisor.models.lock().unwrap().clone();
        if let Some(models) = cached {
            return Ok(models);
        }
    }
    let models = blocking(|| Client::new("").models().map_err(|e| e.to_string())).await?;
    *advisor.models.lock().unwrap() = Some(models.clone());
    Ok(models)
}

fn scanned_tree(session: &Session) -> Result<(Arc<RwLock<Tree>>, u64), String> {
    let inner = session.0.lock().unwrap();
    let tree = inner.tree.clone().ok_or("Scan a folder first.")?;
    Ok((tree, inner.generation))
}

fn digest_of(tree: &RwLock<Tree>) -> Digest {
    let options = Options {
        user_names: qs_advisor::current_user_names(),
        ..Options::default()
    };
    Digest::build(&tree.read().unwrap(), &options)
}

#[derive(Serialize)]
pub struct Preview {
    /// Exactly the text an analysis sends as its message.
    payload: String,
    candidates: usize,
    /// A rough guess, four characters to a token.
    approx_tokens: usize,
    model: String,
}

/// What an analysis would send, without sending it. Backs the consent dialog.
#[tauri::command]
pub async fn advisor_preview(
    app: AppHandle,
    session: State<'_, Session>,
) -> Result<Preview, String> {
    let (tree, _) = scanned_tree(&session)?;
    let path = settings_path(&app)?;
    blocking(move || {
        let digest = digest_of(&tree);
        let payload = digest.payload();
        Ok(Preview {
            approx_tokens: payload.len() / 4,
            candidates: digest.candidates.len(),
            model: load_settings(&path).model().to_string(),
            payload,
        })
    })
    .await
}

#[derive(Serialize)]
pub struct Analysis {
    #[serde(flatten)]
    advice: Advice,
    /// The model that answered.
    model: String,
    usage: Option<Usage>,
    /// How many items the model was shown.
    candidates: usize,
}

/// Runs an analysis of the finished scan. Resolves with "cancelled" if
/// cancelled or superseded, or if a new scan replaced the tree meanwhile.
#[tauri::command]
pub async fn advisor_analyze(
    app: AppHandle,
    model: Option<String>,
    session: State<'_, Session>,
    advisor: State<'_, Advisor>,
) -> Result<Analysis, String> {
    let (tree, generation) = scanned_tree(&session)?;
    let settings = load_settings(&settings_path(&app)?);
    if !settings.consented {
        return Err("Confirm what will be sent before the first analysis.".into());
    }
    let ticket = advisor.seq.fetch_add(1, Ordering::SeqCst) + 1;
    let model = model
        .filter(|m| !m.trim().is_empty())
        .unwrap_or_else(|| settings.model().to_string());

    let result = blocking(move || {
        let key = stored_key()?.ok_or("Add your OpenRouter API key in Settings first.")?;
        let digest = digest_of(&tree);
        qs_advisor::analyze(&Client::new(&key), &digest, &model).map_err(|e| e.to_string())
    })
    .await?;

    let still_current = advisor.seq.load(Ordering::SeqCst) == ticket
        && session.0.lock().unwrap().generation == generation;
    if !still_current {
        return Err("cancelled".into());
    }
    Ok(Analysis {
        advice: result.advice,
        model: result.model,
        usage: result.usage,
        candidates: result.candidates,
    })
}

/// Stops waiting for the running analysis. The request itself can't be
/// recalled, so OpenRouter may still bill it; only the answer is dropped.
#[tauri::command]
pub fn advisor_cancel(advisor: State<'_, Advisor>) {
    advisor.seq.fetch_add(1, Ordering::SeqCst);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("qs-advisor-test-{}-{name}", std::process::id()))
    }

    #[test]
    fn settings_survive_a_round_trip() {
        let path = temp("roundtrip").join("advisor.json");
        let s = Settings {
            model: Some("a/b".into()),
            consented: true,
        };
        save_settings(&path, &s).unwrap();
        assert_eq!(load_settings(&path), s);
        // Saving again replaces the file.
        save_settings(&path, &Settings::default()).unwrap();
        assert_eq!(load_settings(&path), Settings::default());
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn missing_or_damaged_settings_are_the_defaults() {
        assert_eq!(
            load_settings(&temp("nope").join("advisor.json")),
            Settings::default()
        );
        let path = temp("garbage");
        std::fs::write(&path, "{ not json").unwrap();
        assert_eq!(load_settings(&path), Settings::default());
        // A file from a newer version with extra fields still loads, and so
        // does one written when the privacy toggle existed: the field is
        // ignored and dropped on the next save.
        std::fs::write(
            &path,
            r#"{"consented":true,"allow_data_collection":true,"future":1}"#,
        )
        .unwrap();
        assert!(load_settings(&path).consented);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn keys_are_trimmed_and_checked() {
        assert_eq!(
            clean_key("  sk-or-v1-abc123\r\n").unwrap(),
            "sk-or-v1-abc123"
        );
        assert!(clean_key("   ").is_err());
        assert!(
            clean_key("sk-or v1").is_err(),
            "an inner space is a paste error"
        );
        assert!(clean_key("sk-or-v1-\nabc").is_err());
        assert!(clean_key("sk-or-vé").is_err());
        assert!(clean_key(&"k".repeat(600)).is_err());
    }

    #[test]
    fn the_hint_shows_only_the_last_four() {
        assert_eq!(hint("sk-or-v1-abcdef1234"), "…1234");
        assert_eq!(hint("ab"), "…ab");
    }

    /// The frontend (`Analysis` and `Recommendation` in `ipc.ts`) reads these
    /// names; renaming one here without renaming it there fails silently.
    #[test]
    fn the_analysis_has_the_shape_the_frontend_reads() {
        use qs_advisor::{Action, Category, Confidence, Recommendation, Risk};
        let out = Analysis {
            advice: Advice {
                summary: "s".into(),
                recommendations: vec![Recommendation {
                    node: 7,
                    parent: 3,
                    name: "Temp".into(),
                    path: r"C:\Temp".into(),
                    kind: 1,
                    size: 10,
                    items: 2,
                    age_days: None,
                    title: "t".into(),
                    reason: "r".into(),
                    impact: "i".into(),
                    how_to: None,
                    category: Category::BuildOrDependencies,
                    action: Action::MoveOrArchive,
                    risk: Risk::Low,
                    confidence: Confidence::Medium,
                    protected: false,
                }],
                tips: vec![],
                reclaimable_bytes: 10,
            },
            model: "m".into(),
            usage: Some(Usage {
                prompt_tokens: 1,
                completion_tokens: 2,
                cost: Some(0.5),
            }),
            candidates: 9,
        };
        let v = serde_json::to_value(&out).unwrap();
        for key in [
            "summary",
            "recommendations",
            "tips",
            "reclaimable_bytes",
            "model",
            "usage",
            "candidates",
        ] {
            assert!(v.get(key).is_some(), "missing {key}");
        }
        let rec = &v["recommendations"][0];
        for key in [
            "node",
            "parent",
            "name",
            "path",
            "kind",
            "size",
            "items",
            "age_days",
            "title",
            "reason",
            "impact",
            "how_to",
            "category",
            "action",
            "risk",
            "confidence",
            "protected",
        ] {
            assert!(rec.get(key).is_some(), "missing recommendation.{key}");
        }
        // Enums are the snake_case words the frontend's unions spell.
        assert_eq!(rec["category"], "build_or_dependencies");
        assert_eq!(rec["action"], "move_or_archive");
        assert_eq!(rec["risk"], "low");
        assert_eq!(rec["confidence"], "medium");
        assert_eq!(v["usage"]["cost"], 0.5);
    }

    /// Talks to the real credential store, so it isn't part of a normal run:
    /// `cargo test -p quickspace -- --ignored keyring`.
    #[test]
    #[ignore = "uses the system credential store"]
    fn keyring_round_trip() {
        let user = format!("test-{}", std::process::id());
        let entry = keyring::Entry::new("dev.quickspace.desktop.test", &user).unwrap();
        assert!(matches!(entry.get_password(), Err(keyring::Error::NoEntry)));
        entry.set_password("sk-or-v1-test").unwrap();
        assert_eq!(entry.get_password().unwrap(), "sk-or-v1-test");
        entry.delete_credential().unwrap();
        assert!(matches!(entry.get_password(), Err(keyring::Error::NoEntry)));
    }
}

//! The cleanup advisor's side of the desktop app: the OpenRouter key, the
//! settings (the app's few others are in the same file), and the commands that run an analysis, with a model on OpenRouter
//! or with the user's own Claude Code ([`crate::claude`]).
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
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use qs_advisor::{Advice, Client, Digest, ModelInfo, Options, Usage};
use qs_model::Tree;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager, State, Theme, WebviewWindow};

use crate::{Session, claude};

const KEY_SERVICE: &str = "dev.quickspace.desktop";
const KEY_USER: &str = "openrouter-api-key";

/// Who answers.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    OpenRouter,
    /// Claude Code on this computer, with the user's own subscription.
    Claude,
}

/// Light or dark, or whatever the system is.
#[derive(Serialize, Deserialize, Default, Clone, Copy, Debug, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Look {
    #[default]
    System,
    Light,
    Dark,
}

impl Look {
    /// `None` follows the system.
    pub fn theme(self) -> Option<Theme> {
        match self {
            Look::System => None,
            Look::Light => Some(Theme::Light),
            Look::Dark => Some(Theme::Dark),
        }
    }
}

/// How the treemap is coloured when the app starts (`ColorMode` in
/// `renderer.ts`).
#[derive(Serialize, Deserialize, Default, Clone, Copy, Debug, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Colours {
    #[default]
    Branch,
    Size,
    Type,
}

/// How many folders deep the treemap draws when the app starts.
const DETAIL: std::ops::RangeInclusive<u32> = 1..=10;
const DEFAULT_DETAIL: u32 = 3;

/// What is kept between launches, apart from the key.
#[derive(Serialize, Deserialize, Default, Clone, Debug, PartialEq)]
#[serde(default)]
struct Settings {
    look: Look,
    colours: Colours,
    detail: Option<u32>,
    /// Scan `last_scan` again when the app starts.
    rescan: bool,
    /// Only kept while `rescan` is on.
    last_scan: Option<String>,
    /// Look for a newer version by itself; `None` means yes.
    check_updates: Option<bool>,
    /// `None` means the default model.
    model: Option<String>,
    /// The user has seen what an analysis sends to OpenRouter and agreed to it.
    consented: bool,
    /// `None` until the user picks one: OpenRouter if a key is saved,
    /// otherwise Claude Code if it is there.
    source: Option<Source>,
    /// The same agreement for Claude: another company gets the text.
    claude_consented: bool,
    /// One of [`claude::MODELS`]; `None` means the first.
    claude_model: Option<String>,
    /// Whether Claude Code may use the API settings in the environment, which
    /// can cost money. `None` until the user is asked.
    claude_env: Option<bool>,
    /// The version whose changes the user has seen ("What's new").
    last_seen_version: Option<String>,
}

impl Settings {
    fn claude_model(&self) -> &str {
        self.claude_model
            .as_deref()
            .filter(|m| claude::MODELS.contains(m))
            .unwrap_or(claude::MODELS[0])
    }

    fn detail(&self) -> u32 {
        self.detail
            .filter(|d| DETAIL.contains(d))
            .unwrap_or(DEFAULT_DETAIL)
    }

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

/// For the window, before its page is there to ask.
pub fn saved_look(app: &AppHandle) -> Look {
    settings_path(app).map_or(Look::System, |path| load_settings(&path).look)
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
    /// Ends the Claude run under way.
    stop_claude: Mutex<Arc<AtomicBool>>,
}

#[derive(Serialize)]
pub struct SettingsView {
    look: Look,
    colours: Colours,
    detail: u32,
    rescan: bool,
    last_scan: Option<String>,
    check_updates: bool,
    has_key: bool,
    key_hint: Option<String>,
    /// Where the key is kept, for the settings text.
    storage: &'static str,
    model: String,
    default_model: &'static str,
    consented: bool,
    source: Option<Source>,
    claude_consented: bool,
    claude_model: String,
    claude_models: &'static [&'static str],
    claude_env: Option<bool>,
    version: &'static str,
    /// Empty on a first start, which has nothing to compare with.
    last_seen_version: String,
}

/// Versions up to 0.3.0 didn't write down which one they were; their settings
/// file is the only trace of them.
const BEFORE_CHANGELOG: &str = "0.3.0";

#[tauri::command]
pub async fn advisor_settings(app: AppHandle) -> Result<SettingsView, String> {
    let path = settings_path(&app)?;
    blocking(move || {
        let settings = load_settings(&path);
        let last_seen_version = settings.last_seen_version.clone().unwrap_or_else(|| {
            let known = if path.exists() { BEFORE_CHANGELOG } else { "" };
            known.to_string()
        });
        let key = stored_key()?;
        Ok(SettingsView {
            look: settings.look,
            colours: settings.colours,
            detail: settings.detail(),
            rescan: settings.rescan,
            last_scan: settings.last_scan.clone(),
            check_updates: settings.check_updates.unwrap_or(true),
            has_key: key.is_some(),
            key_hint: key.as_deref().map(hint),
            storage: storage_name(),
            model: settings.model().to_string(),
            default_model: qs_advisor::DEFAULT_MODEL,
            consented: settings.consented,
            source: settings.source,
            claude_consented: settings.claude_consented,
            claude_model: settings.claude_model().to_string(),
            claude_models: claude::MODELS,
            claude_env: settings.claude_env,
            version: env!("CARGO_PKG_VERSION"),
            last_seen_version,
        })
    })
    .await
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct SettingsUpdate {
    look: Option<Look>,
    colours: Option<Colours>,
    detail: Option<u32>,
    rescan: Option<bool>,
    last_scan: Option<String>,
    check_updates: Option<bool>,
    /// An empty string returns to the default model.
    model: Option<String>,
    consented: Option<bool>,
    source: Option<Source>,
    claude_consented: Option<bool>,
    claude_model: Option<String>,
    claude_env: Option<bool>,
    last_seen_version: Option<String>,
}

impl Settings {
    fn set_general(&mut self, update: &SettingsUpdate) {
        self.look = update.look.unwrap_or(self.look);
        self.colours = update.colours.unwrap_or(self.colours);
        self.detail = update.detail.filter(|d| DETAIL.contains(d)).or(self.detail);
        self.rescan = update.rescan.unwrap_or(self.rescan);
        self.check_updates = update.check_updates.or(self.check_updates);
        self.last_scan = match self.rescan {
            true => update.last_scan.clone().or(self.last_scan.take()),
            false => None,
        };
    }
}

/// Two saves at once would each write the file without the other's change.
static SAVING: Mutex<()> = Mutex::new(());

#[tauri::command]
pub async fn advisor_save(
    app: AppHandle,
    window: WebviewWindow,
    update: SettingsUpdate,
) -> Result<(), String> {
    let path = settings_path(&app)?;
    let look = update.look;
    blocking(move || {
        let _one_at_a_time = SAVING.lock().unwrap_or_else(|e| e.into_inner());
        let mut settings = load_settings(&path);
        settings.set_general(&update);
        if let Some(model) = update.model {
            let model = model.trim();
            settings.model = (!model.is_empty() && model != qs_advisor::DEFAULT_MODEL)
                .then(|| model.to_string());
        }
        if let Some(consented) = update.consented {
            settings.consented = consented;
        }
        if let Some(consented) = update.claude_consented {
            settings.claude_consented = consented;
        }
        if let Some(model) = update.claude_model {
            if !claude::MODELS.contains(&model.as_str()) {
                return Err("That model name is not valid.".into());
            }
            settings.claude_model = Some(model);
        }
        settings.source = update.source.or(settings.source);
        settings.claude_env = update.claude_env.or(settings.claude_env);
        settings.last_seen_version = update.last_seen_version.or(settings.last_seen_version);
        save_settings(&path, &settings).map_err(|e| format!("Couldn't save the settings: {e}"))
    })
    .await?;
    // The page follows by itself: its colours ask for the window's theme.
    if let Some(look) = look {
        window.set_theme(look.theme()).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Whether Claude Code is here, new enough and signed in. Costs no tokens, but
/// starts it twice, so it takes a second or two.
#[tauri::command]
pub async fn advisor_claude_status(app: AppHandle) -> Result<claude::Status, String> {
    let path = settings_path(&app)?;
    blocking(move || Ok(claude::status(load_settings(&path).claude_env))).await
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
    source: Source,
    session: State<'_, Session>,
) -> Result<Preview, String> {
    let (tree, _) = scanned_tree(&session)?;
    let path = settings_path(&app)?;
    blocking(move || {
        let digest = digest_of(&tree);
        let payload = digest.payload();
        let settings = load_settings(&path);
        Ok(Preview {
            approx_tokens: payload.len() / 4,
            candidates: digest.candidates.len(),
            model: match source {
                Source::OpenRouter => settings.model().to_string(),
                Source::Claude => settings.claude_model().to_string(),
            },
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
    source: Source,
    usage: Option<Usage>,
    /// How many items the model was shown.
    candidates: usize,
    /// The answer was cut off; these are the recommendations it had finished.
    partial: bool,
}

/// Runs an analysis of the finished scan. Resolves with "cancelled" if
/// cancelled or superseded, or if a new scan replaced the tree meanwhile.
#[tauri::command]
pub async fn advisor_analyze(
    app: AppHandle,
    source: Source,
    session: State<'_, Session>,
    advisor: State<'_, Advisor>,
) -> Result<Analysis, String> {
    let (tree, generation) = scanned_tree(&session)?;
    let settings = load_settings(&settings_path(&app)?);
    let consented = match source {
        Source::OpenRouter => settings.consented,
        Source::Claude => settings.claude_consented,
    };
    if !consented {
        return Err("Confirm what will be sent before the first analysis.".into());
    }
    let ticket = advisor.seq.fetch_add(1, Ordering::SeqCst) + 1;

    let result = match source {
        Source::OpenRouter => {
            let model = settings.model().to_string();
            // How much the model can write, and whether it can be told to
            // think less. Without the list the request still works.
            let info = advisor_models(false, advisor.clone())
                .await
                .ok()
                .and_then(|list| list.into_iter().find(|m| m.id == model));
            blocking(move || {
                let key = stored_key()?.ok_or("Add your OpenRouter API key in Settings first.")?;
                let digest = digest_of(&tree);
                qs_advisor::analyze(&Client::new(&key), &digest, &model, info.as_ref())
                    .map_err(|e| e.to_string())
            })
            .await?
        }
        Source::Claude => {
            let stop = Arc::new(AtomicBool::new(false));
            *advisor.stop_claude.lock().unwrap() = stop.clone();
            let work = app
                .path()
                .app_local_data_dir()
                .map_err(|e| e.to_string())?
                .join("claude");
            blocking(move || {
                ask_claude(
                    &work,
                    settings.claude_model(),
                    settings.claude_env,
                    &digest_of(&tree),
                    &stop,
                )
            })
            .await?
        }
    };

    let still_current = advisor.seq.load(Ordering::SeqCst) == ticket
        && session.0.lock().unwrap().generation == generation;
    if !still_current {
        return Err("cancelled".into());
    }
    Ok(Analysis {
        advice: result.advice,
        model: result.model,
        source,
        usage: result.usage,
        candidates: result.candidates,
        partial: result.partial,
    })
}

/// The same question to Claude Code. Its answer is held to the digest exactly
/// like one from OpenRouter.
fn ask_claude(
    work: &Path,
    model: &str,
    use_env: Option<bool>,
    digest: &Digest,
    stop: &AtomicBool,
) -> Result<qs_advisor::Analysis, String> {
    if digest.candidates.is_empty() {
        return Err(qs_advisor::Error::NothingToAdvise.to_string());
    }
    let question = claude::Question {
        system: qs_advisor::prompt::system_with_schema(),
        text: digest.payload(),
    };
    let answer = claude::ask(work, model, use_env, &question, stop)?;
    let advice = qs_advisor::response::parse(&answer.text, digest).map_err(|e| e.to_string())?;
    let usage =
        answer
            .input_tokens
            .zip(answer.output_tokens)
            .map(|(prompt_tokens, completion_tokens)| Usage {
                prompt_tokens,
                completion_tokens,
                // It comes out of the subscription, not a price per answer.
                cost: None,
            });
    Ok(qs_advisor::Analysis {
        advice,
        model: answer.model.unwrap_or_else(|| model.to_string()),
        usage,
        candidates: digest.candidates.len(),
        partial: false,
    })
}

/// Stops the running analysis. Claude Code is ended. A request to OpenRouter
/// can't be recalled and may still be billed; only its answer is dropped.
#[tauri::command]
pub fn advisor_cancel(advisor: State<'_, Advisor>) {
    advisor
        .stop_claude
        .lock()
        .unwrap()
        .store(true, Ordering::SeqCst);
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
            source: Some(Source::Claude),
            claude_env: Some(false),
            ..Settings::default()
        };
        save_settings(&path, &s).unwrap();
        assert_eq!(load_settings(&path), s);
        // Saving again replaces the file.
        save_settings(&path, &Settings::default()).unwrap();
        assert_eq!(load_settings(&path), Settings::default());
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn general_settings_change_one_at_a_time() {
        let mut s = Settings::default();
        assert_eq!((s.look, s.detail(), s.rescan), (Look::System, 3, false));
        let update = |json: &str| serde_json::from_str::<SettingsUpdate>(json).unwrap();
        s.set_general(&update(r#"{"look":"dark","colours":"type","detail":5}"#));
        s.set_general(&update(r#"{"detail":99}"#));
        assert_eq!(
            (s.look, s.colours, s.detail()),
            (Look::Dark, Colours::Type, 5)
        );
        // Where the user scanned is only written down if they asked for it.
        s.set_general(&update(r#"{"last_scan":"D:\\"}"#));
        assert_eq!(s.last_scan, None);
        s.set_general(&update(r#"{"rescan":true,"last_scan":"D:\\"}"#));
        s.set_general(&update(r#"{"consented":true}"#));
        assert_eq!(s.last_scan.as_deref(), Some("D:\\"));
        s.set_general(&update(r#"{"rescan":false}"#));
        assert_eq!(s.last_scan, None);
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
        let old = load_settings(&path);
        assert!(old.consented);
        // Agreeing to OpenRouter was not agreeing to Claude.
        assert!(!old.claude_consented && old.source.is_none());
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
            source: Source::OpenRouter,
            partial: false,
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
            "source",
            "partial",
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
        assert_eq!(v["source"], "open_router");
        assert_eq!(serde_json::to_value(Source::Claude).unwrap(), "claude");
        assert_eq!(rec["category"], "build_or_dependencies");
        assert_eq!(rec["action"], "move_or_archive");
        assert_eq!(rec["risk"], "low");
        assert_eq!(rec["confidence"], "medium");
        assert_eq!(v["usage"]["cost"], 0.5);
    }

    /// The real one, with an invented folder: uses a little of the
    /// subscription. `cargo test -p quickspace -- --ignored real_claude --nocapture`.
    #[test]
    #[ignore = "needs Claude Code, signed in"]
    fn real_claude_gives_advice() {
        let root = temp("claude-scan");
        for (name, mib) in [("app/node_modules/big/lib.js", 60), ("Temp/old.log", 40)] {
            let file = root.join(name);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, vec![b'x'; mib << 20]).unwrap();
        }
        let scan = qs_scan::scan(&root, &qs_scan::ScanOptions::default(), |_, _, _| {}).unwrap();
        let digest = Digest::build(&scan.tree, &Options::default());
        let work = temp("claude-work");
        let out = ask_claude(
            &work,
            "sonnet",
            Some(false),
            &digest,
            &AtomicBool::new(false),
        )
        .unwrap();
        println!("{} {:?} {:#?}", out.model, out.usage, out.advice);
        assert!(!out.advice.recommendations.is_empty() && !work.exists());
        std::fs::remove_dir_all(&root).unwrap();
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

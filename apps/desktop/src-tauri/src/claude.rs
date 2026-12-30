//! Cleanup advice from the user's own Claude Code instead of an OpenRouter
//! key: finding `claude`, starting it with fixed flags, and ending it with
//! everything it started. The process part is the same as Flashcards' and
//! Prep's `claude.rs`, plus a flag that ends a run early (`stop`).
//!
//! No argument ever holds text from the user or the UI: the digest goes in on
//! stdin, the system text through a file, and the model is one of a closed
//! list. Claude gets no tools and starts in an empty folder, so a file name
//! that reads like an instruction can at worst make bad advice, and that is
//! checked against the scan like any other model's.

use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::{Value as Json, json};

/// The version every flag was tried on. An older one may not know them all.
const MIN_VERSION: (u64, u64, u64) = (2, 1, 332);
/// With one of these set, Claude Code bills an API account, or talks to
/// another server, instead of using the subscription.
const API_ENV: &[&str] = &[
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_BASE_URL",
];
pub const MODELS: &[&str] = &["sonnet", "opus"];
const FALLBACK_MODEL: &str = "sonnet";
/// It says nothing until its answer is whole, so both limits are the same.
const LIMITS: Limits = Limits {
    stall: Duration::from_secs(300),
    total: Duration::from_secs(300),
    exit: Duration::from_secs(5),
};
const MAX_TEXT: usize = 1_000_000;

// ---- finding it ----------------------------------------------------------------

/// Where `claude` can be, best first. Only absolute
/// entries of PATH count: a relative one depends on the current folder.
fn places(home: Option<&Path>, appdata: Option<&Path>, path: Option<&OsStr>) -> Vec<PathBuf> {
    let name = if cfg!(windows) {
        "claude.exe"
    } else {
        "claude"
    };
    let mut found: Vec<PathBuf> = home
        .map(|h| h.join(".local").join("bin").join(name))
        .into_iter()
        .collect();
    if cfg!(not(windows)) {
        // A Mac app does not get the shell's PATH.
        found.extend(["/opt/homebrew/bin/claude", "/usr/local/bin/claude"].map(PathBuf::from));
    }
    let on_path = path
        .map(|p| std::env::split_paths(p).collect::<Vec<_>>())
        .unwrap_or_default();
    found.extend(
        on_path
            .into_iter()
            .filter(|dir| dir.is_absolute())
            .map(|dir| dir.join(name)),
    );
    if cfg!(windows) {
        found.extend(appdata.map(|dir| dir.join("npm").join("claude.cmd")));
    }
    found
}

fn find() -> Option<PathBuf> {
    let home =
        std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from);
    let appdata = std::env::var_os("APPDATA").map(PathBuf::from);
    places(
        home.as_deref(),
        appdata.as_deref(),
        std::env::var_os("PATH").as_deref(),
    )
    .into_iter()
    .find(|p| p.is_file())
}

/// "2.1.332 (Claude Code)"; None for any other program's answer.
fn parse_version(out: &str) -> Option<(u64, u64, u64)> {
    let number = out.trim().strip_suffix("(Claude Code)")?.trim();
    let mut parts = number.split('.').map(|p| p.parse::<u64>().ok());
    let version = (parts.next()??, parts.next()??, parts.next()??);
    parts.next().is_none().then_some(version)
}

/// The API settings in the environment, which Claude Code would use.
fn env_sign_in() -> Vec<&'static str> {
    API_ENV
        .iter()
        .copied()
        .filter(|name| std::env::var_os(name).is_some_and(|v| !v.is_empty()))
        .collect()
}

/// Whether Claude Code gets them. Nothing starts before the user has chosen:
/// using them could cost money, and leaving them out by itself would take
/// away a way to sign in.
fn use_env(choice: Option<bool>, found: &[&str]) -> Result<bool, String> {
    match choice {
        Some(choice) => Ok(choice),
        None if found.is_empty() => Ok(true),
        None => Err(format!(
            "This computer has API settings for Claude ({}). Choose in Settings whether to use them.",
            found.join(", ")
        )),
    }
}

const NOT_FOUND: &str = "Claude Code was not found on this computer.";

/// What Settings and the advice panel show.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Status {
    pub path: Option<String>,
    pub version: Option<String>,
    /// Found, is Claude Code, and new enough.
    pub usable: bool,
    /// None when it could not be asked.
    pub signed_in: Option<bool>,
    /// "claude.ai" for a subscription, "api_key" and others.
    pub auth_method: Option<String>,
    /// "pro", "max" …
    pub plan: Option<String>,
    /// The names of the API settings in the environment, never what is in them.
    pub env_names: Vec<&'static str>,
    pub problem: Option<String>,
}

/// Find it and ask it for its version. Err says what is wrong with it.
fn check_version(program: &Path) -> Result<String, String> {
    let done = run_short(
        command(program, &["--version".into()], false),
        "",
        Duration::from_secs(20),
    )
    .map_err(|e| format!("Claude Code could not be started: {e}"))?;
    let version = parse_version(&done).ok_or("That program is not Claude Code.")?;
    let text = format!("{}.{}.{}", version.0, version.1, version.2);
    if version < MIN_VERSION {
        let (a, b, c) = MIN_VERSION;
        return Err(format!(
            "Claude Code {text} is too old: QuickSpace needs {a}.{b}.{c}. Run \"claude update\" in a terminal."
        ));
    }
    Ok(text)
}

/// What `claude auth status` answers; null when it can't be asked.
fn auth_status(program: &Path, use_api_key: bool) -> Json {
    let args = ["auth", "status"].map(OsString::from);
    run_short(
        command(program, &args, use_api_key),
        "",
        Duration::from_secs(20),
    )
    .ok()
    .and_then(|done| serde_json::from_str(&done).ok())
    .unwrap_or_default()
}

/// Everything that can be found out without using tokens.
pub fn status(use_env: Option<bool>) -> Status {
    let Some(program) = find() else {
        return Status {
            problem: Some(NOT_FOUND.into()),
            ..Status::default()
        };
    };
    let path = Some(program.display().to_string());
    let version = match check_version(&program) {
        Ok(version) => version,
        Err(problem) => {
            return Status {
                path,
                problem: Some(problem),
                ..Status::default()
            };
        }
    };
    let auth = auth_status(&program, use_env.unwrap_or(true));
    // It also answers with the account's email and more, which stays here.
    let text = |key: &str| auth.get(key).and_then(Json::as_str).map(str::to_owned);
    Status {
        path,
        version: Some(version),
        usable: true,
        signed_in: auth.get("loggedIn").and_then(Json::as_bool),
        auth_method: text("authMethod"),
        plan: text("subscriptionType"),
        env_names: env_sign_in(),
        problem: None,
    }
}

// ---- one question ----------------------------------------------------------------

/// The instructions and the digest.
#[derive(Debug)]
pub struct Question {
    pub system: String,
    pub text: String,
}

impl Question {
    fn check(&self) -> Result<(), String> {
        if self.system.trim().is_empty() || self.text.trim().is_empty() {
            return Err("The request is empty.".into());
        }
        if self.system.len() > MAX_TEXT || self.text.len() > MAX_TEXT {
            return Err("That request is too large.".into());
        }
        Ok(())
    }

    /// The one line of stdin (`--input-format stream-json`).
    fn message(&self) -> String {
        let content = json!([{ "type": "text", "text": self.text }]);
        let message = json!({ "type": "user", "message": { "role": "user", "content": content } });
        format!("{message}\n")
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Answer {
    pub text: String,
    pub model: Option<String>,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
}

fn args(model: &str, system_file: &Path) -> Vec<OsString> {
    let mut args: Vec<OsString> = [
        "-p",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--verbose",
        "--model",
        model,
    ]
    .map(OsString::from)
    .into();
    // Falling back to the same model is an error.
    if model != FALLBACK_MODEL {
        args.extend(["--fallback-model", FALLBACK_MODEL].map(OsString::from));
    }
    args.extend(
        [
            "--effort",
            "low",
            "--no-session-persistence",
            "--permission-mode",
            "manual",
            "--permission-prompts",
            "none",
            "--restricted",
            "--tools",
            "",
            "--strict-mcp-config",
            "--system-prompt-file",
        ]
        .map(OsString::from),
    );
    args.push(system_file.into());
    args.extend(["--system-prompt-snapshot", "off"].map(OsString::from));
    args
}

const NOT_SIGNED_IN: &str =
    "Claude Code is not signed in. Open a terminal, run \"claude\" and type \"/login\".";

/// Reads the stream of one answer.
struct Watch {
    use_api_key: bool,
    model: Option<String>,
    api_error: Option<String>,
    finish: Option<Result<Answer, String>>,
}

impl Watch {
    fn new(use_api_key: bool) -> Self {
        Self {
            use_api_key,
            model: None,
            api_error: None,
            finish: None,
        }
    }

    /// Ok(true) once the answer is there. Err: this is not what was started.
    fn take(&mut self, event: &Json) -> Result<bool, String> {
        let str_of = |key: &str| event.get(key).and_then(Json::as_str).unwrap_or_default();
        let none = |key: &str| {
            event
                .get(key)
                .and_then(Json::as_array)
                .is_some_and(Vec::is_empty)
        };
        match (str_of("type"), str_of("subtype")) {
            ("system", "init") => {
                if !self.use_api_key && str_of("apiKeySource") == "ANTHROPIC_API_KEY" {
                    return Err("Claude Code wanted to use the API key you chose not to use, so it was stopped.".into());
                }
                if !none("tools") || !none("mcp_servers") {
                    return Err(
                        "Claude Code started with more than answering allowed, so it was stopped."
                            .into(),
                    );
                }
                self.model = Some(str_of("model").to_owned()).filter(|m| !m.is_empty());
            }
            ("assistant", _) => {
                if let Some(code) = event.get("error").and_then(Json::as_str) {
                    self.api_error = Some(code.to_owned());
                }
                // The fallback model may have answered instead.
                if let Some(m) = event
                    .pointer("/message/model")
                    .and_then(Json::as_str)
                    .filter(|m| !m.starts_with('<'))
                {
                    self.model = Some(m.to_owned());
                }
            }
            ("result", subtype) => {
                let text = str_of("result").to_owned();
                let failed = subtype != "success"
                    || event
                        .get("is_error")
                        .and_then(Json::as_bool)
                        .unwrap_or(false);
                let tokens = |key: &str| {
                    event
                        .pointer(&format!("/usage/{key}"))
                        .and_then(Json::as_u64)
                };
                self.finish = Some(if failed {
                    let errors = event
                        .get("errors")
                        .and_then(Json::as_array)
                        .map_or(&[][..], Vec::as_slice);
                    Err(errors
                        .iter()
                        .filter_map(Json::as_str)
                        .chain([text.as_str()])
                        .collect::<Vec<_>>()
                        .join(" "))
                } else {
                    Ok(Answer {
                        text,
                        model: self.model.clone(),
                        // Most of the input is written to or read from the cache.
                        input_tokens: [
                            "input_tokens",
                            "cache_creation_input_tokens",
                            "cache_read_input_tokens",
                        ]
                        .into_iter()
                        .filter_map(tokens)
                        .reduce(u64::saturating_add),
                        output_tokens: tokens("output_tokens"),
                    })
                });
                return Ok(true);
            }
            _ => {}
        }
        Ok(false)
    }

    fn outcome(self, ended: &Ended) -> Result<Answer, String> {
        match &ended.stop {
            Some(Stop::Refused(why)) => return Err(why.clone()),
            Some(Stop::Cancelled) => return Err("cancelled".into()),
            Some(Stop::Stalled | Stop::TimedOut) => {
                return Err("Claude took too long to answer.".into());
            }
            None => {}
        }
        let said = match self.finish {
            Some(Ok(answer)) => return Ok(answer),
            Some(Err(said)) if !said.trim().is_empty() => said,
            _ => ended.stderr.clone(),
        };
        let lower = said.to_lowercase();
        if self.api_error.as_deref() == Some("authentication_failed") || lower.contains("/login") {
            return Err(NOT_SIGNED_IN.into());
        }
        // Its own words say it best, such as when a usage limit is over.
        let brief: String = said
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(300)
            .collect();
        Err(if brief.is_empty() {
            "Claude Code stopped without an answer.".into()
        } else {
            format!("Claude Code: {brief}")
        })
    }
}

/// One answer at a time: they share a folder, and a second one would only be a
/// double click.
static BUSY: AtomicBool = AtomicBool::new(false);

struct Turn;

impl Turn {
    fn take() -> Result<Self, String> {
        if BUSY.swap(true, Ordering::SeqCst) {
            return Err(
                "Claude is still busy with the last analysis. Try again in a moment.".into(),
            );
        }
        Ok(Self)
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        BUSY.store(false, Ordering::SeqCst);
    }
}

/// Let Claude answer. `work` is a folder for this alone, gone afterwards.
/// Setting `stop` ends it, and the answer is then the error "cancelled".
pub fn ask(
    work: &Path,
    model: &str,
    use_env_choice: Option<bool>,
    q: &Question,
    stop: &AtomicBool,
) -> Result<Answer, String> {
    q.check()?;
    if !MODELS.contains(&model) {
        return Err("That model name is not valid.".into());
    }
    let _turn = Turn::take()?;
    let program = find().ok_or(NOT_FOUND)?;
    check_version(&program)?;
    let use_api_key = use_env(use_env_choice, &env_sign_in())?;

    // Claude's folder is empty: the text for it is beside it.
    let (folder, system_file) = (work.join("empty"), work.join("system.txt"));
    let _ = fs::remove_dir_all(work);
    fs::create_dir_all(&folder)
        .and_then(|()| fs::write(&system_file, &q.system))
        .map_err(|e| format!("Could not get a folder ready for Claude: {e}"))?;

    let mut cmd = command(&program, &args(model, &system_file), use_api_key);
    cmd.current_dir(&folder);
    let mut watch = Watch::new(use_api_key);
    let ended = run(
        cmd,
        &q.message(),
        &LIMITS,
        stop,
        |line| match serde_json::from_slice::<Json>(line) {
            Ok(event) => watch.take(&event),
            Err(_) => Ok(false),
        },
    );
    let _ = fs::remove_dir_all(work);
    watch.outcome(&ended.map_err(|e| format!("Claude Code could not be started: {e}"))?)
}

/// `claude` with these arguments, without the API settings if the user chose that.
fn command(program: &Path, args: &[OsString], use_api_key: bool) -> Command {
    let mut cmd = Command::new(program);
    cmd.args(args).env("DISABLE_AUTOUPDATER", "1");
    if !use_api_key {
        for name in API_ENV {
            cmd.env_remove(name);
        }
    }
    cmd
}

// ---- the process and what it starts -----------------------------------------------

/// A child process together with everything it starts. Ending it, or dropping
/// it, ends all of them. On Windows so does QuickSpace ending, however it ends.
struct Tree {
    child: Child,
    #[cfg(windows)]
    job: win::Job,
    #[cfg(unix)]
    reaped: bool,
}

impl Tree {
    fn spawn(cmd: &mut Command) -> io::Result<Self> {
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            let job = win::Job::new()?;
            // It starts stopped and runs on once it is in the job, so nothing
            // it starts can be outside.
            let mut child = cmd.creation_flags(win::CREATION_FLAGS).spawn()?;
            if let Err(e) = job.take_in(&child).and_then(|()| win::resume(child.id())) {
                let _ = child.kill();
                let _ = child.wait();
                return Err(e);
            }
            Ok(Self { child, job })
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            Ok(Self {
                child: cmd.process_group(0).spawn()?,
                reaped: false,
            })
        }
    }

    /// Its exit code (-1 when it was killed), or None while it runs.
    fn finished(&mut self) -> io::Result<Option<i32>> {
        let status = self.child.try_wait()?;
        #[cfg(unix)]
        if status.is_some() {
            self.reaped = true;
        }
        Ok(status.map(|s| s.code().unwrap_or(-1)))
    }

    fn kill(&mut self) {
        #[cfg(windows)]
        self.job.end();
        // Once it is reaped, its number may be another program's.
        #[cfg(unix)]
        if !self.reaped {
            // SAFETY: a plain system call on the group spawn() made.
            unsafe { libc::killpg(self.child.id() as i32, libc::SIGKILL) };
            self.reaped = true;
        }
        let _ = self.child.wait();
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        self.kill();
    }
}

#[cfg(windows)]
mod win {
    use std::io;
    use std::mem::{size_of, zeroed};
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::process::Child;
    use std::ptr::null;

    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
    };
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject, TerminateJobObject,
    };
    use windows_sys::Win32::System::Threading::{
        CREATE_NO_WINDOW, CREATE_SUSPENDED, OpenThread, ResumeThread, THREAD_SUSPEND_RESUME,
    };

    pub const CREATION_FLAGS: u32 = CREATE_NO_WINDOW | CREATE_SUSPENDED;

    fn ok(result: i32) -> io::Result<()> {
        if result == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    /// Closing its handle (Windows does when QuickSpace ends) ends what is in it.
    pub struct Job(OwnedHandle);

    impl Job {
        pub fn new() -> io::Result<Self> {
            // SAFETY: the handle is checked before it is owned, and `info` is
            // the struct this information class takes, with its size.
            unsafe {
                let handle = CreateJobObjectW(null(), null());
                if handle.is_null() {
                    return Err(io::Error::last_os_error());
                }
                let job = Self(OwnedHandle::from_raw_handle(handle));
                let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = zeroed();
                info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                ok(SetInformationJobObject(
                    handle,
                    JobObjectExtendedLimitInformation,
                    std::ptr::addr_of!(info).cast(),
                    size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                ))?;
                Ok(job)
            }
        }

        pub fn take_in(&self, child: &Child) -> io::Result<()> {
            // SAFETY: both handles are open.
            ok(unsafe { AssignProcessToJobObject(self.0.as_raw_handle(), child.as_raw_handle()) })
        }

        pub fn end(&self) {
            // SAFETY: the handle is open.
            unsafe { TerminateJobObject(self.0.as_raw_handle(), 1) };
        }
    }

    /// Let a process started with CREATE_SUSPENDED run. It has one thread.
    pub fn resume(pid: u32) -> io::Result<()> {
        // SAFETY: every handle is checked and closed, and `entry` has its size.
        unsafe {
            let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
            if snapshot == INVALID_HANDLE_VALUE {
                return Err(io::Error::last_os_error());
            }
            let snapshot = OwnedHandle::from_raw_handle(snapshot);
            let mut entry: THREADENTRY32 = zeroed();
            entry.dwSize = size_of::<THREADENTRY32>() as u32;
            let mut more = Thread32First(snapshot.as_raw_handle(), &mut entry);
            while more != 0 {
                if entry.th32OwnerProcessID == pid {
                    let thread = OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID);
                    if thread.is_null() {
                        return Err(io::Error::last_os_error());
                    }
                    let before = ResumeThread(thread);
                    let failed = io::Error::last_os_error();
                    CloseHandle(thread);
                    return if before == u32::MAX {
                        Err(failed)
                    } else {
                        Ok(())
                    };
                }
                more = Thread32Next(snapshot.as_raw_handle(), &mut entry);
            }
            Err(io::Error::other("the new process has no thread"))
        }
    }
}

// ---- running it ----------------------------------------------------------------

/// Why QuickSpace ended a process itself.
#[derive(Debug, Clone, PartialEq)]
enum Stop {
    /// Nothing came for too long.
    Stalled,
    TimedOut,
    /// The user no longer wants it.
    Cancelled,
    /// What it said is not what was started.
    Refused(String),
}

#[derive(Debug, Default, PartialEq)]
struct Ended {
    stop: Option<Stop>,
    code: Option<i32>,
    /// The start of what it wrote there.
    stderr: String,
}

struct Limits {
    stall: Duration,
    total: Duration,
    /// How long it may take to exit after its result.
    exit: Duration,
}

const TICK: Duration = Duration::from_millis(250);
/// The most one tick counts towards a limit. A computer that slept for hours
/// comes back with one very long tick, and that is not the run's fault.
const MAX_TICK: Duration = Duration::from_secs(5);
const MAX_STDERR: usize = 64 * 1024;

enum Out {
    Line(Vec<u8>),
    End,
}

/// Run `cmd` with `prompt` on stdin. Every line of stdout goes to `on_line`,
/// which says whether the run goes on: Ok(true) when that was its result, Err
/// to end it.
fn run(
    mut cmd: Command,
    prompt: &str,
    limits: &Limits,
    stop: &AtomicBool,
    mut on_line: impl FnMut(&[u8]) -> Result<bool, String>,
) -> io::Result<Ended> {
    let mut tree = Tree::spawn(&mut cmd)?;
    let stdin = tree.child.stdin.take();
    let prompt = prompt.to_owned();
    // On their own threads: a program that doesn't read its prompt, or fills
    // one pipe while we wait on the other, must not hang the run.
    thread::spawn(move || {
        if let Some(mut stdin) = stdin {
            let _ = stdin.write_all(prompt.as_bytes());
        }
    });
    let (send, lines) = mpsc::channel();
    let stdout = tree.child.stdout.take().expect("piped");
    thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        loop {
            let mut line = Vec::new();
            match reader.read_until(b'\n', &mut line) {
                Ok(n) if n > 0 => {
                    if send.send(Out::Line(line)).is_err() {
                        return;
                    }
                }
                _ => break,
            }
        }
        let _ = send.send(Out::End);
    });
    let (send_err, errors) = mpsc::channel();
    let stderr = tree.child.stderr.take().expect("piped");
    thread::spawn(move || {
        let mut stderr = stderr;
        let mut kept = Vec::new();
        let _ = (&mut stderr).take(MAX_STDERR as u64).read_to_end(&mut kept);
        let _ = send_err.send(String::from_utf8_lossy(&kept).into_owned());
        // The rest is thrown away, but read: a full pipe would block it.
        let _ = io::copy(&mut stderr, &mut io::sink());
    });

    let mut ended = Ended::default();
    let (mut quiet, mut total, mut closing) = (Duration::ZERO, Duration::ZERO, Duration::ZERO);
    let mut has_result = false;
    let mut open = true;
    let mut tick = Instant::now();
    loop {
        let got = if open {
            lines.recv_timeout(TICK)
        } else {
            thread::sleep(TICK);
            Err(RecvTimeoutError::Timeout)
        };
        let passed = tick.elapsed().min(MAX_TICK);
        tick = Instant::now();
        quiet += passed;
        total += passed;
        match got {
            Ok(Out::Line(line)) => {
                quiet = Duration::ZERO;
                match on_line(&line) {
                    Ok(result) => has_result |= result,
                    Err(why) => ended.stop = Some(Stop::Refused(why)),
                }
            }
            Ok(Out::End) | Err(RecvTimeoutError::Disconnected) => open = false,
            Err(RecvTimeoutError::Timeout) => {}
        }
        if ended.stop.is_none() && !has_result {
            if quiet > limits.stall {
                ended.stop = Some(Stop::Stalled);
            } else if total > limits.total {
                ended.stop = Some(Stop::TimedOut);
            }
        }
        if stop.load(Ordering::SeqCst) && !has_result {
            ended.stop = Some(Stop::Cancelled);
        }
        if ended.stop.is_some() {
            break;
        }
        if let Some(code) = tree.finished()? {
            ended.code = Some(code);
            // Something it started may still hold the pipe open; what it
            // wrote before it ended is all that counts.
            if !open {
                break;
            }
        }
        // Done, or gone: the rest has to follow soon.
        if has_result || ended.code.is_some() || !open {
            closing += passed;
            if closing > limits.exit {
                break;
            }
        }
    }
    tree.kill();
    ended.stderr = errors
        .recv_timeout(Duration::from_secs(2))
        .unwrap_or_default();
    Ok(ended)
}

/// Run something that answers soon, like `--version`.
fn run_short(cmd: Command, stdin: &str, limit: Duration) -> Result<String, String> {
    let mut stdout = Vec::new();
    let limits = Limits {
        stall: limit,
        total: limit,
        exit: Duration::from_secs(5),
    };
    let ended = run(cmd, stdin, &limits, &AtomicBool::new(false), |line| {
        stdout.extend_from_slice(line);
        if stdout.len() > 4 * 1024 * 1024 {
            Err("too much output".into())
        } else {
            Ok(false)
        }
    })
    .map_err(|e| e.to_string())?;
    match ended.stop {
        Some(Stop::Refused(why)) => Err(why),
        Some(_) => Err("it did not answer".into()),
        None => Ok(String::from_utf8_lossy(&stdout).into_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Temp(PathBuf);
    impl Temp {
        fn new(name: &str) -> Self {
            // A space and an umlaut, as a user's folder may have.
            let dir = std::env::temp_dir()
                .join(format!("quickspace claude ü {name} {}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn question() -> Question {
        Question {
            system: "Give advice.".into(),
            text: "{\n\"path\": \"C:\\\\Temp\"}".into(),
        }
    }

    #[test]
    fn only_claude_codes_own_version_answer_counts() {
        assert_eq!(
            parse_version("2.1.332 (Claude Code)\r\n"),
            Some((2, 1, 332))
        );
        assert_eq!(parse_version("2.1.332"), None);
        assert_eq!(parse_version("git version 2.50.1"), None);
        assert_eq!(parse_version(""), None);
    }

    #[test]
    fn it_is_looked_for_in_absolute_folders_only() {
        let root = std::env::temp_dir();
        let path = std::env::join_paths([root.join("bin"), PathBuf::from("relative")]).unwrap();
        let found = places(
            Some(&root.join("me")),
            Some(&root.join("appdata")),
            Some(&path),
        );
        assert!(found[0].starts_with(root.join("me").join(".local")));
        assert!(found.iter().any(|p| p.starts_with(root.join("bin"))));
        assert!(
            !found.iter().any(|p| p.starts_with("relative")),
            "{found:?}"
        );
    }

    #[test]
    fn it_gets_no_tools_and_no_text_in_its_arguments() {
        let list = |model| {
            args(model, Path::new("/s.txt"))
                .into_iter()
                .map(|a| a.into_string().unwrap())
                .collect::<Vec<_>>()
                .join("|")
        };
        assert_eq!(
            list("opus"),
            "-p|--input-format|stream-json|--output-format|stream-json|--verbose|--model|opus|--fallback-model|sonnet|\
             --effort|low|--no-session-persistence|--permission-mode|manual|--permission-prompts|none|--restricted|\
             --tools||--strict-mcp-config|--system-prompt-file|/s.txt|--system-prompt-snapshot|off"
        );
        assert!(!list("sonnet").contains("--fallback-model"));
    }

    #[test]
    fn api_settings_are_only_used_when_chosen() {
        let removed = |use_api_key| {
            let cmd = command(Path::new("claude"), &[], use_api_key);
            cmd.get_envs().filter(|(_, v)| v.is_none()).count()
        };
        assert_eq!((removed(false), removed(true)), (API_ENV.len(), 0));
        let key = ["ANTHROPIC_API_KEY"];
        assert!(
            use_env(None, &key)
                .unwrap_err()
                .contains("ANTHROPIC_API_KEY")
        );
        assert_eq!(use_env(None, &[]), Ok(true));
        assert_eq!(use_env(Some(false), &key), Ok(false));
    }

    #[test]
    fn a_question_is_checked_and_becomes_one_line() {
        let q = question();
        assert!(q.check().is_ok());
        let line = q.message();
        assert_eq!(line.matches('\n').count(), 1);
        let sent: Json = serde_json::from_str(&line).unwrap();
        assert_eq!(
            sent.pointer("/message/content/0/text").unwrap(),
            q.text.as_str()
        );
        assert!(
            Question {
                text: " ".into(),
                ..question()
            }
            .check()
            .is_err()
        );
        assert!(
            Question {
                text: "x".repeat(MAX_TEXT + 1),
                ..question()
            }
            .check()
            .is_err()
        );
    }

    #[test]
    fn an_answer_is_read_with_what_it_took() {
        let mut w = Watch::new(true);
        let init = json!({"type": "system", "subtype": "init", "tools": [], "mcp_servers": [], "model": "claude-x"});
        assert_eq!(w.take(&init), Ok(false));
        assert_eq!(w.take(&json!({"type": "something_new"})), Ok(false));
        let result = json!({"type": "result", "subtype": "success", "is_error": false, "result": "{}",
            "usage": {"input_tokens": 2, "cache_creation_input_tokens": 1000, "output_tokens": 79}});
        assert_eq!(w.take(&result), Ok(true));
        let expect = Answer {
            text: "{}".into(),
            model: Some("claude-x".into()),
            input_tokens: Some(1002),
            output_tokens: Some(79),
        };
        assert_eq!(w.outcome(&Ended::default()), Ok(expect));
    }

    #[test]
    fn tools_or_an_unwanted_key_end_it() {
        let init = |tools: Json, key: &str| json!({"type": "system", "subtype": "init", "tools": tools, "mcp_servers": [], "apiKeySource": key});
        assert!(
            Watch::new(true)
                .take(&init(json!(["Read"]), "none"))
                .is_err()
        );
        assert!(
            Watch::new(true)
                .take(&json!({"type": "system", "subtype": "init"}))
                .is_err()
        );
        assert!(
            Watch::new(false)
                .take(&init(json!([]), "ANTHROPIC_API_KEY"))
                .is_err()
        );
        assert!(
            Watch::new(true)
                .take(&init(json!([]), "ANTHROPIC_API_KEY"))
                .is_ok()
        );
    }

    #[test]
    fn a_failure_says_what_to_do() {
        let fail = |text: &str| {
            let mut w = Watch::new(true);
            w.take(
                &json!({"type": "result", "subtype": "success", "is_error": true, "result": text}),
            )
            .unwrap();
            w.outcome(&Ended::default()).unwrap_err()
        };
        assert_eq!(fail("Not logged in · Please run /login"), NOT_SIGNED_IN);
        assert_eq!(
            fail("You've hit your limit · resets 3pm"),
            "Claude Code: You've hit your limit · resets 3pm"
        );
        let ended = Ended {
            stop: Some(Stop::TimedOut),
            ..Ended::default()
        };
        assert!(
            Watch::new(true)
                .outcome(&ended)
                .unwrap_err()
                .contains("too long")
        );
        assert!(
            Watch::new(true)
                .outcome(&Ended::default())
                .unwrap_err()
                .contains("without an answer")
        );
    }

    #[test]
    fn one_at_a_time() {
        let first = Turn::take().unwrap();
        assert!(Turn::take().is_err());
        drop(first);
        assert!(Turn::take().is_ok());
    }

    #[cfg(windows)]
    fn script(dir: &Path, body: &str) -> PathBuf {
        // cmd.exe reads a script in the console's code page: ASCII only.
        let file = dir.join("claude.cmd");
        fs::write(
            &file,
            format!("@echo off\r\n{}\r\n", body.replace('\n', "\r\n")),
        )
        .unwrap();
        file
    }

    #[cfg(unix)]
    fn script(dir: &Path, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let file = dir.join("claude");
        fs::write(&file, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).unwrap();
        file
    }

    #[test]
    fn a_script_gets_its_prompt_whole_and_its_lines_come_back() {
        let t = Temp::new("whole");
        let body = if cfg!(windows) {
            "findstr \"^\" > got.txt\necho one\necho oops 1>&2\nexit /b 3"
        } else {
            "cat > got.txt\necho one\necho oops >&2\nexit 3"
        };
        let mut cmd = command(&script(&t.0, body), &["-p".into(), "".into()], false);
        cmd.current_dir(&t.0);
        let limit = Duration::from_secs(20);
        let limits = Limits {
            stall: limit,
            total: limit,
            exit: Duration::from_secs(2),
        };
        let prompt = "Zeile \"eins\" & %PATH% ^ ü\n";
        let mut lines = Vec::new();
        let ended = run(cmd, prompt, &limits, &AtomicBool::new(false), |l| {
            lines.push(String::from_utf8_lossy(l).trim().to_owned());
            Ok(false)
        })
        .unwrap();
        assert_eq!(
            (ended.stop, ended.code, ended.stderr.trim()),
            (None, Some(3), "oops")
        );
        assert_eq!(lines, ["one"]);
        assert_eq!(
            fs::read_to_string(t.0.join("got.txt"))
                .unwrap()
                .replace("\r\n", "\n"),
            prompt
        );
    }

    #[test]
    fn a_long_run_is_ended_with_what_it_started() {
        let t = Temp::new("long");
        let body = if cfg!(windows) {
            "echo started\ncmd /c \"ping -n 4 127.0.0.1 >nul & echo x> late.txt\""
        } else {
            "echo started\nsh -c 'sleep 3; echo x > late.txt'"
        };
        let mut cmd = command(&script(&t.0, body), &[], false);
        cmd.current_dir(&t.0);
        let limits = Limits {
            stall: Duration::from_secs(20),
            total: Duration::from_millis(1200),
            exit: Duration::from_secs(2),
        };
        assert_eq!(
            run(cmd, "", &limits, &AtomicBool::new(false), |_| Ok(false))
                .unwrap()
                .stop,
            Some(Stop::TimedOut)
        );
        thread::sleep(Duration::from_secs(5));
        assert!(!t.0.join("late.txt").exists());
    }

    #[test]
    fn a_run_can_be_called_off() {
        let t = Temp::new("stop");
        let body = if cfg!(windows) {
            "ping -n 20 127.0.0.1 >nul"
        } else {
            "sleep 20"
        };
        let cmd = command(&script(&t.0, body), &[], false);
        let stop = std::sync::Arc::new(AtomicBool::new(false));
        let later = stop.clone();
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(400));
            later.store(true, Ordering::SeqCst);
        });
        let started = Instant::now();
        let ended = run(cmd, "", &LIMITS, &stop, |_| Ok(false)).unwrap();
        assert_eq!(ended.stop, Some(Stop::Cancelled));
        assert!(started.elapsed() < Duration::from_secs(10));
        assert_eq!(Watch::new(true).outcome(&ended).unwrap_err(), "cancelled");
    }
}

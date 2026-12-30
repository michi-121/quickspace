//! What a person types for a folder, made into the path it means: `c/`, `c:`,
//! `/c/users`, `~/Downloads`, `%appdata%`, `"C:\Program Files"`, `file:///C:/x`,
//! `downloads`. Only the spelling is worked out here; whether the place exists
//! is asked where several readings are possible, and the scan reports the rest.

use std::path::{Path, PathBuf};

/// What the computer adds: its variables, and what exists on it.
struct Here<'a> {
    var: &'a dyn Fn(&str) -> Option<String>,
    exists: &'a dyn Fn(&str) -> bool,
}

impl Here<'_> {
    fn home(&self) -> Option<String> {
        (self.var)(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).filter(|h| !h.is_empty())
    }
}

/// The path meant by what was typed. A file stands for the folder it is in.
#[tauri::command]
pub async fn resolve_path(typed: String) -> Result<String, String> {
    // Off the UI's thread: looking at a network path can take a while.
    tauri::async_runtime::spawn_blocking(move || {
        let path = meant(
            &typed,
            &Here {
                var: &|name| std::env::var(name).ok(),
                exists: &|path| Path::new(path).exists(),
            },
        );
        match Path::new(&path).parent() {
            Some(folder) if Path::new(&path).is_file() => folder.to_string_lossy().into_owned(),
            _ => path,
        }
    })
    .await
    .map_err(|e| e.to_string())
}

fn meant(typed: &str, here: &Here) -> String {
    let text = expand(&from_url(unquoted(typed)), here);
    if text.is_empty() {
        return text;
    }
    if cfg!(windows) { windows(&text, here) } else { unix(&text, here) }
}

/// Without the quotes that "Copy as path" and shells put around it.
fn unquoted(text: &str) -> &str {
    text.trim().trim_matches(['"', '\'', '`', '“', '”', '„', '‘', '’']).trim()
}

/// A `file:` address as the path it names; anything else as it is.
fn from_url(text: &str) -> String {
    let Some(rest) = text
        .get(..5)
        .filter(|scheme| scheme.eq_ignore_ascii_case("file:"))
        .map(|_| &text[5..])
    else {
        return text.to_owned();
    };
    let slashes = rest.len() - rest.trim_start_matches('/').len();
    let bare = &rest[slashes..];
    let path = match slashes {
        // file://server/share, but file://localhost/x is this computer.
        2 => match bare.strip_prefix("localhost/") {
            Some(local) => format!("/{local}"),
            None => format!("//{bare}"),
        },
        _ => format!("/{bare}"),
    };
    let path = unescaped(&path);
    // "/C:/x" is how an address writes C:/x.
    match path.strip_prefix('/') {
        Some(p) if drive_with_colon(p).is_some() => p.to_owned(),
        _ => path,
    }
}

/// `%20` and the like as what they stand for.
fn unescaped(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let code = (bytes[i] == b'%')
            .then(|| text.get(i + 1..i + 3))
            .flatten()
            .filter(|hex| hex.bytes().all(|b| b.is_ascii_hexdigit()))
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        out.push(code.unwrap_or(bytes[i]));
        i += if code.is_some() { 3 } else { 1 };
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `~`, `%name%`, `$env:name`, `$name` and `${name}`, where they are known.
fn expand(text: &str, here: &Here) -> String {
    let mut text = text.to_owned();
    if let Some(rest) = text.strip_prefix('~')
        && (rest.is_empty() || rest.starts_with(['/', '\\']))
        && let Some(home) = here.home()
    {
        text = home + rest;
    }
    // %name% anywhere. A single % can be part of a name.
    let mut from = 0;
    while cfg!(windows)
        && let Some(open) = text[from..].find('%').map(|at| at + from)
        && let Some(close) = text[open + 1..].find('%').map(|at| at + open + 1)
    {
        match (here.var)(&text[open + 1..close]).filter(|_| close > open + 1) {
            Some(value) => {
                text.replace_range(open..=close, &value);
                from = open + value.len();
            }
            None => from = close,
        }
    }
    // The others at the start only: $ is common in names ($Recycle.Bin).
    if let Some(rest) = text.strip_prefix('$') {
        let end = rest.find(['/', '\\']).unwrap_or(rest.len());
        let name = rest[..end].trim_start_matches('{').trim_end_matches('}');
        let name = match name.get(..4) {
            Some(env) if env.eq_ignore_ascii_case("env:") => &name[4..],
            _ => name,
        };
        let value = if name.eq_ignore_ascii_case("home") { here.home() } else { (here.var)(name) };
        if let Some(value) = value.filter(|_| !name.is_empty()) {
            text = value + &rest[end..];
        }
    }
    text
}

/// The letter of `c:…`, and what follows the colon.
fn drive_with_colon(text: &str) -> Option<(char, &str)> {
    let letter = text.chars().next().filter(char::is_ascii_alphabetic)?;
    Some((letter, text[1..].strip_prefix(':')?))
}

/// The letter of `c`, `c/…` and `c\…`, and what follows it.
fn bare_drive(text: &str) -> Option<(char, &str)> {
    let letter = text.chars().next().filter(char::is_ascii_alphabetic)?;
    let rest = &text[1..];
    (rest.is_empty() || rest.starts_with(['/', '\\'])).then_some((letter, rest))
}

/// `c:`, `c/`, `/c/`, `/mnt/c/`, `/cygdrive/c/`: a drive, and what is on it.
fn drive(text: &str) -> Option<(char, &str)> {
    if let Some(found) = drive_with_colon(text).or_else(|| bare_drive(text)) {
        return Some(found);
    }
    let inner = text.strip_prefix(['/', '\\']).filter(|t| !t.starts_with(['/', '\\']))?;
    let inner = ["mnt/", "cygdrive/"]
        .iter()
        .find_map(|p| inner.strip_prefix(p))
        .unwrap_or(inner);
    drive_with_colon(inner).or_else(|| bare_drive(inner))
}

fn windows(text: &str, here: &Here) -> String {
    // \\?\ and \\.\ paths mean exactly what they say.
    if text.starts_with(r"\\?\") || text.starts_with(r"\\.\") {
        return text.to_owned();
    }
    if let Some((letter, rest)) = drive(text) {
        return joined(&format!("{}:", letter.to_ascii_uppercase()), rest);
    }
    if text.starts_with("//") || text.starts_with(r"\\") {
        // A server and its share, which ".." can't leave.
        let mut parts = text.split(['/', '\\']).filter(|p| !p.is_empty());
        let (Some(server), Some(share)) = (parts.next(), parts.next()) else {
            return text.replace('/', "\\");
        };
        return joined(&format!(r"\\{server}\{share}"), &parts.collect::<Vec<_>>().join("\\"));
    }
    let system = (here.var)("SystemDrive")
        .filter(|d| drive_with_colon(d).is_some())
        .unwrap_or_else(|| "C:".into());
    if text.starts_with(['/', '\\']) {
        return joined(&system, text);
    }
    // No drive: a folder at home ("downloads") or on the system drive ("users").
    let at_home = here.home().map(|home| match drive_with_colon(&home) {
        Some((letter, rest)) => joined(&format!("{letter}:"), &format!("{rest}\\{text}")),
        None => joined(&home, text),
    });
    let on_drive = joined(&system, text);
    match at_home {
        Some(path) if (here.exists)(&path) => path,
        _ if (here.exists)(&on_drive) => on_drive,
        _ => text.to_owned(),
    }
}

/// `root` and what is under it, with single backslashes, `.` and `..` worked
/// out, and a backslash at the end only where a drive needs it.
fn joined(root: &str, rest: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in rest.split(['/', '\\']) {
        match part.trim_end() {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            part => parts.push(part),
        }
    }
    format!(r"{root}\{}", parts.join("\\"))
        .trim_end_matches(|c| c == '\\' && !parts.is_empty())
        .to_owned()
}

fn unix(text: &str, here: &Here) -> String {
    if text.starts_with('/') {
        return text.to_owned();
    }
    let at_home: Option<PathBuf> = here.home().map(|home| Path::new(&home).join(text));
    match at_home.map(|p| p.to_string_lossy().into_owned()) {
        Some(path) if (here.exists)(&path) => path,
        _ => text.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(text: &str) -> String {
        let var = |name: &str| {
            let value = match name.to_ascii_lowercase().as_str() {
                "userprofile" => r"C:\Users\sam",
                "home" => "/home/sam",
                "appdata" => r"C:\Users\sam\AppData\Roaming",
                "systemdrive" => "C:",
                _ => return None,
            };
            Some(value.to_owned())
        };
        let exists = |path: &str| {
            [r"C:\Users\sam\downloads", r"C:\users", r"C:\program files", "/home/sam/downloads"].contains(&path)
        };
        meant(text, &Here { var: &var, exists: &exists })
    }

    #[cfg(windows)]
    #[test]
    fn a_drive_in_any_spelling() {
        for text in ["c", "C", "c:", "c/", r"c\", "c:/", r"C:\", "c://", "/c", "/c/", "/mnt/c", "/cygdrive/c/", " c: "] {
            assert_eq!(typed(text), r"C:\", "{text}");
        }
        for text in [
            "c/users/sam",
            "c:/users/sam/",
            r"c:users\sam",
            r"C:\\users\\sam",
            "/c/users/sam",
            "/mnt/c/users/sam",
            "/C:/users/sam",
            r#""C:\users\sam""#,
            "file:///C:/users/sam",
            "file:///c:/users/./x/../sam",
            "/users/sam",
            r"\users\sam",
        ] {
            assert_eq!(typed(text), r"C:\users\sam", "{text}");
        }
        assert_eq!(typed("d/my games"), r"D:\my games");
        assert_eq!(typed("file:///C:/Program%20Files"), r"C:\Program Files");
        assert_eq!(typed("c:/.."), r"C:\");
    }

    #[cfg(windows)]
    #[test]
    fn home_variables_and_names_without_a_drive() {
        assert_eq!(typed("~"), r"C:\Users\sam");
        assert_eq!(typed("~/Desktop"), r"C:\Users\sam\Desktop");
        assert_eq!(typed(r"%userprofile%\Music"), r"C:\Users\sam\Music");
        assert_eq!(typed("%APPDATA%"), r"C:\Users\sam\AppData\Roaming");
        assert_eq!(typed(r"$env:appdata\x"), r"C:\Users\sam\AppData\Roaming\x");
        assert_eq!(typed("$HOME/x"), r"C:\Users\sam\x");
        assert_eq!(typed("downloads"), r"C:\Users\sam\downloads");
        assert_eq!(typed("program files"), r"C:\program files");
        // Not known, so left for the scan to refuse by the name typed.
        assert_eq!(typed("nowhere"), "nowhere");
        assert_eq!(typed("%nope%"), "%nope%");
        assert_eq!(typed(r"C:\$Recycle.Bin"), r"C:\$Recycle.Bin");
        assert_eq!(typed(r"C:\100% done\50%"), r"C:\100% done\50%");
        assert_eq!(typed("  "), "");
    }

    #[cfg(windows)]
    #[test]
    fn servers_and_exact_paths() {
        assert_eq!(typed("//nas/media/films/"), r"\\nas\media\films");
        assert_eq!(typed(r"\\nas\media"), r"\\nas\media\");
        assert_eq!(typed("file://nas/media/a%20b"), r"\\nas\media\a b");
        assert_eq!(typed(r"\\?\C:\x."), r"\\?\C:\x.");
    }

    #[cfg(unix)]
    #[test]
    fn home_quotes_and_addresses() {
        assert_eq!(typed("~/x"), "/home/sam/x");
        assert_eq!(typed("$HOME/x"), "/home/sam/x");
        assert_eq!(typed("'/opt/a b'"), "/opt/a b");
        assert_eq!(typed("file:///opt/a%20b"), "/opt/a b");
        assert_eq!(typed("downloads"), "/home/sam/downloads");
        assert_eq!(typed("/c/x"), "/c/x");
        assert_eq!(typed("nowhere"), "nowhere");
    }

    #[test]
    fn a_name_with_letters_beyond_ascii_is_no_trouble() {
        assert_eq!(typed("ünï"), "ünï");
        assert_eq!(typed("é/x"), "é/x");
        assert_eq!(unescaped("%C3%BC%zz%"), "ü%zz%");
    }
}

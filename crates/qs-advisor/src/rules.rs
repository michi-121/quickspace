//! What the advisor knows without asking a model: names that usually mean
//! "regenerable" or "safe to clear", and paths that must never be offered for
//! deletion.
//!
//! The patterns exist so the digest *includes* these items. A model can only
//! recommend what it is shown, and a 2 GB `node_modules` three levels down is
//! not among the largest folders of a 500 GB drive. The label travels to the
//! model as a hint; the model still judges risk.

use std::collections::HashMap;
use std::sync::OnceLock;

use qs_model::{Kind, NodeId, Tree};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Applies {
    Dir,
    File,
}

struct Rule {
    /// Lowercase names, outermost first: `[".nuget", "packages"]` matches
    /// `packages` directly inside `.nuget`.
    suffix: &'static [&'static str],
    applies: Applies,
    /// A file that must sit next to the item (`Cargo.toml` next to `target`).
    sibling: Option<&'static str>,
    label: &'static str,
}

const fn dir(suffix: &'static [&'static str], label: &'static str) -> Rule {
    Rule {
        suffix,
        applies: Applies::Dir,
        sibling: None,
        label,
    }
}

const fn file(suffix: &'static [&'static str], label: &'static str) -> Rule {
    Rule {
        suffix,
        applies: Applies::File,
        sibling: None,
        label,
    }
}

const RULES: &[Rule] = &[
    dir(
        &["node_modules"],
        "JavaScript dependencies (npm/yarn/pnpm); reinstalled on demand",
    ),
    Rule {
        suffix: &["target"],
        applies: Applies::Dir,
        sibling: Some("cargo.toml"),
        label: "Rust build output; recreated by cargo build",
    },
    dir(&["__pycache__"], "Python bytecode cache"),
    dir(&[".pytest_cache"], "Python test cache"),
    dir(&[".mypy_cache"], "Python type-checker cache"),
    dir(&[".ruff_cache"], "Python linter cache"),
    dir(&[".tox"], "Python tox environments"),
    dir(
        &[".venv"],
        "Python virtual environment; recreatable from its requirements",
    ),
    dir(
        &["venv"],
        "Python virtual environment; recreatable from its requirements",
    ),
    dir(&[".gradle"], "Gradle caches and downloaded distributions"),
    dir(
        &[".m2", "repository"],
        "Maven local repository; re-downloaded on demand",
    ),
    dir(
        &[".nuget", "packages"],
        "NuGet package cache; restored on demand",
    ),
    dir(
        &[".cargo", "registry"],
        "Cargo download cache; re-downloaded on demand",
    ),
    dir(&[".npm"], "npm cache"),
    dir(&["_cacache"], "npm cache"),
    dir(&["npm-cache"], "npm cache"),
    dir(&[".pnpm-store"], "pnpm content store"),
    dir(&["pip", "cache"], "pip download cache"),
    dir(&["derivedata"], "Xcode build data"),
    dir(
        &["ios devicesupport"],
        "Xcode device support files; re-created when a device connects",
    ),
    dir(&[".cache"], "per-user cache folder"),
    dir(&["caches"], "application caches"),
    dir(&["cache"], "cache folder"),
    dir(&["code cache"], "browser or Electron app code cache"),
    dir(&["gpucache"], "GPU shader cache"),
    dir(&["shadercache"], "GPU or game shader cache"),
    dir(&["d3dscache"], "DirectX shader cache"),
    dir(&["cache2"], "browser cache"),
    dir(&["cache_data"], "browser cache"),
    dir(&["inetcache"], "Windows internet cache"),
    dir(&["cachestorage"], "web app cache storage"),
    dir(&["temp"], "temporary files"),
    dir(&["tmp"], "temporary files"),
    dir(&[".tmp"], "temporary files"),
    dir(&["crashdumps"], "crash dumps"),
    dir(&["minidump"], "crash dumps"),
    dir(&["livekernelreports"], "Windows kernel crash reports"),
    dir(&["logs"], "log files"),
    dir(&["var", "log"], "system logs"),
    dir(&["var", "cache"], "system caches"),
    dir(&["var", "tmp"], "temporary files"),
    dir(&["thumbnails"], "thumbnail cache"),
    dir(&[".thumbnails"], "thumbnail cache"),
    dir(&[".trash"], "trash folder"),
    dir(&[".trashes"], "trash folder"),
    dir(
        &["$recycle.bin"],
        "Recycle Bin contents; empty it from Windows, not from here",
    ),
    dir(
        &["windows.old"],
        "previous Windows installation; remove with Disk Cleanup",
    ),
    dir(
        &["$windows.~bt"],
        "Windows upgrade leftovers; remove with Disk Cleanup",
    ),
    dir(
        &["$windows.~ws"],
        "Windows upgrade leftovers; remove with Disk Cleanup",
    ),
    dir(
        &["softwaredistribution", "download"],
        "Windows Update download cache",
    ),
    dir(
        &["deliveryoptimization", "cache"],
        "Windows Update sharing cache",
    ),
    dir(
        &["installer", "$patchcache$"],
        "Windows Installer patch cache; not safe to delete by hand",
    ),
    dir(
        &["winsxs"],
        "Windows component store; never delete by hand, use DISM /StartComponentCleanup",
    ),
    dir(
        &["package cache"],
        "installer package cache; needed to repair or uninstall programs",
    ),
    dir(&["steamapps", "downloading"], "unfinished Steam downloads"),
    dir(
        &["steamapps", "common"],
        "installed Steam games; uninstall them from Steam rather than deleting by hand",
    ),
    dir(&["steamapps", "workshop"], "Steam Workshop downloads"),
    // Browsers and Electron apps
    dir(&["scriptcache"], "web app script cache"),
    dir(&["dawncache"], "browser GPU cache"),
    dir(&["grshadercache"], "browser GPU shader cache"),
    dir(&["graphitedawncache"], "browser GPU cache"),
    dir(&["blob_storage"], "browser blob cache"),
    dir(&["component_crx_cache"], "browser component update cache"),
    dir(&["crashpad"], "Chromium crash reports"),
    dir(
        &["cachedextensionvsixs"],
        "VS Code extension download cache",
    ),
    dir(&["cacheddata"], "VS Code cached data"),
    dir(&["media cache"], "Adobe media cache"),
    dir(&["media cache files"], "Adobe media cache files"),
    dir(&[".dropbox.cache"], "Dropbox cache"),
    // Development tools
    dir(
        &[".vs"],
        "Visual Studio per-solution cache; rebuilt when the solution opens",
    ),
    dir(
        &[".next"],
        "Next.js build output; rebuilt by the next build",
    ),
    dir(&[".nuxt"], "Nuxt build output; rebuilt by the next build"),
    dir(
        &[".svelte-kit"],
        "SvelteKit build output; rebuilt by the next build",
    ),
    dir(&[".angular"], "Angular build cache"),
    dir(&[".parcel-cache"], "Parcel build cache"),
    dir(&[".turbo"], "Turborepo cache"),
    dir(
        &[".terraform"],
        "Terraform provider downloads; restored by `terraform init`",
    ),
    Rule {
        suffix: &["pods"],
        applies: Applies::Dir,
        sibling: Some("podfile"),
        label: "CocoaPods dependencies; restored by `pod install`",
    },
    dir(
        &["anaconda3", "pkgs"],
        "conda package cache; clean with `conda clean --all`",
    ),
    dir(
        &["miniconda3", "pkgs"],
        "conda package cache; clean with `conda clean --all`",
    ),
    dir(
        &["miniforge3", "pkgs"],
        "conda package cache; clean with `conda clean --all`",
    ),
    dir(
        &["huggingface", "hub"],
        "Hugging Face model cache; models are re-downloaded on demand",
    ),
    dir(
        &[".ollama", "models"],
        "downloaded local language models (Ollama); re-downloadable, but the user chose them",
    ),
    dir(
        &[".lmstudio", "models"],
        "downloaded local language models (LM Studio); re-downloadable, but the user chose them",
    ),
    dir(&["unity", "cache"], "Unity asset cache"),
    dir(
        &["derivedatacache"],
        "Unreal Engine derived data cache; rebuilt on demand",
    ),
    dir(
        &["xcode", "archives"],
        "Xcode app archives; old ones can go",
    ),
    dir(
        &["coresimulator"],
        "iOS Simulator devices; `xcrun simctl delete unavailable` prunes them",
    ),
    dir(
        &["mobilesync", "backup"],
        "iPhone and iPad backups; review before removing",
    ),
    dir(
        &["var", "lib", "docker"],
        "Docker images and containers; `docker system prune` removes what is unused",
    ),
    dir(
        &["system volume information"],
        "restore points and shadow copies; shrink them in System Protection settings, not by deleting",
    ),
    file(
        &["hiberfil.sys"],
        "hibernation file; shrink or remove with `powercfg /h off`",
    ),
    file(
        &["pagefile.sys"],
        "virtual memory file; managed in Windows System settings",
    ),
    file(
        &["swapfile.sys"],
        "virtual memory file; managed in Windows System settings",
    ),
    file(&["memory.dmp"], "kernel crash dump"),
    file(&["docker.raw"], "Docker Desktop disk image"),
    file(
        &["ext4.vhdx"],
        "WSL distribution disk; deleting it destroys the distribution, compact it instead",
    ),
];

/// Files that match by extension. Only reported past a size floor, so an
/// ordinary small `.log` never shows up.
const EXTENSIONS: &[(&str, &str)] = &[
    ("iso", "disk image, often a leftover installer"),
    ("dmg", "macOS disk image, often a leftover installer"),
    ("dmp", "crash dump"),
    ("tmp", "temporary file"),
    ("bak", "backup or leftover copy"),
    ("old", "backup or leftover copy"),
    ("log", "log file"),
    ("etl", "Windows trace log"),
    ("crdownload", "unfinished browser download"),
    ("part", "unfinished download"),
    ("vhd", "virtual disk image; review before removing"),
    (
        "vhdx",
        "virtual disk image (WSL, Docker, Hyper-V); review before removing",
    ),
    ("vmdk", "virtual disk image; review before removing"),
    ("qcow2", "virtual disk image; review before removing"),
    ("ova", "virtual machine export"),
    ("mdmp", "crash dump"),
    ("hdmp", "crash dump"),
    ("msi", "installer package, often a leftover"),
    ("cab", "installer or update cabinet, often a leftover"),
    ("wim", "Windows image, often leftover install media"),
    ("esd", "Windows image, often leftover install media"),
    ("img", "disk image, often a leftover"),
    (
        "gguf",
        "local language model file; re-downloadable, but the user chose it",
    ),
    (
        "safetensors",
        "machine-learning model weights; re-downloadable, but the user chose them",
    ),
    (
        "ckpt",
        "machine-learning checkpoint; review before removing",
    ),
    ("zip", "archive, possibly a leftover download"),
    ("7z", "archive, possibly a leftover download"),
    ("rar", "archive, possibly a leftover download"),
];

fn by_last_name() -> &'static HashMap<&'static str, Vec<&'static Rule>> {
    static MAP: OnceLock<HashMap<&'static str, Vec<&'static Rule>>> = OnceLock::new();
    MAP.get_or_init(|| {
        let mut map: HashMap<&'static str, Vec<&'static Rule>> = HashMap::new();
        for rule in RULES {
            map.entry(rule.suffix.last().unwrap())
                .or_default()
                .push(rule);
        }
        map
    })
}

fn lower(name: &[u8]) -> Option<String> {
    std::str::from_utf8(name).ok().map(str::to_ascii_lowercase)
}

/// The label of the first pattern `id` matches, if any. The caller has
/// already filtered by size, so allocating here is fine.
pub fn matches(tree: &Tree, id: NodeId) -> Option<&'static str> {
    let node = tree.node(id);
    let applies = match node.kind() {
        Kind::Dir => Applies::Dir,
        Kind::File => Applies::File,
        _ => return None,
    };
    let name = lower(tree.name(id))?;

    for rule in by_last_name().get(name.as_str()).into_iter().flatten() {
        if rule.applies == applies
            && suffix_matches(tree, id, rule)
            && sibling_exists(tree, id, rule)
        {
            return Some(rule.label);
        }
    }
    if applies == Applies::File && !name.starts_with('.') {
        let (_, ext) = name.rsplit_once('.')?;
        return EXTENSIONS
            .iter()
            .find(|(e, _)| *e == ext)
            .map(|(_, label)| *label);
    }
    None
}

fn suffix_matches(tree: &Tree, id: NodeId, rule: &Rule) -> bool {
    let mut at = id;
    for want in rule.suffix.iter().rev().skip(1) {
        let Some(parent) = tree.parent(at) else {
            return false;
        };
        if lower(tree.name(parent)).as_deref() != Some(*want) {
            return false;
        }
        at = parent;
    }
    true
}

fn sibling_exists(tree: &Tree, id: NodeId, rule: &Rule) -> bool {
    let Some(want) = rule.sibling else {
        return true;
    };
    let Some(parent) = tree.parent(id) else {
        return false;
    };
    tree.node(parent)
        .children()
        .any(|c| lower(tree.name(c)).as_deref() == Some(want))
}

/// Paths the advisor must never offer for deletion: the operating system,
/// installed programs and the files it manages itself. The panel shows no
/// delete button for these, and a model's "delete" is downgraded to "use a
/// system tool". Judged by the first path segment below the drive or root, so
/// a scan of `C:\Users` and a scan of `C:\` agree.
pub fn is_protected(path: &str) -> bool {
    const WINDOWS: &[&str] = &[
        "windows",
        "program files",
        "program files (x86)",
        "programdata",
        "system volume information",
        "$recycle.bin",
        "recovery",
        "boot",
        "efi",
        "hiberfil.sys",
        "pagefile.sys",
        "swapfile.sys",
    ];
    const UNIX: &[&str] = &[
        "usr",
        "bin",
        "sbin",
        "lib",
        "lib32",
        "lib64",
        "etc",
        "boot",
        "dev",
        "proc",
        "sys",
        "run",
        "var",
        "opt",
        "snap",
        "system",
        "library",
        "applications",
        "private",
        "cores",
    ];

    let Some((rest, windows)) = strip_root(path) else {
        return false;
    };
    let first = rest
        .split(['\\', '/'])
        .find(|s| !s.is_empty())
        .unwrap_or("")
        .to_ascii_lowercase();
    if windows {
        WINDOWS.contains(&first.as_str())
    } else {
        UNIX.contains(&first.as_str())
    }
}

/// Splits a leading drive (`C:\`), UNC share or `/` off `path`. The bool says
/// whether it was a Windows path.
fn strip_root(path: &str) -> Option<(&str, bool)> {
    let b = path.as_bytes();
    if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        return Some((&path[2..], true));
    }
    if let Some(unc) = path.strip_prefix("\\\\") {
        // \\server\share\rest: the first two segments name the share.
        let mut parts = unc.splitn(3, '\\');
        parts.next()?;
        parts.next()?;
        return Some((parts.next().unwrap_or(""), true));
    }
    path.strip_prefix('/').map(|rest| (rest, false))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protects_operating_system_paths() {
        for p in [
            r"C:\Windows",
            r"C:\Windows\Temp",
            r"c:\WINDOWS\WinSxS",
            r"D:\Program Files\Foo",
            r"C:\ProgramData\Package Cache",
            r"C:\hiberfil.sys",
            "/usr/lib/x",
            "/var/log",
            "/System/Library/Caches",
            "/Library/Caches",
        ] {
            assert!(is_protected(p), "{p} should be protected");
        }
    }

    #[test]
    fn leaves_user_data_alone() {
        for p in [
            r"C:\Users\me\AppData\Local\Temp",
            r"C:\Users\me\Downloads\big.iso",
            r"D:\Games\Windows",
            "/home/me/.cache",
            "/Users/me/Library/Caches",
            r"\\nas\share\Windows2",
            "relative/path",
        ] {
            assert!(!is_protected(p), "{p} should not be protected");
        }
    }

    #[test]
    fn unc_shares_are_judged_below_the_share() {
        assert!(is_protected(r"\\pc\c$\Windows\Temp"));
        assert!(!is_protected(r"\\pc\c$\Users\me"));
    }
}

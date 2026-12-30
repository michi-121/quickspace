//! Turns the model's JSON into recommendations the UI can act on, and holds it
//! to what the digest allowed.
//!
//! A model's answer is untrusted input: it may cite a candidate that doesn't
//! exist, call something protected "safe to delete", repeat itself, or write
//! an essay in a field meant for a sentence. Nothing here trusts it.

use std::collections::{HashMap, HashSet};

use qs_model::{Kind, NodeId};
use serde::{Deserialize, Serialize};

use crate::digest::Digest;
use crate::openrouter::Error;

const MAX_RECOMMENDATIONS: usize = 20;
const MAX_TIPS: usize = 6;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Delete,
    Review,
    MoveOrArchive,
    UseSystemTool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Risk {
    Safe,
    Low,
    Medium,
    High,
}

/// How sure the model says it is about what an item is and what removing it
/// does. Low confidence can't be a delete button ([`parse`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Confidence {
    Low,
    Medium,
    High,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Category {
    Cache,
    Temp,
    BuildOrDependencies,
    LogsAndDumps,
    InstallersAndImages,
    OldDownloads,
    VirtualDisk,
    Media,
    System,
    Other,
}

impl Action {
    fn parse(s: &str) -> Action {
        match s {
            "delete" => Action::Delete,
            "move_or_archive" => Action::MoveOrArchive,
            "use_system_tool" => Action::UseSystemTool,
            _ => Action::Review,
        }
    }
}

impl Risk {
    fn parse(s: &str) -> Risk {
        match s {
            "safe" => Risk::Safe,
            "low" => Risk::Low,
            "high" => Risk::High,
            // An unknown word must not read as reassurance.
            _ => Risk::Medium,
        }
    }
}

impl Confidence {
    fn parse(s: &str) -> Confidence {
        match s {
            "high" => Confidence::High,
            "medium" => Confidence::Medium,
            // An unknown word must not read as certainty.
            _ => Confidence::Low,
        }
    }
}

impl Category {
    fn parse(s: &str) -> Category {
        match s {
            "cache" => Category::Cache,
            "temp" => Category::Temp,
            "build_or_dependencies" => Category::BuildOrDependencies,
            "logs_and_dumps" => Category::LogsAndDumps,
            "installers_and_images" => Category::InstallersAndImages,
            "old_downloads" => Category::OldDownloads,
            "virtual_disk" => Category::VirtualDisk,
            "media" => Category::Media,
            "system" => Category::System,
            _ => Category::Other,
        }
    }
}

/// One item the model recommended, joined with what the scan knows about it.
/// Field names match the UI's `Item` where they overlap, so the panel can hand
/// a recommendation to the same delete confirmation as a right-click.
#[derive(Clone, Debug, Serialize)]
pub struct Recommendation {
    pub node: NodeId,
    /// The folder holding it, for "show in treemap".
    pub parent: NodeId,
    pub name: String,
    pub path: String,
    /// A [`Kind`] as a number: 0 file, 1 folder.
    pub kind: u8,
    /// Size on disk, from the scan.
    pub size: u64,
    /// Items below a folder.
    pub items: u32,
    pub age_days: Option<u32>,
    pub title: String,
    pub reason: String,
    /// What happens to the user if it is removed.
    pub impact: String,
    pub how_to: Option<String>,
    pub category: Category,
    pub action: Action,
    pub risk: Risk,
    pub confidence: Confidence,
    /// The advisor never offers to delete this from the panel.
    pub protected: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct Advice {
    pub summary: String,
    pub recommendations: Vec<Recommendation>,
    pub tips: Vec<String>,
    /// Size of the recommended deletions rated safe or low risk, counting a
    /// folder and something inside it once.
    pub reclaimable_bytes: u64,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Raw {
    summary: String,
    recommendations: Vec<RawRecommendation>,
    tips: Vec<String>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RawRecommendation {
    candidate: Option<i64>,
    title: String,
    reason: String,
    impact: String,
    category: String,
    action: String,
    risk: String,
    confidence: String,
    how_to: String,
}

/// The JSON object in `text`. Models asked for JSON still sometimes wrap it
/// in a code fence or a sentence.
fn extract_json(text: &str) -> Option<&str> {
    let start = text.find('{')?;
    let end = text.rfind('}')?;
    (end > start).then(|| &text[start..=end])
}

/// One line of at most `max` characters: whitespace collapsed, and no control
/// characters or markup-looking backticks a UI might mishandle.
fn tidy(text: &str, max: usize) -> String {
    let joined = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let clean: String = joined.chars().filter(|c| !c.is_control()).collect();
    if clean.chars().count() <= max {
        return clean;
    }
    let mut cut: String = clean.chars().take(max.saturating_sub(1)).collect();
    cut.push('…');
    cut
}

/// What can be used of an answer that stopped in the middle: everything up to
/// the last recommendation that is whole. None if not even one is.
pub fn complete_part(content: &str) -> Option<String> {
    let text = &content[content.find('{')?..];
    let (mut in_string, mut escaped) = (false, false);
    let mut open = Vec::new();
    let mut end = None;
    for (i, b) in text.bytes().enumerate() {
        if in_string {
            match b {
                _ if escaped => escaped = false,
                b'\\' => escaped = true,
                b'"' => in_string = false,
                _ => {}
            }
            continue;
        }
        match b {
            b'"' => in_string = true,
            b'{' | b'[' => open.push(b),
            b'}' | b']' => {
                open.pop();
                // The end of one object in a list of the answer.
                if b == b'}' && open == *b"{[" {
                    end = Some(i + 1);
                }
            }
            _ => {}
        }
    }
    end.map(|end| format!("{}]}}", &text[..end]))
}

pub fn parse(content: &str, digest: &Digest) -> Result<Advice, Error> {
    let json = extract_json(content)
        .ok_or_else(|| Error::Malformed("the model's answer contained no JSON".into()))?;
    let raw: Raw = serde_json::from_str(json).map_err(|e| {
        Error::Malformed(format!(
            "the model's answer didn't fit the expected shape ({e})"
        ))
    })?;

    let mut seen = HashSet::new();
    let mut recommendations = Vec::new();
    for r in raw.recommendations {
        let Some(c) = r
            .candidate
            .and_then(|id| usize::try_from(id).ok())
            .and_then(|id| digest.candidates.get(id))
        else {
            continue;
        };
        if !seen.insert(c.node) || recommendations.len() >= MAX_RECOMMENDATIONS {
            continue;
        }
        let (mut action, mut risk) = (Action::parse(&r.action), Risk::parse(&r.risk));
        let confidence = Confidence::parse(&r.confidence);
        // A guess never becomes a delete button, and never reads as certain.
        if confidence == Confidence::Low && action == Action::Delete {
            action = Action::Review;
        }
        if confidence != Confidence::High && risk == Risk::Safe {
            risk = Risk::Low;
        }
        if c.protected {
            // Whatever the model says, the panel never offers to delete this,
            // and calling it safe would be wrong even if it were.
            if matches!(action, Action::Delete | Action::MoveOrArchive) {
                action = Action::UseSystemTool;
            }
            risk = risk.max(Risk::Medium);
        }
        let how_to = tidy(&r.how_to, 300);
        let title = tidy(&r.title, 100);
        recommendations.push(Recommendation {
            node: c.node,
            parent: c.parent,
            name: c.name.clone(),
            path: c.path.clone(),
            kind: match c.kind {
                Kind::File => 0,
                _ => 1,
            },
            size: c.bytes,
            items: c.items,
            age_days: c.age_days,
            title: if title.is_empty() {
                c.name.clone()
            } else {
                title
            },
            reason: tidy(&r.reason, 800),
            impact: tidy(&r.impact, 300),
            how_to: (!how_to.is_empty()).then_some(how_to),
            category: Category::parse(&r.category),
            action,
            risk,
            confidence,
            protected: c.protected,
        });
    }
    keep_one_copy(&mut recommendations, digest);

    if recommendations.is_empty() {
        return Err(Error::Malformed(
            "the model didn't recommend anything from this scan. Try again, or pick another model"
                .into(),
        ));
    }

    let reclaimable_bytes = reclaimable(&recommendations);
    Ok(Advice {
        summary: tidy(&raw.summary, 1000),
        recommendations,
        tips: raw
            .tips
            .iter()
            .map(|t| tidy(t, 200))
            .filter(|t| !t.is_empty())
            .take(MAX_TIPS)
            .collect(),
        reclaimable_bytes,
    })
}

/// If every copy of a possible duplicate would be deleted, the last one
/// recommended is kept: the file would otherwise be lost entirely.
fn keep_one_copy(recs: &mut [Recommendation], digest: &Digest) {
    let mut size: HashMap<u32, usize> = HashMap::new();
    let mut group_of: HashMap<NodeId, u32> = HashMap::new();
    for c in &digest.candidates {
        if let Some(g) = c.duplicate_group {
            *size.entry(g).or_default() += 1;
            group_of.insert(c.node, g);
        }
    }
    let mut deleting: HashMap<u32, Vec<usize>> = HashMap::new();
    for (i, r) in recs.iter().enumerate() {
        if let (Action::Delete, Some(&g)) = (r.action, group_of.get(&r.node)) {
            deleting.entry(g).or_default().push(i);
        }
    }
    for (g, picked) in deleting {
        if picked.len() == size[&g] {
            let last = &mut recs[*picked.last().expect("a group has copies")];
            last.action = Action::Review;
            if last.how_to.is_none() {
                last.how_to =
                    Some("Keep this copy: every other copy is already recommended.".into());
            }
        }
    }
}

/// Deletions worth counting: safe or low risk, not protected, and not inside
/// another counted deletion.
fn reclaimable(recs: &[Recommendation]) -> u64 {
    let mut counted: Vec<&Recommendation> = recs
        .iter()
        .filter(|r| r.action == Action::Delete && r.risk <= Risk::Low && !r.protected)
        .collect();
    counted.sort_by_key(|r| r.path.len());
    let mut kept: Vec<&Recommendation> = Vec::new();
    for r in counted {
        if !kept.iter().any(|outer| is_inside(&r.path, &outer.path)) {
            kept.push(r);
        }
    }
    kept.iter().map(|r| r.size).fold(0, u64::saturating_add)
}

fn is_inside(path: &str, folder: &str) -> bool {
    path.len() > folder.len()
        && path.starts_with(folder)
        && matches!(path.as_bytes()[folder.len()], b'\\' | b'/')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_json_from_fences_and_prose() {
        assert_eq!(extract_json("```json\n{\"a\":1}\n```"), Some("{\"a\":1}"));
        assert_eq!(
            extract_json("Sure! {\"a\":{\"b\":2}} Hope that helps."),
            Some("{\"a\":{\"b\":2}}")
        );
        assert_eq!(extract_json("no braces"), None);
        assert_eq!(extract_json("} backwards {"), None);
    }

    #[test]
    fn a_cut_off_answer_keeps_its_whole_recommendations() {
        let whole = r#"{"summary":"a \"quoted\" {brace","recommendations":[{"candidate":1,"title":"x]"},{"candidate":2}"#;
        for cut in [
            "",
            ",",
            r#",{"candidate":3,"title":"ha"#,
            r#"],"tips":["one","tw"#,
        ] {
            let kept = complete_part(&format!("```json\n{whole}{cut}")).unwrap();
            let raw: Raw = serde_json::from_str(&kept).unwrap();
            assert_eq!(raw.recommendations.len(), 2, "{kept}");
        }
        for nothing in [
            "",
            "thinking",
            r#"{"summary":"a"#,
            r#"{"recommendations":[{"candidate":1"#,
        ] {
            assert_eq!(complete_part(nothing), None);
        }
    }

    #[test]
    fn tidy_collapses_and_truncates() {
        assert_eq!(tidy("  a \n\t b  ", 10), "a b");
        assert_eq!(tidy("abcdefghij", 5), "abcd…");
        assert_eq!(tidy("abcde", 5), "abcde");
    }

    #[test]
    fn unknown_words_read_as_cautious() {
        assert_eq!(Confidence::parse("banana"), Confidence::Low);
        assert!(Confidence::Low < Confidence::Medium && Confidence::Medium < Confidence::High);
        assert_eq!(Risk::parse("banana"), Risk::Medium);
        assert_eq!(Action::parse("banana"), Action::Review);
        assert_eq!(Category::parse("banana"), Category::Other);
    }

    #[test]
    fn nesting_needs_a_separator() {
        assert!(is_inside(r"C:\a\b", r"C:\a"));
        assert!(is_inside("/a/b", "/a"));
        assert!(!is_inside(r"C:\ab", r"C:\a"));
        assert!(!is_inside(r"C:\a", r"C:\a"));
    }
}

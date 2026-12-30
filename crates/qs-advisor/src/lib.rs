//! QuickSpace's cleanup advisor.
//!
//! A scanned [`qs_model::Tree`] becomes a bounded [`Digest`] (a few hundred
//! numbered candidates, not the tree), the digest goes to a model on
//! OpenRouter as a structured-output request, and the answer comes back as
//! [`Advice`] checked against the digest. The model only ever names
//! candidates by id, so it cannot point the UI at anything the scan didn't
//! show, and nothing here touches the disk beyond reading file times.
//!
//! No UI and no Tauri: the desktop app owns the API key and the settings and
//! calls [`analyze`].

pub mod digest;
pub mod openrouter;
pub mod prompt;
pub mod response;
pub mod rules;

pub use digest::{Candidate, Digest, Inside, Options, Redactor, current_user_names};
pub use openrouter::{Client, Error, KeyInfo, ModelInfo, Usage};
pub use response::{Action, Advice, Category, Confidence, Recommendation, Risk};

/// What the model is called when the user hasn't chosen one: OpenRouter's
/// alias for the newest Gemini Flash (the `~` marks an alias that OpenRouter
/// repoints at each release).
///
/// Chosen by the project owner, who wants the default to follow Google's
/// current Flash rather than a release that ages. The trade-off is that the
/// answers, and the price, can change when the alias moves. A run needs
/// structured-output support, room for the digest (a 1.5M-file scan came to
/// about 6.5K tokens), and a provider that qualifies under
/// `data_collection: "deny"`; Flash models have had all three, and
/// `tests/live.rs` checks that the alias is still offered with structured
/// outputs.
///
/// If OpenRouter retires it, the run fails with a message pointing at Settings,
/// where the picker lists every model that supports structured outputs.
pub const DEFAULT_MODEL: &str = "~google/gemini-flash-latest";

#[derive(Debug)]
pub struct Analysis {
    pub advice: Advice,
    /// The model that answered.
    pub model: String,
    pub usage: Option<Usage>,
    /// How many candidates the model was shown.
    pub candidates: usize,
    /// The model ran out of room twice: these are the recommendations it had
    /// finished.
    pub partial: bool,
}

/// Asks `model` what could go. OpenRouter is only allowed to route to
/// providers that don't keep or train on prompts (see [`prompt::request`]).
///
/// `info` is what OpenRouter lists about the model, when known: how much it
/// can write and whether it can be told to think less. An answer that is cut
/// off is asked for once more with more room; what is whole of the second one
/// is used if that is cut off too.
pub fn analyze(
    client: &Client,
    digest: &Digest,
    model: &str,
    info: Option<&ModelInfo>,
) -> Result<Analysis, Error> {
    if digest.candidates.is_empty() {
        return Err(Error::NothingToAdvise);
    }
    let payload = digest.payload();
    let output = prompt::Output::first(info);
    let mut reply = client.chat(&prompt::request(model, &payload, &output))?;
    if let Some(more) = output.more(info).filter(|_| reply.cut) {
        let first = reply.usage.take();
        // The first answer is paid for: if the second attempt fails, what is
        // whole of it is still worth showing.
        match client.chat(&prompt::request(model, &payload, &more)) {
            Ok(second) => reply = second,
            Err(e) if response::complete_part(&reply.content).is_none() => return Err(e),
            Err(_) => {}
        }
        reply.usage = Usage::sum(first, reply.usage);
    }
    let partial = reply.cut;
    let content = if partial {
        response::complete_part(&reply.content).ok_or_else(|| {
            Error::Incomplete(
                "The model used up its room before it answered. Pick another model in Settings: one that thinks \
                 less, or can write more."
                    .into(),
            )
        })?
    } else {
        reply.content
    };
    let advice = response::parse(&content, digest)?;
    Ok(Analysis {
        advice,
        model: reply.model.unwrap_or_else(|| model.to_string()),
        usage: reply.usage,
        candidates: digest.candidates.len(),
        partial,
    })
}

//! Checks against the real OpenRouter API. They need the network but no API
//! key, and are left out of a normal run:
//!
//!     cargo test -p qs-advisor --test live -- --ignored

use qs_advisor::{Client, DEFAULT_MODEL, Error};

#[test]
#[ignore = "needs the network"]
fn the_default_model_is_offered_with_structured_outputs() {
    let models = Client::new("")
        .models()
        .expect("the model list loads over TLS");
    assert!(models.len() > 20, "only {} models listed", models.len());

    let default = models
        .iter()
        .find(|m| m.id == DEFAULT_MODEL)
        .unwrap_or_else(|| {
            panic!(
                "{DEFAULT_MODEL} is no longer offered with structured outputs; pick a new default"
            )
        });
    assert!(default.context >= 200_000, "context is {}", default.context);
    // Without these an answer is cut off while the model is still thinking.
    assert!(
        default.max_output >= 32_000,
        "{} tokens",
        default.max_output
    );
    assert!(
        default.efforts.iter().any(|e| e == "low"),
        "{:?}",
        default.efforts
    );
    assert!(
        default.prompt_per_m > 0.0 && default.prompt_per_m < 5.0,
        "price is {}",
        default.prompt_per_m
    );
}

#[test]
#[ignore = "needs the network"]
fn a_made_up_key_is_rejected_as_unauthorized() {
    let err = Client::new("sk-or-v1-not-a-real-key")
        .key_info()
        .unwrap_err();
    assert!(matches!(err, Error::Unauthorized), "{err:?}");
    assert!(!err.to_string().contains("not-a-real-key"));
}

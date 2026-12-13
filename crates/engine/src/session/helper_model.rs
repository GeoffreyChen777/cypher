//! Where a helper completion runs — a progress reading, an automatic title,
//! Context recovery's summary, the handoff summary: text in, text out, no
//! tools, nothing kept.
//!
//! A model the background service serves ([`service_model`]) goes there
//! ([`crate::session::model_service`]): one long-lived process for all of
//! them. Anything else — no model named (the harness default), the mock
//! harness, or a Runtime without the service — runs as before, a one-shot
//! run of the harness ([`crate::session::titles::collect_text`]).
//!
//! An Antigravity run's helpers never run on agy (a whole agy session, on the
//! owner's agy quota, per reading): they pick from Pi's catalogue
//! ([`helper_harness`]) and answer only from the service; with no served model
//! they are skipped (docs/design/runtimes.md §15.18). With no served model
//! and the Claude runtime on the host, they fall back to its smallest Claude
//! model through the service ([`smallest_claude_model`], round 7 A13); only
//! when that answers nothing (no subscription signed in) are they skipped.

use std::time::Duration;

use cypher_proto::{
    CLAUDE_SUBSCRIPTION_PROVIDER, HarnessId, Model, ReasoningLevel, RunRequest, SandboxLevel,
    claude_subscription_model,
};

use crate::EngineError;
use crate::registry::HarnessRegistry;
use crate::session::model_service::{Completion, ServiceError};

/// Why an Antigravity run's helper completion was refused: the service
/// serves no model for it. Deterministic until the owner sets a title model,
/// so callers stop retrying and say so ([`is_agy_unserved`]).
pub(crate) const AGY_UNSERVED: &str = "no helper model for an Antigravity run: the background \
     model service serves none (set a title model)";

/// Whether `error` is [`AGY_UNSERVED`].
pub(crate) fn is_agy_unserved(error: &EngineError) -> bool {
    matches!(error, EngineError::Other(message) if message == AGY_UNSERVED)
}

/// The model id the service answers for `model` picked on `harness`, or
/// `None` when the service does not serve it:
/// - a Claude-subscription model (`claude-bridge/<id>`, or a bare Claude
///   Code id on the Claude runtime) as `claude-bridge/<id>`, which the
///   service runs as the Agent SDK's one-off query;
/// - a Pi model (`provider/model`) as it is.
pub(crate) fn service_model(harness: HarnessId, model: &str) -> Option<String> {
    if claude_subscription_model(model).is_some() {
        return Some(model.to_owned());
    }
    // An Antigravity model is agy's own: the service never serves it.
    if model.starts_with(cypher_harness::agy::wire::MODEL_PREFIX) {
        return None;
    }
    match harness {
        HarnessId::ClaudeCode if !model.is_empty() && !model.contains('/') => {
            Some(format!("{CLAUDE_SUBSCRIPTION_PROVIDER}/{model}"))
        }
        HarnessId::Pi
            if model
                .split_once('/')
                .is_some_and(|(provider, id)| !provider.is_empty() && !id.is_empty()) =>
        {
            Some(model.to_owned())
        }
        _ => None,
    }
}

/// The Claude subscription's smallest model in the Claude runtime's
/// catalogue, as the service names it (`claude-bridge/<id>`): the first
/// small tier (haiku, …), else the catalogue's last (it lists largest
/// first). `None` with no Claude models on the host.
pub(crate) fn smallest_claude_model(models: &[Model]) -> Option<String> {
    let small = models
        .iter()
        .find(|m| crate::session::titles::is_callable_small_tier(m));
    small
        .or(models.last())
        .map(|m| format!("{CLAUDE_SUBSCRIPTION_PROVIDER}/{}", m.id))
}

/// The harness whose catalogue a helper completion of a run on `harness`
/// picks its default model from: Pi's for an Antigravity run, else the
/// run's own.
pub(crate) fn helper_harness(harness: HarnessId) -> HarnessId {
    match harness {
        HarnessId::Antigravity => HarnessId::Pi,
        other => other,
    }
}

/// One helper completion of `prompt` on `model` (`None` = the harness's
/// default), bounded by `timeout`.
pub(crate) async fn complete(
    registry: &HarnessRegistry,
    harness_id: HarnessId,
    model: Option<&str>,
    prompt: String,
    cwd: &str,
    reasoning: Option<ReasoningLevel>,
    timeout: Duration,
) -> Result<String, EngineError> {
    let agy_run = harness_id == HarnessId::Antigravity;
    let harness_id = helper_harness(harness_id);
    if let (Some(service), Some(served)) = (
        registry.model_service(),
        model.and_then(|m| service_model(harness_id, m)),
    ) {
        let completion = Completion {
            model: served,
            system: String::new(),
            prompt: prompt.clone(),
            reasoning: reasoning.map(|_| "minimal"),
            timeout,
        };
        match service.complete(completion).await {
            Ok(text) => return Ok(text),
            // A Runtime without the service: the one-shot run below.
            Err(ServiceError::Unavailable) => {}
            Err(err) => return Err(EngineError::Other(err.to_string())),
        }
    }
    if agy_run {
        // No served model: the Claude subscription's smallest model, when the
        // host has the Claude runtime (round 7 A13). It answers only with a
        // signed-in subscription; anything else is "unserved", so the
        // caller stops and Settings → Titles keeps its hint.
        if let Some(service) = registry.model_service() {
            let claude = match registry.resolve(HarnessId::ClaudeCode) {
                Ok(harness) => harness.models().await.unwrap_or_default(),
                Err(_) => Vec::new(),
            };
            if let Some(served) = smallest_claude_model(&claude) {
                let completion = Completion {
                    model: served.clone(),
                    system: String::new(),
                    prompt,
                    reasoning: reasoning.map(|_| "minimal"),
                    timeout,
                };
                match service.complete(completion).await {
                    Ok(text) => return Ok(text),
                    Err(err) => {
                        tracing::info!(model = %served, error = %err, "no Claude subscription answer for an Antigravity helper");
                    }
                }
            }
        }
        // Never a one-shot run: not on agy, and not a whole Pi agent either.
        return Err(EngineError::Other(AGY_UNSERVED.into()));
    }
    let harness = registry.resolve(harness_id)?;
    let request = RunRequest {
        prompt,
        harness: Some(harness_id),
        model: model.map(str::to_owned),
        reasoning,
        model_options: serde_json::Map::new(),
        cwd: cwd.to_owned(),
        sandbox: SandboxLevel::ReadOnly,
        auto_approve: true,
        attachments: Vec::new(),
        pending_attachments: Vec::new(),
        resume: None,
        worktree: None,
    };
    tokio::time::timeout(
        timeout,
        crate::session::titles::collect_text(harness.as_ref(), request),
    )
    .await
    .map_err(|_| EngineError::Other(format!("no answer within {}s", timeout.as_secs())))?
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(id: &str, label: &str) -> Model {
        Model {
            group_detail: None,
            id: id.into(),
            label: label.into(),
            description: None,
            reasoning_levels: vec![],
            options: vec![],
        }
    }

    #[test]
    fn an_agy_helper_falls_back_to_the_smallest_claude_model() {
        let claude = [
            model("claude-opus-5-5", "Opus 5.5"),
            model("claude-sonnet-5-5", "Sonnet 5.5"),
            model("claude-haiku-5-5", "Haiku 5.5"),
        ];
        assert_eq!(
            smallest_claude_model(&claude).as_deref(),
            Some("claude-bridge/claude-haiku-5-5")
        );
        // The service serves what it names.
        let served = smallest_claude_model(&claude).unwrap();
        assert_eq!(
            service_model(HarnessId::Pi, &served).as_deref(),
            Some(served.as_str())
        );
        // No small tier: the catalogue's last; no Claude models: none (the hint stays).
        assert_eq!(
            smallest_claude_model(&claude[..2]).as_deref(),
            Some("claude-bridge/claude-sonnet-5-5")
        );
        assert_eq!(smallest_claude_model(&[]), None);
    }

    #[test]
    fn the_service_serves_pi_and_claude_subscription_models_only() {
        let cases = [
            (
                HarnessId::Pi,
                "openai/gpt-5-mini",
                Some("openai/gpt-5-mini"),
            ),
            (
                HarnessId::Pi,
                "claude-bridge/claude-haiku-4-5",
                Some("claude-bridge/claude-haiku-4-5"),
            ),
            (
                HarnessId::ClaudeCode,
                "claude-haiku-4-5",
                Some("claude-bridge/claude-haiku-4-5"),
            ),
            (
                HarnessId::ClaudeCode,
                "claude-bridge/claude-haiku-4-5",
                Some("claude-bridge/claude-haiku-4-5"),
            ),
            (HarnessId::Pi, "gpt-5-mini", None),
            (HarnessId::Pi, "openai/", None),
            (HarnessId::Mock, "mock/model", None),
            (HarnessId::ClaudeCode, "openai/gpt-5", None),
            (HarnessId::Pi, "antigravity/gemini-4-hydrogen", None),
            (
                HarnessId::Antigravity,
                "antigravity/gemini-4-hydrogen",
                None,
            ),
            (HarnessId::Antigravity, "gemini-4-hydrogen", None),
        ];
        for (harness, model, expected) in cases {
            assert_eq!(
                service_model(harness, model).as_deref(),
                expected,
                "{harness:?} {model}"
            );
        }
    }
}

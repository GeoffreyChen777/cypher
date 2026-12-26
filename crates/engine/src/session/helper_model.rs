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
//! Which model runs them ([`pick`], owner decision 2026-12-13, agy round 8;
//! the table is `protocol/vectors/helper-model-v1.json`): a title model set
//! in Settings → Titles wins; else the smallest model of the chat's own
//! provider that [`HELPER_PROVIDERS`] matches; else the chat's own model. An
//! Antigravity chat's pick runs on unmodified agy itself, as a one-shot ACP
//! session with no tools (Antigravity terms cl. 6, docs/design/runtimes.md
//! §16): a title or a reading for Cypher's own page, never a model proxy for
//! another agent.

use std::time::Duration;

use cypher_proto::{
    CLAUDE_SUBSCRIPTION_PROVIDER, HarnessId, Model, ReasoningLevel, RunRequest, SandboxLevel,
    claude_subscription_model,
};

use crate::EngineError;
use crate::registry::HarnessRegistry;
use crate::session::model_service::{Completion, ServiceError};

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

/// One row of the helper-model table: the provider ids it applies to (`*`:
/// every provider no other row names) and its small-model patterns, in order
/// of preference (`protocol/vectors/helper-model-v1.json` `providers`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct HelperProviders {
    pub providers: &'static [&'static str],
    pub small: &'static [&'static str],
}

/// Tokens that make a catalogue row a variant that is not callable alone
/// (`gpt-6-mini-openai-compact`): never picked.
pub(crate) const HELPER_EXCLUDE: &[&str] = &["compact", "internal"];

/// The small-model patterns per provider (the vector's `providers`).
pub(crate) const HELPER_PROVIDERS: &[HelperProviders] = &[
    HelperProviders {
        providers: &[CLAUDE_SUBSCRIPTION_PROVIDER, "anthropic"],
        small: &["haiku"],
    },
    HelperProviders {
        providers: &["openai", "openai-codex", "azure-openai-responses"],
        small: &["mini", "nano"],
    },
    HelperProviders {
        providers: &["google", "google-gemini-cli", "google-vertex"],
        small: &["flash lite", "flash"],
    },
    HelperProviders {
        providers: &[AGY_PROVIDER],
        small: &["hydrogen"],
    },
    HelperProviders {
        providers: &["*"],
        small: &[
            "haiku",
            "mini",
            "nano",
            "flash lite",
            "flash",
            "hydrogen",
            "lite",
            "small",
        ],
    },
];

/// An Antigravity chat's provider in the table.
const AGY_PROVIDER: &str = "antigravity";

/// The lowercase runs of letters and digits: `mini` is a token of
/// `gpt-6-mini`, never of `gemini`.
fn tokens(text: &str) -> Vec<String> {
    text.to_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|t| !t.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Whether `pattern`'s tokens appear contiguously in `haystack`.
fn has_run(haystack: &[String], pattern: &[String]) -> bool {
    !pattern.is_empty() && haystack.windows(pattern.len()).any(|w| w == pattern)
}

/// The chat's provider in the table: the Claude subscription on the Claude
/// runtime, `antigravity` on agy, the model id's `provider/` on Pi; `None`
/// when it can't be told (a Pi chat on its default model, the mock).
fn provider_of(harness: HarnessId, chat_model: Option<&str>) -> Option<String> {
    match harness {
        HarnessId::ClaudeCode => Some(CLAUDE_SUBSCRIPTION_PROVIDER.to_owned()),
        HarnessId::Antigravity => Some(AGY_PROVIDER.to_owned()),
        HarnessId::Pi => chat_model
            .and_then(|m| m.split_once('/'))
            .map(|(provider, _)| provider)
            .filter(|p| !p.is_empty())
            .map(str::to_owned),
        _ => None,
    }
}

/// The smallest model of `provider` that the table matches in `catalogue`
/// (Pi: only that provider's `provider/…` rows), or `None`.
fn smallest(provider: &str, pi: bool, catalogue: &[Model]) -> Option<String> {
    let row = HELPER_PROVIDERS
        .iter()
        .find(|row| row.providers.contains(&provider))
        .or_else(|| HELPER_PROVIDERS.iter().find(|row| row.providers == ["*"]))?;
    let exclude: Vec<Vec<String>> = HELPER_EXCLUDE.iter().map(|t| tokens(t)).collect();
    let candidates: Vec<(&Model, Vec<String>, Vec<String>)> = catalogue
        .iter()
        .filter_map(|m| {
            let own = if pi {
                m.id.strip_prefix(provider)?.strip_prefix('/')?
            } else {
                m.id.rsplit_once('/').map_or(m.id.as_str(), |(_, id)| id)
            };
            let (id, label) = (tokens(own), tokens(&m.label));
            let excluded = exclude
                .iter()
                .any(|x| has_run(&id, x) || has_run(&label, x));
            (!own.is_empty() && !excluded).then_some((m, id, label))
        })
        .collect();
    row.small.iter().find_map(|pattern| {
        let pattern = tokens(pattern);
        candidates
            .iter()
            .find(|(_, id, label)| has_run(id, &pattern) || has_run(label, &pattern))
            .map(|(m, _, _)| m.id.clone())
    })
}

/// Whether `model` names an Antigravity model (`antigravity/<id>`).
pub(crate) fn is_antigravity_model(model: &str) -> bool {
    model
        .trim()
        .strip_prefix(cypher_harness::agy::wire::MODEL_PREFIX)
        .is_some_and(|id| !id.is_empty())
}

/// Route an explicitly configured Automatic titles model (titles and progress
/// readings for Cypher's own UI only — Context recovery and handoff summaries
/// keep [`crate::registry::one_shot_route`] and never route to Antigravity).
/// `antigravity/<id>` runs on unmodified `agy` as a tool-less one-shot ACP
/// session; `claude-bridge/<id>` on the Claude runtime; everything else on Pi.
pub(crate) fn route_title_model(model: &str) -> (HarnessId, String) {
    let trimmed = model.trim();
    if let Some(agy) = trimmed
        .strip_prefix(cypher_harness::agy::wire::MODEL_PREFIX)
        .filter(|id| !id.is_empty())
    {
        return (HarnessId::Antigravity, agy.to_owned());
    }
    crate::registry::one_shot_route(trimmed)
}

/// Where a helper completion of a chat on `harness` (its current model
/// `chat_model`) runs, and on which model (`None`: the runtime's default):
/// 1. `title_model` (Settings → Agents → Automatic titles), when set, routed
///    via [`route_title_model`];
/// 2. else the smallest model of the chat's own provider in `catalogue`
///    (the runtime's model list) that [`HELPER_PROVIDERS`] matches;
/// 3. else the chat's own model.
pub(crate) fn pick(
    harness: HarnessId,
    chat_model: Option<&str>,
    title_model: Option<&str>,
    catalogue: &[Model],
) -> (HarnessId, Option<String>) {
    if let Some(model) = title_model.filter(|m| !m.trim().is_empty()) {
        let (harness, model) = route_title_model(model);
        return (harness, Some(model));
    }
    let small = provider_of(harness, chat_model)
        .and_then(|provider| smallest(&provider, harness == HarnessId::Pi, catalogue));
    (harness, small.or_else(|| chat_model.map(str::to_owned)))
}

/// [`pick`] over the chat's runtime's own model list (cached by each
/// harness; not fetched when a title model is set).
pub(crate) async fn pick_for(
    registry: &HarnessRegistry,
    harness: HarnessId,
    chat_model: Option<&str>,
    title_model: Option<&str>,
) -> (HarnessId, Option<String>) {
    let catalogue = if title_model.is_some_and(|m| !m.trim().is_empty()) {
        Vec::new()
    } else {
        match registry.resolve(harness) {
            Ok(runtime) => runtime.models().await.unwrap_or_default(),
            Err(err) => {
                tracing::debug!(error = %err, "helper model catalogue unavailable");
                Vec::new()
            }
        }
    };
    pick(harness, chat_model, title_model, &catalogue)
}

/// Short pause before retrying a configured helper model once on a potentially
/// transient failure (never spent on permanent config errors or timeouts).
pub(crate) const CONFIGURED_RETRY_DELAY: Duration = Duration::from_millis(250);

/// Whether a helper completion error won't be cured by an immediate retry:
/// a missing/unconfigured model, unavailable runtime, or a request that
/// already spent its full timeout budget.
pub(crate) fn skip_configured_retry(err: &EngineError) -> bool {
    match err {
        EngineError::Harness(
            cypher_harness::HarnessError::NotInstalled(_)
            | cypher_harness::HarnessError::Unsupported(_),
        ) => true,
        _ => {
            let msg = err.to_string().to_ascii_lowercase();
            [
                "unknown model",
                "model not found",
                "not configured",
                "no api key",
                "model must be provider/model",
                "not reachable",
                "runtime is unavailable",
                "could not start",
                "timed out",
                "did not answer within",
                "no answer within",
            ]
            .iter()
            .any(|needle| msg.contains(needle))
        }
    }
}

/// Try a helper completion on an explicitly configured `configured_model`, with
/// at most one quick retry for potentially transient failures. Returns
/// `Ok(value)` once `parse` accepts the model's answer, or `Err(reason)` when
/// the configured model could not produce a usable answer (so the caller can
/// switch Automatic titles back to Automatic and fall back immediately).
pub(crate) async fn try_configured<T>(
    registry: &HarnessRegistry,
    configured_model: &str,
    prompt: &str,
    cwd: &str,
    reasoning: Option<ReasoningLevel>,
    timeout: Duration,
    mut parse: impl FnMut(&str) -> Option<T>,
) -> Result<T, String> {
    let (harness_id, model) = route_title_model(configured_model);
    let mut last_reason = String::new();
    for attempt in 0..2 {
        match complete(
            registry,
            harness_id,
            Some(&model),
            prompt.to_owned(),
            cwd,
            reasoning,
            timeout,
        )
        .await
        {
            Ok(raw) => {
                if let Some(parsed) = parse(&raw) {
                    return Ok(parsed);
                }
                last_reason = "empty or unreadable response".to_owned();
                tracing::warn!(
                    attempt = attempt + 1,
                    model = configured_model,
                    "configured helper model returned an unusable answer"
                );
            }
            Err(err) => {
                last_reason = err.to_string();
                tracing::warn!(
                    attempt = attempt + 1,
                    model = configured_model,
                    error = %err,
                    "configured helper model attempt failed"
                );
                if skip_configured_retry(&err) {
                    break;
                }
            }
        }
        if attempt == 0 {
            tokio::time::sleep(CONFIGURED_RETRY_DELAY).await;
        }
    }
    Err(last_reason)
}

/// One helper completion of `prompt` on `model` (`None` = the harness's
/// default), bounded by `timeout`. Logged once at info with the runtime, the
/// model, where it ran (`service` or a `one-shot` run of the harness) and how
/// long it took — no prompt or answer text — so which model names a chat, and
/// what each agy helper session costs, can be read off the engine log.
pub(crate) async fn complete(
    registry: &HarnessRegistry,
    harness_id: HarnessId,
    model: Option<&str>,
    prompt: String,
    cwd: &str,
    reasoning: Option<ReasoningLevel>,
    timeout: Duration,
) -> Result<String, EngineError> {
    let started = std::time::Instant::now();
    let (via, result) =
        complete_via(registry, harness_id, model, prompt, cwd, reasoning, timeout).await;
    tracing::info!(
        harness = ?harness_id,
        model = model.unwrap_or("default"),
        via,
        ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        ok = result.is_ok(),
        "helper completion"
    );
    result
}

/// [`complete`], with where it ran: `"service"` or `"one-shot"`.
async fn complete_via(
    registry: &HarnessRegistry,
    harness_id: HarnessId,
    model: Option<&str>,
    prompt: String,
    cwd: &str,
    reasoning: Option<ReasoningLevel>,
    timeout: Duration,
) -> (&'static str, Result<String, EngineError>) {
    // An Antigravity chat's helper runs on agy itself (the service never
    // serves agy's models): the one-shot run below.
    if harness_id != HarnessId::Antigravity
        && let (Some(service), Some(served)) = (
            registry.model_service(),
            model.and_then(|m| service_model(harness_id, m)),
        )
    {
        let completion = Completion {
            model: served,
            system: String::new(),
            prompt: prompt.clone(),
            reasoning: reasoning.map(|_| "minimal"),
            timeout,
        };
        match service.complete(completion).await {
            Ok(text) => return ("service", Ok(text)),
            // A Runtime without the service: the one-shot run below.
            Err(ServiceError::Unavailable) => {}
            Err(err) => return ("service", Err(EngineError::Other(err.to_string()))),
        }
    }
    let harness = match registry.resolve(harness_id) {
        Ok(harness) => harness,
        Err(err) => return ("one-shot", Err(err.into())),
    };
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
    let answer = tokio::time::timeout(
        timeout,
        crate::session::titles::collect_text(harness.as_ref(), request),
    )
    .await
    .map_err(|_| EngineError::Other(format!("no answer within {}s", timeout.as_secs())))
    .and_then(|answer| answer);
    ("one-shot", answer)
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

    fn vector() -> serde_json::Value {
        serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../protocol/vectors/helper-model-v1.json"
        )))
        .unwrap()
    }

    fn harness(key: &str) -> HarnessId {
        match key {
            "claude" => HarnessId::ClaudeCode,
            "pi" => HarnessId::Pi,
            "agy" => HarnessId::Antigravity,
            other => panic!("runtime {other}"),
        }
    }

    /// The engine's table is the vector's.
    #[test]
    fn the_helper_table_matches_the_vector() {
        let vector = vector();
        let strings = |v: &serde_json::Value| -> Vec<String> {
            v.as_array()
                .unwrap()
                .iter()
                .map(|s| s.as_str().unwrap().to_owned())
                .collect()
        };
        assert_eq!(strings(&vector["exclude"]), HELPER_EXCLUDE);
        let rows = vector["providers"].as_array().unwrap();
        assert_eq!(rows.len(), HELPER_PROVIDERS.len());
        for (theirs, ours) in rows.iter().zip(HELPER_PROVIDERS) {
            assert_eq!(strings(&theirs["providers"]), ours.providers);
            assert_eq!(strings(&theirs["small"]), ours.small);
        }
        // The `*` row is last, so a named provider never falls to it.
        assert_eq!(HELPER_PROVIDERS.last().unwrap().providers, ["*"]);
    }

    /// Every case of the vector through [`pick`]: Claude, Pi on OpenAI,
    /// the ChatGPT subscription, the Anthropic API, Google, a gateway and
    /// Devin, agy; no match → the chat's own model; a title model wins.
    #[test]
    fn helper_model_vectors() {
        let vector = vector();
        let cases = vector["cases"].as_array().unwrap();
        assert!(cases.len() >= 12);
        for case in cases {
            let name = case["name"].as_str().unwrap();
            let catalogue: Vec<Model> = case["catalogue"]
                .as_array()
                .unwrap()
                .iter()
                .map(|m| model(m["id"].as_str().unwrap(), m["label"].as_str().unwrap()))
                .collect();
            let got = pick(
                harness(case["runtime"].as_str().unwrap()),
                case["chatModel"].as_str(),
                case["titleModel"].as_str(),
                &catalogue,
            );
            let expect = (
                harness(case["expect"]["runtime"].as_str().unwrap()),
                case["expect"]["model"].as_str().map(str::to_owned),
            );
            assert_eq!(got, expect, "{name}");
        }
    }

    /// The mock (or any runtime outside the table) keeps the chat's model.
    #[test]
    fn a_runtime_without_a_provider_keeps_the_chats_model() {
        let catalogue = [model("mock/mini", "mini")];
        assert_eq!(
            pick(HarnessId::Mock, Some("mock/model"), None, &catalogue),
            (HarnessId::Mock, Some("mock/model".into()))
        );
        // An empty title model is no title model.
        assert_eq!(
            pick(HarnessId::Pi, Some("openai/gpt-6"), Some(" "), &catalogue).1,
            Some("openai/gpt-6".into())
        );
    }

    #[test]
    fn route_title_model_handles_antigravity_without_changing_one_shot_route() {
        assert_eq!(
            route_title_model("antigravity/gemini-4-hydrogen"),
            (HarnessId::Antigravity, "gemini-4-hydrogen".to_owned())
        );
        assert_eq!(
            route_title_model("claude-bridge/claude-haiku-5-5"),
            (HarnessId::ClaudeCode, "claude-haiku-5-5".to_owned())
        );
        assert_eq!(
            route_title_model("openai/gpt-6-mini"),
            (HarnessId::Pi, "openai/gpt-6-mini".to_owned())
        );
        // Context recovery / handoff summaries still use `one_shot_route` and
        // must never route to Antigravity.
        assert_eq!(
            crate::registry::one_shot_route("antigravity/gemini-4-hydrogen"),
            (HarnessId::Pi, "antigravity/gemini-4-hydrogen".to_owned())
        );
        assert!(is_antigravity_model("antigravity/gemini-4-hydrogen"));
        assert!(!is_antigravity_model("antigravity/"));
        assert!(!is_antigravity_model("openai/gpt-6-mini"));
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

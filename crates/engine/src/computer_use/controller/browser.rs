//! Single-document isolated Chrome. No generic CDP/JS proxy. The engine is
//! the sole network client, and can fetch only the approved public page.
mod page;
mod process;
#[cfg(test)]
mod tests;

use super::{DesktopController, DesktopGuard, DesktopToolError, failed};
use crate::computer_use::{preview, tools};
use crate::util::lock;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use cypher_desktop_control::{DesktopAction, validate_batch};
use cypher_proto::{DesktopToolImage, DesktopToolReply};
use reqwest::Url;
use serde_json::{Value, json};
use std::net::Ipv4Addr;
use std::time::Duration;

pub(super) use page::Browser;
type Result<T> = std::result::Result<T, DesktopToolError>;
fn error(message: &str) -> DesktopToolError {
    DesktopToolError::ToolFailed(message.into())
}

const FETCH: &str = "Only one public HTTPS HTML document (200, UTF-8, <=1 MiB) is allowed. No redirection, credentials, private networks or attachments.";
const INVALID: &str = "Use open_browser with url, observe_browser, close_browser, or desktop_act target=isolated_browser with expectedGeneration and one supported action. No other fields.";
const ABSENT: &str =
    "No approved isolated page. Never substitute native input or replay an uncertain operation.";
const STALE: &str =
    "Stale isolated page generation. Use observe_browser and inspect the result first.";

fn public(ip: Ipv4Addr) -> bool {
    !matches!(
        ip.octets(),
        [0 | 10 | 127 | 224..=255, ..]
            | [100, 64..=127, ..]
            | [169, 254, ..]
            | [172, 16..=31, ..]
            | [192, 0, ..]
            | [192, 88, 99, _]
            | [192, 168, ..]
            | [198, 18..=19, ..]
            | [198, 51, 100, _]
            | [203, 0, 113, _]
            | [168, 63, 129, 16]
    )
}

async fn document(url: Url) -> Result<Vec<u8>> {
    #[cfg(test)]
    if url.domain() == Some("fixture.cu22.test") {
        return tests::fixture(url).await;
    }
    let domain = url.domain().ok_or_else(|| error(FETCH))?;
    // Absolute DNS name, no search suffix. Pin the TLS connection to one
    // validated IPv4 address. No proxy, redirects, cookies or second lookup.
    let absolute = format!("{domain}.");
    let addresses = tokio::net::lookup_host((absolute.as_str(), 443))
        .await
        .map_err(|_| error(FETCH))?;
    let addr = addresses
        .filter(|a| a.is_ipv4())
        .find(|a| matches!(a.ip(), std::net::IpAddr::V4(ip) if public(ip)))
        .ok_or_else(|| error(FETCH))?;
    fetch(url, addr, reqwest::Client::builder().https_only(true)).await
}

async fn fetch(
    url: Url,
    addr: std::net::SocketAddr,
    builder: reqwest::ClientBuilder,
) -> Result<Vec<u8>> {
    let client = builder
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .resolve(url.domain().ok_or_else(|| error(FETCH))?, addr)
        .timeout(Duration::from_secs(8))
        .build()
        .map_err(|_| error(FETCH))?;
    let mut response = client.get(url).send().await.map_err(|_| error(FETCH))?;
    if response.status() != reqwest::StatusCode::OK
        || response.remote_addr() != Some(addr)
        || response.headers().contains_key("content-disposition")
        || response.headers().contains_key("refresh")
        || response.headers().contains_key("content-security-policy")
        || !response
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|s| {
                s.split(';')
                    .next()
                    .is_some_and(|t| t.trim().eq_ignore_ascii_case("text/html"))
            })
    {
        return Err(error(FETCH));
    }
    let mut bytes = vec![];
    while let Some(chunk) = response.chunk().await.map_err(|_| error(FETCH))? {
        if bytes.len() + chunk.len() > 1024 * 1024 {
            return Err(error(FETCH));
        }
        bytes.extend_from_slice(&chunk);
    }
    if bytes.is_empty() || std::str::from_utf8(&bytes).is_err() {
        return Err(error(FETCH));
    }
    Ok(bytes)
}

enum Request {
    Open(Url),
    Observe,
    Close,
    Input(u64, DesktopAction),
}

impl Request {
    fn parse(tool: &str, args: Value) -> Result<Self> {
        match (
            tool,
            args["action"].as_str(),
            args.as_object().map(|m| m.len()),
        ) {
            ("desktop_windows", Some("open_browser"), Some(2)) => {
                let raw = args["url"].as_str().ok_or_else(|| error(INVALID))?;
                Ok(Self::Open(tools::browser_url(raw).map_err(failed)?))
            }
            ("desktop_windows", Some("observe_browser"), Some(1)) => Ok(Self::Observe),
            ("desktop_windows", Some("close_browser"), Some(1)) => Ok(Self::Close),
            ("desktop_act", None, Some(3))
                if args["target"] == "isolated_browser" && args["action"].is_object() =>
            {
                let generation = args["expectedGeneration"]
                    .as_u64()
                    .ok_or_else(|| error(STALE))?;
                let parsed = tools::parse_act_args(args).map_err(failed)?;
                validate_batch(&parsed.actions).map_err(failed)?;
                let action = parsed
                    .actions
                    .into_iter()
                    .next()
                    .ok_or_else(|| error(INVALID))?;
                page::validate(&action)?;
                Ok(Self::Input(generation, action))
            }
            _ => Err(error(INVALID)),
        }
    }
}

impl DesktopController {
    // Called after unregistering the actor. A driver could end its stream
    // while a primitive owns the page (and the slot temporarily looks empty).
    // In that case revoke the worker's admission token, not just the slot.
    pub(in crate::computer_use) fn retire_browser_run(&self, guard: &DesktopGuard) {
        let Some(serial) = lock(&self.inner.lock_state)
            .as_ref()
            .filter(|s| s.lock_id == guard.lock_id)
            .map(|s| s.serial.clone())
        else {
            return;
        };
        if let Ok(_exclusive) = serial.try_lock() {
            self.close_browser(guard);
        } else {
            self.inner.release_lock_by_id(
                guard.lock_id,
                super::ReleaseReason::TurnInterrupted,
                false,
            );
        }
    }

    fn close_browser(&self, guard: &DesktopGuard) -> bool {
        let owned = lock(&self.inner.lock_state)
            .as_mut()
            .filter(|s| s.lock_id == guard.lock_id)
            .and_then(|s| s.browser.take());
        owned.is_some()
    }

    fn check_browser(&self, guard: &DesktopGuard, tool: &str, grant: Option<&str>) -> Result<()> {
        guard.ensure_not_cancelled()?;
        self.inner
            .ensure_session_computer_use_enabled(guard.chat_id())?;
        if let Some(grant) = grant {
            self.verify_rpc(guard.chat_id(), tool, grant)?;
        }
        if self.inner.is_read_only_session(guard.chat_id()) {
            return Err(error("Isolated Chrome blocked in read-only mode."));
        }
        // A retained Esc guard is not itself proof that Accessibility is
        // still granted after the user tightens OS permissions.
        if !guard
            .backend
            .tcc_status()
            .is_ok_and(|s| s.macos_supported && s.accessibility)
        {
            self.close_browser(guard);
            return Err(error(
                "Isolated Chrome requires active Accessibility for physical Esc. Page closed.",
            ));
        }
        for id in [
            "com.google.Chrome",
            "com.google.chrome.for.testing",
            "com.google.Chrome.helper",
            "com.google.Chrome.helper.renderer",
        ] {
            guard
                .policy
                .check_app_target(None, Some("Google Chrome"), Some(id))
                .map_err(failed)?;
        }
        Ok(())
    }

    async fn approve_page(
        &self,
        guard: &DesktopGuard,
        url: &Url,
        call: Option<String>,
    ) -> Result<()> {
        let question = tools::browser_question(url.as_str(), call);
        let id = question.id.clone();
        let denied = || error("User denied Computer Use access to isolated Chrome.");
        let reply = self
            .inner
            .dispatch_approval(guard.chat_id(), vec![question])
            .map_err(|_| denied())?;
        let answers = tokio::select! {
            biased;
            _ = guard.async_cancel.cancelled() => return Err(denied()),
            reply = reply => reply.map_err(|_| denied())?,
        };
        if !matches!(&answers[..], [answer] if answer.question_id == id && answer.labels == [tools::BROWSER_ALLOW])
        {
            return Err(denied());
        }
        Ok(())
    }

    pub(super) async fn run_browser(
        &self,
        guard: &DesktopGuard,
        tool: &str,
        args: Value,
        call: Option<String>,
        grant: Option<&str>,
    ) -> Result<DesktopToolReply> {
        let request = Request::parse(tool, args)?;
        self.check_browser(guard, tool, grant)?;
        self.inner.ensure_esc_monitor_for_accessibility(guard)?;
        guard.update_hud(
            "Using Isolated Chrome (background)",
            Some("Isolated Chrome".into()),
        );
        let cancel = guard.cancel.clone();
        let job = match request {
            Request::Open(url) => {
                {
                    let slot = lock(&self.inner.lock_state);
                    let state = slot
                        .as_ref()
                        .filter(|s| s.lock_id == guard.lock_id)
                        .ok_or_else(|| error(ABSENT))?;
                    if state.browser.is_some() || state.awaiting_observation.is_some() {
                        return Err(error(
                            "Close the current page or resolve pending native evidence first.",
                        ));
                    }
                }
                self.approve_page(guard, &url, call).await?;
                self.check_browser(guard, tool, grant)?;
                let exe = tokio::task::spawn_blocking(process::executable)
                    .await
                    .map_err(|_| error(ABSENT))??;
                self.check_browser(guard, tool, grant)?;
                let bytes = tokio::select! {
                    biased;
                    _ = guard.async_cancel.cancelled() => return Err(error(ABSENT)),
                    result = tokio::time::timeout(Duration::from_secs(10), document(url.clone())) =>
                        result.map_err(|_| error(FETCH))??,
                };
                self.check_browser(guard, tool, grant)?;
                {
                    let mut slot = lock(&self.inner.lock_state);
                    let state = slot
                        .as_mut()
                        .filter(|s| s.lock_id == guard.lock_id)
                        .ok_or_else(|| error(ABSENT))?;
                    state.bound = None;
                    state.ui_refs.invalidate();
                    state.last_screenshot = None;
                    state.visual = None;
                    state.system_target = None;
                    // Closing a page cannot remove its untrusted instructions
                    // from the actor's context. Fence enhanced access for the
                    // rest of this principal, including after idle eviction.
                    let mut approvals = lock(&self.inner.approvals);
                    let session = approvals.entry(guard.chat_id().into()).or_default();
                    session.isolated_page = true;
                    session.allow_all_system = false;
                    session
                        .approved
                        .retain(|_, scope| !matches!(scope, super::AppScope::System(_)));
                }
                guard.backend.invalidate_refs();
                tokio::task::spawn_blocking(move || -> Result<_> {
                    let mut page = Browser::open(process::Pipe::launch(&exe, cancel)?, url, bytes)?;
                    let result = page.observe(None)?;
                    Ok((page, result))
                })
            }
            Request::Close => {
                if !self.close_browser(guard) {
                    return Err(error(ABSENT));
                }
                return Ok(DesktopToolReply::ok(
                    r#"{"deliveryRoute":"isolated_chrome","closed":true}"#,
                ));
            }
            _ => {
                let mut page = {
                    let mut slot = lock(&self.inner.lock_state);
                    let state = slot
                        .as_mut()
                        .filter(|s| s.lock_id == guard.lock_id)
                        .ok_or_else(|| error(ABSENT))?;
                    let page = state.browser.as_ref().ok_or_else(|| error(ABSENT))?;
                    if let Request::Input(generation, action) = &request {
                        if *generation != page.generation {
                            return Err(error(STALE));
                        }
                        page.check_focus(action)?;
                    }
                    state.browser.take().unwrap()
                };
                // Exclusive move: any failure, lost caller or late completion
                // destroys this target; there is no reconnect or retry path.
                tokio::task::spawn_blocking(move || -> Result<_> {
                    let action = match request {
                        Request::Input(_, a) => Some(a),
                        _ => None,
                    };
                    let result = page.observe(action)?;
                    Ok((page, result))
                })
            }
        };
        let (page, mut observation) = job.await.map_err(|_| error(ABSENT))??;
        self.check_browser(guard, tool, grant)?;
        let image = STANDARD
            .decode(&observation.image)
            .map_err(|_| error(ABSENT))?;
        let handle = {
            let mut slot = lock(&self.inner.lock_state);
            let state = slot
                .as_mut()
                .filter(|s| s.lock_id == guard.lock_id && !s.cancel.is_cancelled())
                .ok_or_else(|| error(ABSENT))?;
            state.browser = Some(page);
            preview::stage(
                guard.chat_id(),
                state.run.as_deref().unwrap_or_default(),
                &image,
            )
        };
        observation.payload["screenshot"]["screenshotPath"] = json!(handle);
        let mime = "image/png".to_string();
        self.inner.record_subrun_screenshot(
            guard.chat_id(),
            handle,
            observation.image.clone(),
            mime.clone(),
        );
        Ok(DesktopToolReply {
            text: observation.payload.to_string(),
            images: vec![DesktopToolImage {
                mime_type: mime,
                data: observation.image,
            }],
            is_error: false,
        })
    }
}

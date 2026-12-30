//! Strict, idempotent allowlists at the model → journal and legacy doc → UI
//! boundaries. Never attempt to spot secrets in arbitrary user/model text.
use serde_json::{Value, json};

pub fn desktop_action_name(raw: &str) -> Option<&str> {
    matches!(
        raw,
        "ax_press"
            | "ax_set_value"
            | "ax_menu"
            | "click"
            | "double_click"
            | "right_click"
            | "move_mouse"
            | "drag"
            | "scroll"
            | "type"
            | "type_text"
            | "hotkey"
            | "wait"
    )
    .then_some(raw)
}

fn action(item: &Value) -> Value {
    let name = item
        .get("type")
        .and_then(Value::as_str)
        .or_else(|| item.as_str())
        .and_then(desktop_action_name)
        .unwrap_or("action");
    json!({"type":name})
}

pub fn desktop_safe_input(input: &Value) -> Value {
    let mut out = json!({});
    if input["target"] == "isolated_browser" || input["browserUrl"].is_string() {
        out["target"] = json!("isolated_browser");
    }
    for key in [
        "windowId",
        "displayId",
        "maxDimension",
        "maxSteps",
        "generation",
    ] {
        if let Some(n) = input[key].as_u64() {
            out[key] = json!(n);
        }
    }
    for key in ["observe", "activate", "screenshotAfter", "inspectAfter"] {
        if let Some(b) = input[key].as_bool() {
            out[key] = json!(b);
        }
    }
    if matches!(
        input["focusMode"].as_str(),
        Some("foreground" | "background")
    ) {
        out["focusMode"] = input["focusMode"].clone();
    }
    if let Some(raw) = input.get("action") {
        out["action"] = if matches!(
            raw.as_str(),
            Some(
                "open_app"
                    | "open"
                    | "focus"
                    | "list"
                    | "open_browser"
                    | "observe_browser"
                    | "close_browser"
            )
        ) {
            raw.clone()
        } else {
            action(raw)
        };
    }
    if let Some(items) = input["actions"].as_array() {
        out["actions"] = Value::Array(items.iter().take(8).map(action).collect());
    }
    out
}

fn target(v: &Value) -> Value {
    json!({"windowId":v["windowId"].as_u64(),"isFocused":v["isFocused"].as_bool()})
}

fn project_route(source: &Value, out: &mut Value) {
    if matches!(
        source["deliveryRoute"].as_str(),
        Some(
            "background_ax"
                | "background_pid"
                | "guarded_foreground_fallback"
                | "foreground"
                | "mixed"
                | "isolated_chrome"
                | "system_input"
        )
    ) {
        out["deliveryRoute"] = source["deliveryRoute"].clone();
    }
}

pub fn desktop_safe_output(v: &Value) -> Value {
    let mut out = json!({});
    project_route(v, &mut out);
    if matches!(
        v["status"].as_str(),
        Some(
            "dispatched_unverified"
                | "waited"
                | "observed"
                | "not_sent_reobserve"
                | "resumed_reobserve"
                | "surface_changed"
                | "user_active"
        )
    ) {
        out["status"] = v["status"].clone();
    }
    if matches!(
        v["dispatch"].as_str(),
        Some("not_sent" | "dispatched_unverified" | "possibly_partial")
    ) {
        out["dispatch"] = v["dispatch"].clone();
    }
    if let Some(
        code @ ("decision.stopped"
        | "decision.cancelled"
        | "decision.escape"
        | "decision.timeout"
        | "decision.target-changed"
        | "decision.focus-changed"
        | "decision.still-blocked"
        | "decision.session-changed"
        | "decision.unavailable"
        | "surface.unverified"
        | "surface.generation"
        | "window.unbound"
        | "system.not-sent"
        | "system.user-active"
        | "system.yielded"
        | "system.interrupted"),
    ) = v["refusal"]["code"].as_str()
    {
        out["refusal"] = json!({"code":code,"repeated":v["refusal"]["repeated"].as_bool()});
    }
    for k in [
        "windowId",
        "displayId",
        "bytesLen",
        "excludedWindowCount",
        "nodeCount",
        "refCount",
        "steps",
        "parentImageCount",
        "maxSteps",
        "count",
    ] {
        if let Some(n) = v[k].as_u64() {
            out[k] = json!(n);
        }
    }
    for k in [
        "truncated",
        "aborted",
        "limitReached",
        "completed",
        "launched",
        "activated",
        "requestedActivation",
        "effectVerified",
        "goalVerified",
        "closed",
    ] {
        if let Some(b) = v[k].as_bool() {
            out[k] = json!(b);
        }
    }
    for k in ["window", "focused"] {
        if v[k].is_object() {
            out[k] = target(&v[k]);
        }
    }
    if let Some(windows) = v["windows"].as_array() {
        out["windows"] = Value::Array(windows.iter().take(12).map(target).collect());
    }
    if let Some(ids) = v["visibleWindowIds"].as_array() {
        let safe_ids: Vec<Value> = ids
            .iter()
            .take(12)
            .filter_map(Value::as_u64)
            .map(|id| json!(id))
            .collect();
        if !safe_ids.is_empty() {
            out["visibleWindowIds"] = Value::Array(safe_ids);
        }
    }
    if let Some(items) = v["completed"].as_array() {
        out["completed"] = Value::Array(items.iter().take(8).map(|item| {
            let mut step = json!({"actionKind":item["actionKind"].as_str().and_then(desktop_action_name).unwrap_or("action")});
            project_route(item,&mut step);
            if let Some(b) = item["requiresObservation"].as_bool() {
                step["requiresObservation"] = json!(b);
            }
            step
        }).collect());
    }
    let shot = v.get("screenshot").filter(|s| s.is_object()).unwrap_or(v);
    if let Some(handle) = v
        .get("finalScreenshotPath")
        .or_else(|| shot.get("screenshotPath"))
        .and_then(Value::as_str)
        .filter(|s| {
            s.strip_prefix("cu-preview:").is_some_and(|id| {
                id.len() == 36 && id.bytes().all(|c| c.is_ascii_hexdigit() || c == b'-')
            })
        })
    {
        out["screenshotPath"] = json!(handle);
    }
    if let (Some(w), Some(h)) = (
        shot["coordinateSpace"]["imageWidth"].as_u64(),
        shot["coordinateSpace"]["imageHeight"].as_u64(),
    ) {
        out["coordinateSpace"] = json!({"imageWidth":w,"imageHeight":h});
    }
    out
}

/// Only progress produced by the Computer Use step counter, not a harness's
/// arbitrary streamed output (which may contain AX text or a partial JSON result).
pub fn desktop_safe_progress(line: &str) -> Option<&str> {
    if line.len() > 200 {
        return None;
    }
    if line == "Starting desktop run" {
        return Some(line);
    }
    let (steps, label) = line.strip_prefix("Step ")?.split_once(" · ")?;
    let (a, b) = steps.split_once('/')?;
    if !(1..=40).contains(&a.parse::<u32>().ok()?) || !(1..=40).contains(&b.parse::<u32>().ok()?) {
        return None;
    }
    let valid = matches!(
        label,
        "Listing windows"
            | "Isolated Chrome"
            | "Opening application"
            | "Focusing window"
            | "desktop_act"
            | "desktop_inspect_ui"
            | "Capturing screenshot"
            | "Inspecting UI"
    ) || label
        .strip_prefix("desktop_act(")
        .and_then(|s| s.strip_suffix(')'))
        .is_some_and(|kinds| {
            kinds
                .split(", ")
                .all(|kind| desktop_action_name(kind).is_some())
        });
    valid.then_some(line)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn desktop_browser_only_projects_route_and_operation() {
        let open = json!({"action":"open_browser","url":"https://private/path"});
        assert_eq!(desktop_safe_input(&open), json!({"action":"open_browser"}));
        let page = json!({"deliveryRoute":"isolated_chrome","status":"observed","url":"private",
            "outline":[{"name":"private"}],"focusedRole":"private","generation":999});
        assert_eq!(
            desktop_safe_output(&page),
            json!({"deliveryRoute":"isolated_chrome","status":"observed"})
        );
        assert!(desktop_safe_progress("Step 1/25 · Isolated Chrome").is_some());
    }
    #[test]
    fn desktop_checkpoint_excludes_window_content_refs_and_decision_details() {
        let safe = desktop_safe_output(&json!({"status":"resumed_reobserve","dispatch":"not_sent",
            "surface":{"stamp":"PRIVATE","decision":"PRIVATE"},"generation":431,
            "imageGeneration":456,"outline":"PRIVATE","summary":"PRIVATE",
            "refusal":{"code":"decision.stopped","repeated":true,"text":"PRIVATE"}}));
        assert_eq!(
            safe,
            json!({"status":"resumed_reobserve","dispatch":"not_sent",
            "refusal":{"code":"decision.stopped","repeated":true}})
        );
        assert_eq!(
            desktop_safe_output(&json!({"dispatch":"PRIVATE","refusal":{"code":"PRIVATE"}})),
            json!({})
        );
    }

    #[test]
    fn desktop_system_input_does_not_persist_the_observation_or_ticket() {
        let out = desktop_safe_output(&json!({
            "deliveryRoute":"system_input","status":"dispatched_unverified","effectVerified":false,
            "guidance":"private", "outline":"private", "visualGeneration":123,
            "completed":[{"actionKind":"click","deliveryRoute":"system_input","point":"private"}]
        }));
        assert_eq!(out["deliveryRoute"], "system_input");
        assert_eq!(out["completed"][0]["deliveryRoute"], "system_input");
        assert_eq!(out["effectVerified"], false);
        assert!(!out.to_string().contains("private"));
        assert!(out.get("visualGeneration").is_none());
        assert_eq!(
            desktop_safe_output(&json!({"status":"not_sent_reobserve"})),
            json!({"status":"not_sent_reobserve"})
        );
    }
    #[test]
    fn desktop_route_is_allowlisted_without_receipt_or_error_text() {
        let value = json!({"status":"dispatched_unverified","effectVerified":false,
            "deliveryRoute":"mixed","guidance":"secret","completed":[
                {"actionKind":"ax_press","deliveryRoute":"background_ax","requiresObservation":true,"title":"secret"},
                {"actionKind":"click","deliveryRoute":"background_pid","point":"secret"}]});
        let out = desktop_safe_output(&value);
        assert_eq!(out["deliveryRoute"], "mixed");
        assert_eq!(out["completed"][0]["deliveryRoute"], "background_ax");
        assert_eq!(out["completed"][1]["deliveryRoute"], "background_pid");
        assert_eq!(out["effectVerified"], false);
        assert!(!out.to_string().contains("secret"));
        assert_eq!(
            desktop_safe_output(&json!({"deliveryRoute":"secret","status":"secret",
            "completed":[{"actionKind":"secret","deliveryRoute":"secret","requiresObservation":"secret"}]})),
            json!({"completed":[{"actionKind":"action"}]})
        );
    }
    #[test]
    fn no_free_text_or_paths_survive_desktop_projection() {
        let data = json!({"goal":"secret","summary":"secret","outline":"secret","error":"secret",
            "screenshotPath":"/secret","inspectAfter":true,"actions":[{"type":"ax_menu","path":["secret"]},{"type":"secret"}],
            "window":{"windowId":5,"title":"secret"},"completed":[{"actionKind":"secret"}]});
        for projected in [desktop_safe_input(&data), desktop_safe_output(&data)] {
            assert!(!projected.to_string().contains("secret"));
        }
        assert_eq!(desktop_safe_input(&data)["inspectAfter"], true);
        assert_eq!(desktop_safe_output(&data)["window"]["windowId"], 5);
        assert!(desktop_safe_progress("Step 2/10 · desktop_act(ax_menu, type_text)").is_some());
        assert!(desktop_safe_progress("Step 2/10 · desktop_act(secret)").is_none());
    }
}

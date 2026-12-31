//! Catalog, model and ref loads.

use super::*;

/// The harness whose `ListModels` answers for `harness`: a `claude-code`
/// chat's models are Pi's Claude-subscription rows ([`native_claude_models`]).
pub(super) fn catalog_harness(harness: HarnessId) -> HarnessId {
    match harness {
        HarnessId::ClaudeCode => HarnessId::Pi,
        other => other,
    }
}

/// How long a failed catalog load waits before it is tried again on its own:
/// 2 s, doubling to a minute. The chip names its model from these lists, so a
/// load that failed while the host was still starting (its Runtime
/// installing, Pi slow to list) must not wait for the picker to be opened
/// (docs/design/commands.md §14.3).
pub fn catalog_retry_delay(attempts: u32) -> std::time::Duration {
    let doubling = 2u64 << attempts.saturating_sub(1).min(5);
    std::time::Duration::from_secs(doubling.min(60))
}

/// The catalog loads that failed: the harness list (`None`) and each
/// harness's models, with how often and until when.
#[derive(Default)]
pub(super) struct CatalogRetries {
    failed: HashMap<Option<HarnessId>, (u32, std::time::Instant)>,
}

impl CatalogRetries {
    /// A load of `slot` failed at `now`: how long until it may run again.
    pub(super) fn failed(
        &mut self,
        slot: Option<HarnessId>,
        now: std::time::Instant,
    ) -> std::time::Duration {
        let entry = self.failed.entry(slot).or_insert((0, now));
        entry.0 = entry.0.saturating_add(1);
        let delay = catalog_retry_delay(entry.0);
        entry.1 = now + delay;
        delay
    }

    /// Whether a failed `slot` may load again at `now` (one that never
    /// failed may).
    pub(super) fn due(&self, slot: Option<HarnessId>, now: std::time::Instant) -> bool {
        self.failed.get(&slot).is_none_or(|(_, at)| now >= *at)
    }

    pub(super) fn succeeded(&mut self, slot: Option<HarnessId>) {
        self.failed.remove(&slot);
    }

    pub(super) fn clear(&mut self) {
        self.failed.clear();
    }
}

impl Pickers {
    /// Render again once a failed load's wait is over, so the eager loads
    /// in [`Pickers::render`] try it again.
    fn wake_after(&self, delay: std::time::Duration, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            this.update(cx, |_, cx| cx.notify()).ok();
        })
        .detach();
    }

    pub(super) fn ensure_harnesses(&mut self, force: bool, cx: &mut Context<Self>) {
        self.sync_catalog_owner(cx);
        // Non-forced (the render loop's eager kick) only loads from Idle: an
        // Error that could re-trigger a load would flip back to Loading
        // before the retry row ever painted (and spam the engine); Retry
        // resets to Idle. FORCED refreshes (a Settings → Agents toggle, a
        // picker open) reload through Ready/Error too — the enabled set just
        // changed under the cache, which otherwise served the boot-time
        // catalog until restart (user report). Stale-while-revalidate: loaded
        // rows stay on screen while the fresh catalog lands.
        let reload = match self.harnesses {
            Loadable::Idle => true,
            Loadable::Loading => false,
            Loadable::Ready(_) => force,
            // A failure is retried on its own once its wait is over.
            Loadable::Error(_) => force || self.retries.due(None, std::time::Instant::now()),
        };
        if !reload {
            return;
        }
        let Some(engine) = self.engine(cx) else {
            return;
        };
        let target = self.space_target(cx);
        let generation = self.model_generation;
        if !matches!(self.harnesses, Loadable::Ready(_)) {
            self.harnesses = Loadable::Loading;
        }
        // A forced reload follows a Settings change (Antigravity turned on
        // or off, signed in or out): ask for its rows again.
        if force
            && !matches!(
                self.models.get(&HarnessId::Antigravity),
                Some(Loadable::Loading)
            )
        {
            self.models.remove(&HarnessId::Antigravity);
            self.retries.succeeded(Some(HarnessId::Antigravity));
        }
        self.load_task = Some(cx.spawn(async move |this, cx| {
            let mut params = serde_json::Map::new();
            if let Some(target) = &target {
                params.insert(
                    "targetDeviceId".into(),
                    serde_json::Value::String(target.clone()),
                );
            }
            let result = engine
                .client()
                .call(methods::LIST_HARNESSES, serde_json::Value::Object(params))
                .await;
            this.update(cx, |pickers, cx| {
                if generation != pickers.model_generation {
                    return;
                }
                pickers.harnesses = match result {
                    Ok(value) => match serde_json::from_value::<Vec<HarnessDescriptor>>(value) {
                        Ok(list) => Loadable::Ready(list),
                        Err(err) => Loadable::Error(err.to_string()),
                    },
                    Err(err) => Loadable::Error(err.to_string()),
                };
                if matches!(pickers.harnesses, Loadable::Error(_)) {
                    let delay = pickers.retries.failed(None, std::time::Instant::now());
                    pickers.wake_after(delay, cx);
                } else {
                    pickers.retries.succeeded(None);
                }
                pickers.prefetch_models(cx);
                cx.notify();
            })
            .ok();
        }));
    }

    /// Kick a model load for the effective harness AND every offered one, in
    /// parallel — by the time the user opens the picker (or switches rail
    /// tabs) the lists are already there, instead of a per-selection
    /// "Loading models…" round-trip. Each `ensure_models` call is guarded by
    /// its slot state, so re-running this every catalog load/render is free.
    pub(super) fn prefetch_models(&mut self, cx: &mut Context<Self>) {
        let mut targets: Vec<HarnessId> = match self.harnesses.ready() {
            Some(list) => offered_harnesses(list).iter().map(|d| d.id).collect(),
            None => Vec::new(),
        };
        // The committed chat's harness may be outside the offered set (e.g.
        // disabled after the chat was created) — its models still matter.
        // Retired harnesses have no driver to list models from. A Claude
        // chat's models come from Pi's catalog ([`native_claude_models`]).
        if let Some(effective) = self.effective_harness(cx).map(catalog_harness)
            && matches!(
                effective,
                HarnessId::Pi | HarnessId::Mock | HarnessId::Antigravity
            )
            && !targets.contains(&effective)
        {
            targets.push(effective);
        }
        // Antigravity is never in the host's harness list (docs/design/
        // antigravity.md §9): its rows are asked for whenever the host has a
        // catalog, and its group shows only when they come back.
        if self.harnesses.ready().is_some() && !targets.contains(&HarnessId::Antigravity) {
            targets.push(HarnessId::Antigravity);
        }
        for harness in targets {
            self.ensure_models(harness, cx);
        }
    }

    pub(super) fn ensure_models(&mut self, harness: HarnessId, cx: &mut Context<Self>) {
        // The `claude-code` slot is filled from Pi's list (`load_models`).
        let harness = catalog_harness(harness);
        // Absent or Idle, or failed and its wait over ([`CatalogRetries`]) —
        // same render-loop hazard as `ensure_harnesses`; the retry row
        // clears the map to re-arm at once.
        let due = self.retries.due(Some(harness), std::time::Instant::now());
        if self.models.get(&harness).is_some_and(|slot| match slot {
            Loadable::Idle => false,
            Loadable::Error(_) => !due,
            Loadable::Loading | Loadable::Ready(_) => true,
        }) {
            return;
        }
        if self.engine(cx).is_none() {
            return;
        }
        self.models.insert(harness, Loadable::Loading);
        self.load_models(harness, cx);
    }

    /// Stale-while-revalidate for the opened model menu: every catalog that
    /// already loaded is fetched again behind the rows on screen. The engine
    /// answers from its own cache unless the host's Runtime or providers
    /// changed, so a reopen costs one round trip and never a skeleton; a
    /// failed refresh keeps the rows that were already usable.
    pub(super) fn revalidate_ready_models(&mut self, cx: &mut Context<Self>) {
        let ready: Vec<HarnessId> = self
            .models
            .iter()
            .filter(|(_, slot)| matches!(slot, Loadable::Ready(_)))
            .map(|(harness, _)| *harness)
            .filter(|harness| catalog_harness(*harness) == *harness)
            .collect();
        for harness in ready {
            self.load_models(harness, cx);
        }
    }

    /// Store a loaded list; Pi's also names a Claude chat's models
    /// ([`native_claude_models`]). Returns the slot's previous value.
    pub(super) fn store_models(
        &mut self,
        harness: HarnessId,
        loaded: Loadable<Vec<Model>>,
    ) -> Option<Loadable<Vec<Model>>> {
        if harness == HarnessId::Pi {
            let native = match &loaded {
                Loadable::Ready(models) => Loadable::Ready(native_claude_models(models)),
                other => other.clone(),
            };
            self.models.insert(HarnessId::ClaudeCode, native);
        }
        self.models.insert(harness, loaded)
    }

    /// A refresh that failed must not replace rows the user can still pick
    /// from; only a first load (the slot is `Loading`) surfaces the error row.
    pub(super) fn keeps_current_rows(
        current: Option<&Loadable<Vec<Model>>>,
        loaded: &Loadable<Vec<Model>>,
    ) -> bool {
        matches!(loaded, Loadable::Error(_)) && matches!(current, Some(Loadable::Ready(_)))
    }

    pub(super) fn rows_changed(
        previous: Option<&Loadable<Vec<Model>>>,
        next: Option<&Loadable<Vec<Model>>>,
    ) -> bool {
        match (previous, next) {
            (Some(Loadable::Ready(before)), Some(Loadable::Ready(after))) => before != after,
            _ => true,
        }
    }

    /// Ask the catalog host whether its Antigravity chats can start
    /// (`GetAntigravityStatus`, no probe: files and `landstrip doctor`).
    /// A failed ask says nothing. Re-read whenever something may have
    /// changed it (round 6 N3): the agy list loading, another chat coming
    /// to the front, and [`super::AgyControlChanged`].
    pub(super) fn load_agy_control(&mut self, cx: &mut Context<Self>) {
        let Some(engine) = self.engine(cx) else {
            return;
        };
        let target = self.space_target(cx);
        cx.spawn(async move |this, cx| {
            let mut params = serde_json::Map::new();
            if let Some(target) = &target {
                params.insert(
                    "targetDeviceId".into(),
                    serde_json::Value::String(target.clone()),
                );
            }
            let result = engine
                .client()
                .call(
                    methods::GET_ANTIGRAVITY_STATUS,
                    serde_json::Value::Object(params),
                )
                .await;
            let control = result.ok().and_then(|value| {
                value
                    .get("permissionControl")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned)
            });
            this.update(cx, |pickers, cx| {
                let next = control.map(|control| (target, control));
                if pickers.agy_control != next {
                    pickers.agy_control = next;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Whether a selection change re-reads the agy status: only once one
    /// was read (a host that offered agy models), and only when another
    /// chat (or the new-chat canvas) comes to the front.
    pub(super) fn agy_control_reread_wanted(
        read_before: bool,
        previous: &Option<String>,
        next: &Option<String>,
    ) -> bool {
        read_before && previous != next
    }

    /// Why the catalog host's Antigravity chats can't start yet
    /// ([`crate::settings::antigravity::control_line`]), for its current
    /// target only.
    pub fn agy_control_line(&self, cx: &App) -> Option<&'static str> {
        let (target, control) = self.agy_control.as_ref()?;
        if *target != self.space_target(cx) {
            return None;
        }
        crate::settings::antigravity::control_line(Some(control))
    }

    /// The composer's line: [`Self::agy_control_line`] while the chat (or
    /// the pick waiting for its send) is on Antigravity, with the device
    /// whose Settings → Permissions turns it on.
    pub fn agy_send_blocker(&self, cx: &App) -> Option<(&'static str, String)> {
        if self.effective_harness(cx) != Some(HarnessId::Antigravity) {
            return None;
        }
        let line = self.agy_control_line(cx)?;
        let device = self
            .space_target(cx)
            .or_else(|| self.state.read(cx).local_device_id.clone())?;
        Some((line, device))
    }

    fn load_models(&mut self, harness: HarnessId, cx: &mut Context<Self>) {
        let Some(engine) = self.engine(cx) else {
            return;
        };
        let target = self.space_target(cx);
        let generation = self.model_generation;
        cx.spawn(async move |this, cx| {
            let mut params = serde_json::json!({ "harness": harness });
            if let (Some(target), Some(object)) = (&target, params.as_object_mut()) {
                object.insert(
                    "targetDeviceId".into(),
                    serde_json::Value::String(target.clone()),
                );
            }
            let result = engine.client().call(methods::LIST_MODELS, params).await;
            this.update(cx, |pickers, cx| {
                if generation != pickers.model_generation {
                    return;
                }
                let loaded = match result {
                    Ok(value) => match serde_json::from_value::<Vec<Model>>(value) {
                        // Display hygiene for catalogs from older engines
                        // (`default` alias rows, orphan `[1m]` variants,
                        // version-less alias labels).
                        Ok(models) => Loadable::Ready(normalize_model_rows(models)),
                        Err(err) => Loadable::Error(err.to_string()),
                    },
                    Err(err) => Loadable::Error(err.to_string()),
                };
                // Antigravity's refusal (off, signed out, an older host) is
                // its answer, not a failure: no group, and no retry until a
                // Settings change reloads the catalog.
                let loaded = match loaded {
                    Loadable::Error(error) if harness == HarnessId::Antigravity => {
                        tracing::debug!(%error, "no Antigravity models");
                        Loadable::Ready(Vec::new())
                    }
                    other => other,
                };
                if Self::keeps_current_rows(pickers.models.get(&harness), &loaded) {
                    return;
                }
                match &loaded {
                    Loadable::Error(_) => {
                        let delay = pickers
                            .retries
                            .failed(Some(harness), std::time::Instant::now());
                        pickers.wake_after(delay, cx);
                    }
                    _ => pickers.retries.succeeded(Some(harness)),
                }
                if let Loadable::Ready(models) = &loaded {
                    // Remembered under every id a chat's row may name them
                    // by: a Claude chat's are the Claude Code ids, so its
                    // chip has its name at the next start before any load.
                    let mut named: Vec<(String, String)> = models
                        .iter()
                        .map(|m| (m.id.clone(), m.label.clone()))
                        .collect();
                    if harness == HarnessId::Pi {
                        named.extend(
                            native_claude_models(models)
                                .into_iter()
                                .map(|m| (m.id, m.label)),
                        );
                    }
                    let fresh = named
                        .iter()
                        .any(|(id, label)| pickers.defaults.label_for(id) != Some(label.as_str()));
                    if fresh {
                        pickers.update_defaults(|defaults| {
                            defaults.remember_labels(
                                named
                                    .iter()
                                    .map(|(id, label)| (id.as_str(), label.as_str())),
                            );
                        });
                    }
                }
                if harness == HarnessId::Antigravity
                    && matches!(&loaded, Loadable::Ready(models) if !models.is_empty())
                {
                    pickers.load_agy_control(cx);
                }
                let previous = pickers.store_models(harness, loaded);
                // A list that landed while its popover is open re-anchors the
                // keyboard highlight onto the selected row (it sat at 0 while
                // loading). A revalidation that confirmed the same rows leaves
                // the user's arrow-key position alone.
                if pickers.open_kind() == Some(PickerKind::HarnessModel)
                    && pickers.effective_harness(cx).map(catalog_harness) == Some(harness)
                    && Self::rows_changed(previous.as_ref(), pickers.models.get(&harness))
                {
                    pickers.active = pickers.selected_model_index(cx);
                }
                if pickers.open_kind() == Some(PickerKind::ComputerUse)
                    && Self::rows_changed(previous.as_ref(), pickers.models.get(&harness))
                {
                    pickers.active = pickers.cu_selected_model_index(cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// ListRefs for the selected SPACE's folder — targeted at the space's
    /// device (relay-forwarded when remote), keyed/invalidated by space id.
    /// Rows carry checkout state (`current`, `worktreePath`) so the picker can
    /// tag refs and the checkout-kind selector can offer worktree reuse.
    pub(super) fn ensure_refs(&mut self, force: bool, cx: &mut Context<Self>) {
        let Some(space) = self.state.read(cx).selected_space_row().cloned() else {
            return;
        };
        if !space.git_detected {
            return;
        }
        let fresh = self.refs_space.as_deref() == Some(space.id.as_str());
        if fresh && matches!(self.refs, Loadable::Loading) {
            return; // a load is already in flight
        }
        // Non-forced (the footer's eager kick, re-run every render) only loads
        // from Idle: an Error must WAIT for an explicit retry/reopen (force),
        // or re-render would flip Error back to Loading before the retry row
        // ever paints — an eternal skeleton plus an RPC storm (user report:
        // "the ref dropdown never loads anything").
        if !force && fresh && !matches!(self.refs, Loadable::Idle) {
            return;
        }
        let Some(engine) = self.engine(cx) else {
            return;
        };
        let local = self.state.read(cx).local_device_id.clone();
        // Stale-while-revalidate: a forced refresh of an already-loaded space
        // keeps the current rows on screen while the reload runs — a send that
        // just minted a worktree (or a terminal-side branch) appears on the
        // popover's next open without the list ever flashing to a skeleton.
        if !(force && fresh && matches!(self.refs, Loadable::Ready(_))) {
            self.refs = Loadable::Loading;
        }
        self.refs_space = Some(space.id.clone());
        let refs_space_id = space.id.clone();
        self.refs_task = Some(cx.spawn(async move |this, cx| {
            let mut params = serde_json::Map::new();
            params.insert(
                "repoPath".into(),
                serde_json::Value::String(space.path.clone()),
            );
            if local.as_deref() != Some(space.device_id.as_str()) {
                params.insert(
                    "targetDeviceId".into(),
                    serde_json::Value::String(space.device_id.clone()),
                );
            }
            let result = engine
                .client()
                .call(methods::LIST_REFS, serde_json::Value::Object(params))
                .await;
            this.update(cx, |pickers, cx| {
                // Guard stale responses: a space switch mid-flight clears the
                // slot (`refs_space = None`) — the old space's rows must not
                // land under the new project.
                if pickers.refs_space.as_deref() != Some(refs_space_id.as_str()) {
                    return;
                }
                pickers.refs = match result {
                    Ok(value) => match serde_json::from_value::<Vec<RepoRef>>(value) {
                        Ok(refs) => Loadable::Ready(refs),
                        Err(err) => Loadable::Error(err.to_string()),
                    },
                    Err(err) => Loadable::Error(err.to_string()),
                };
                // Rows landed under an open, un-searched popover: re-home the
                // nav highlight to the selected row.
                if pickers.open_kind() == Some(PickerKind::Branch)
                    && pickers.search.read(cx).text().is_empty()
                {
                    pickers.active = pickers.selected_ref_index(cx);
                }
                cx.notify();
            })
            .ok();
        }));
    }
}

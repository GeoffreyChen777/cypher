import { describe, expect, it } from "vitest";
import vectors from "../../../../protocol/vectors/notification-semantics-v1.json";
import {
  GOAL_ASK_PREFIX,
  NOTIFICATION_EVENT_KINDS,
  NOTIFICATION_ITEM_KINDS,
  NOTIFICATION_SOURCE_KINDS,
  PROJECT_NAME_MAX_CHARS,
  SHORT_RUN_MS,
  TITLE_SEPARATOR,
  classifyNotification,
  evaluateNotificationGate,
  eventKindLabel,
  formatApnsAlert,
  isWorkspaceSourceKind,
  legacyKindOf,
  sanitizeProjectName,
  type NoticeKind,
  type NotificationEventKind,
  type NotificationItemKind,
  type NotificationSourceKind,
  type NotificationTrigger
} from "./notifications-model";

// Shared Phase 1 contract vectors (protocol/vectors/notification-semantics-v1.json),
// also run by crates/proto/tests/notification_semantics_vectors.rs and iOS tests.

const CONTROL_RE = /\p{Cc}/u;

describe("unified notification semantics vectors (notification-semantics-v1.json)", () => {
  it("matches constants, eventKinds, sourceKinds, and itemKinds", () => {
    expect(vectors.version).toBe(1);
    expect(vectors.constants.shortRunMs).toBe(SHORT_RUN_MS);
    expect(vectors.constants.projectNameMaxChars).toBe(PROJECT_NAME_MAX_CHARS);
    expect(vectors.constants.titleSeparator).toBe(TITLE_SEPARATOR);
    expect(vectors.constants.goalAskPrefix).toBe(GOAL_ASK_PREFIX);

    expect(vectors.eventKinds).toHaveLength(NOTIFICATION_EVENT_KINDS.length);
    vectors.eventKinds.forEach((entry, index) => {
      const expectedKind = NOTIFICATION_EVENT_KINDS[index]!;
      expect(entry.eventKind).toBe(expectedKind);
      expect(entry.legacyKind).toBe(legacyKindOf(expectedKind));
      expect(entry.label).toBe(eventKindLabel(expectedKind));
    });

    expect(vectors.sourceKinds).toEqual(NOTIFICATION_SOURCE_KINDS);
    expect(vectors.itemKinds).toEqual(NOTIFICATION_ITEM_KINDS);
  });

  it("matches every classification vector and covers all eventKinds and sourceKinds", () => {
    expect(vectors.classification.length).toBeGreaterThan(0);
    const coveredEvents = new Set<string>();
    const coveredSources = new Set<string>();

    for (const c of vectors.classification) {
      const got = classifyNotification(c.input as NotificationTrigger);
      expect(got, c.name).toEqual(c.expect);
      expect(got.legacyKind, `legacyKind: ${c.name}`).toBe(legacyKindOf(got.eventKind));
      coveredEvents.add(got.eventKind);
      coveredSources.add(got.sourceKind);
    }

    for (const kind of NOTIFICATION_EVENT_KINDS) {
      expect(coveredEvents.has(kind), `missing classification vector for ${kind}`).toBe(true);
    }
    for (const source of NOTIFICATION_SOURCE_KINDS) {
      expect(coveredSources.has(source), `missing classification vector for ${source}`).toBe(true);
    }
  });

  it("matches every projectNameSanitization vector and preserves safety invariants", () => {
    expect(vectors.projectNameSanitization.length).toBeGreaterThan(0);
    for (const c of vectors.projectNameSanitization) {
      const got = sanitizeProjectName(c.raw, c.workspace);
      expect(got, c.name).toBe(c.expect);
      if (got !== null) {
        expect([...got].length, `max chars: ${c.name}`).toBeLessThanOrEqual(PROJECT_NAME_MAX_CHARS);
        expect(CONTROL_RE.test(got), `control char: ${c.name}`).toBe(false);
        expect(got.trim(), `trimmed: ${c.name}`).toBe(got);
      }
    }
  });

  it("matches every apnsAlert vector and covers all eventKinds", () => {
    expect(vectors.apnsAlert.length).toBeGreaterThan(0);
    const coveredEvents = new Set<string>();

    for (const c of vectors.apnsAlert) {
      const got = formatApnsAlert(
        c.input.kind as NoticeKind,
        c.input.eventKind as NotificationEventKind | null,
        c.input.sourceKind as NotificationSourceKind | null,
        c.input.workspace,
        c.input.projectName
      );
      expect(got, c.name).toEqual(c.expect);
      expect(CONTROL_RE.test(got.title), `control char in title: ${c.name}`).toBe(false);
      expect(CONTROL_RE.test(got.body), `control char in body: ${c.name}`).toBe(false);
      if (c.input.workspace || (c.input.sourceKind && isWorkspaceSourceKind(c.input.sourceKind as NotificationSourceKind))) {
        expect(got.projectName, `workspace omits projectName: ${c.name}`).toBeNull();
      }
      if (c.input.eventKind) coveredEvents.add(c.input.eventKind);
    }

    for (const kind of NOTIFICATION_EVENT_KINDS) {
      expect(coveredEvents.has(kind), `missing apnsAlert vector for ${kind}`).toBe(true);
    }
  });

  it("matches every gating vector", () => {
    expect(vectors.gating.length).toBeGreaterThan(0);
    for (const c of vectors.gating) {
      const got = evaluateNotificationGate(
        {
          eventKind: c.input.eventKind as NotificationEventKind,
          sourceKind: c.input.sourceKind as NotificationSourceKind,
          projectId: c.input.projectId,
          child: c.input.child,
          standingRoutine: c.input.standingRoutine,
          durationMs: c.input.durationMs
        },
        c.input.settings
      );
      expect(got, c.name).toEqual(c.expect);
    }
  });

  it("itemKinds includes routine", () => {
    const kinds: readonly NotificationItemKind[] = NOTIFICATION_ITEM_KINDS;
    expect(kinds).toContain("routine");
  });
});

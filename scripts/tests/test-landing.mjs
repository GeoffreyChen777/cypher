import assert from "node:assert/strict";
import { existsSync, readdirSync, readFileSync, statSync } from "node:fs";
import test from "node:test";
import vm from "node:vm";

const root = new URL("../../", import.meta.url);
const publicDir = new URL("apps/landing/public/", root);
const assetsDir = new URL("assets/", publicDir);
const html = readFileSync(new URL("index.html", publicDir), "utf8");
const css = readFileSync(new URL("styles.css", publicDir), "utf8");
const source = readFileSync(new URL("site.js", publicDir), "utf8");
const version = readFileSync(new URL("Cargo.toml", root), "utf8").match(/^version = "([^"]+)"/m)[1];
const INSTALL_CMD = "curl -fsSL https://edge.letscypher.app/install.sh | sh";

function parseMp4Atoms(buf) {
  const atoms = [];
  let pos = 0;
  while (pos + 8 <= buf.length) {
    let size = buf.readUInt32BE(pos);
    const type = buf.subarray(pos + 4, pos + 8).toString("latin1");
    if (size === 1 && pos + 16 <= buf.length) {
      size = Number(buf.readBigUInt64BE(pos + 8));
    } else if (size === 0) {
      size = buf.length - pos;
    }
    if (size < 8) break;
    atoms.push({ type, offset: pos, size });
    pos += size;
  }
  return atoms;
}

function makeHarness({ fetchImpl, clipboardImpl, execCommandResult = true, isSecureContext = true, reducedMotion = false } = {}) {
  const versionNodes = [
    { textContent: `v${version}` },
    { textContent: `v${version}` },
  ];
  const fallbackHref = `https://edge.letscypher.app/releases/cypher-${version}-macos-arm64.dmg`;
  const downloadNodes = [
    { href: fallbackHref },
    { href: fallbackHref },
  ];
  const copyStatus = { textContent: "" };
  const attrs = new WeakMap();
  function makeButton(label) {
    const map = new Map();
    const listeners = new Map();
    const btn = {
      textContent: label,
      addEventListener(ev, fn) { listeners.set(ev, fn); },
      setAttribute(k, v) { map.set(k, String(v)); },
      getAttribute(k) { return map.get(k) ?? null; },
      removeAttribute(k) { map.delete(k); },
      async click() { return listeners.get("click")?.(); },
    };
    attrs.set(btn, map);
    return btn;
  }
  const copyHero = makeButton("Copy");
  const copyLedger = makeButton("Copy command");
  const soundToggle = makeButton("");
  soundToggle.setAttribute("aria-pressed", "false");

  const film = {
    muted: true,
    paused: false,
    playCalls: 0,
    pauseCalls: 0,
    play() { this.playCalls += 1; this.paused = false; return Promise.resolve(); },
    pause() { this.pauseCalls += 1; this.paused = true; },
  };

  const revealClasses = new Set();
  const revealNodes = [{ classList: { add: c => revealClasses.add(c) } }];
  const docClasses = new Set();
  const appended = [];
  const timers = [];

  const navLinks = [
    "connections",
    "execution",
    "permissions",
    "surfaces",
    "workspace",
    "install",
  ].map((id) => {
    const link = makeButton(id);
    link.setAttribute("data-nav-section", id);
    return link;
  });
  const navSections = Object.fromEntries(
    ["connections", "execution", "permissions", "surfaces", "workspace", "install"].map((id) => [
      id,
      { id },
    ])
  );
  const navObservers = [];

  const elementsById = {
    download: downloadNodes[0],
    "copy-status": copyStatus,
    "hero-film": film,
    "sound-toggle": soundToggle,
    ...navSections,
  };

  const ctx = {
    document: {
      documentElement: { classList: { add: c => docClasses.add(c) } },
      body: { appendChild: el => appended.push(el) },
      getElementById: id => elementsById[id] ?? null,
      querySelectorAll(sel) {
        if (sel === "[data-version]") return versionNodes;
        if (sel === "[data-download]") return downloadNodes;
        if (sel === "[data-copy-command]") return [copyHero, copyLedger];
        if (sel === "[data-reveal]") return revealNodes;
        if (sel === "[data-nav-section]") return navLinks;
        return [];
      },
      createElement(tag) {
        return {
          tag,
          value: "",
          style: {},
          setAttribute() {},
          select() {},
          remove() {},
        };
      },
      execCommand(cmd) {
        return cmd === "copy" ? execCommandResult : false;
      },
    },
    window: {
      isSecureContext,
      matchMedia: () => ({ matches: reducedMotion, addEventListener() {} }),
      setTimeout(fn) { timers.push(fn); return timers.length; },
      clearTimeout() {},
    },
    navigator: clipboardImpl ? { clipboard: clipboardImpl } : {},
    IntersectionObserver: class {
      constructor(cb, opts) {
        this.cb = cb;
        this.opts = opts;
        this.observed = [];
        navObservers.push(this);
      }
      observe(el) {
        this.observed.push(el);
        if (!el || !el.id) {
          this.cb([{ isIntersecting: true, target: el }]);
        }
      }
      unobserve() {}
    },
    fetch: fetchImpl ?? (async () => ({ ok: true, text: async () => version })),
  };

  vm.runInNewContext(source, ctx);
  return {
    versionNodes,
    downloadNodes,
    copyHero,
    copyLedger,
    copyStatus,
    soundToggle,
    film,
    docClasses,
    revealClasses,
    appended,
    timers,
    navLinks,
    navSections,
    navObservers,
  };
}

test("landing metadata, fallback links, install command, and non-player product design invariants", () => {
  const expectedDmg = `https://edge.letscypher.app/releases/cypher-${version}-macos-arm64.dmg`;
  assert.ok(html.includes(`href="${expectedDmg}"`), "static macOS dmg fallback must match Cargo.toml version");
  assert.ok(html.includes(`v${version}`), "visible version fallback must match Cargo.toml version");
  assert.ok(html.includes(INSTALL_CMD), "Linux install command must be present");
  assert.ok(html.includes('href="/styles.css"'));
  assert.ok(html.includes('src="/site.js"'));
  assert.ok(html.includes('<link rel="canonical" href="https://letscypher.app/" />'));
  assert.ok(html.includes('property="og:title"'));
  assert.ok(html.includes('property="og:description"'));
  assert.ok(html.includes('property="og:url" content="https://letscypher.app/"'));
  assert.ok(html.includes('property="og:image" content="https://letscypher.app/assets/cypher-reel-poster.jpg"'));
  assert.ok(html.includes('name="twitter:card" content="summary_large_image"'));
  assert.ok(html.includes('rel="icon" href="/assets/cypher-favicon.svg" type="image/svg+xml"'));
  assert.ok(html.includes('rel="icon" href="/assets/cypher-favicon-v4.png"'));
  assert.ok(html.includes('rel="apple-touch-icon" href="/assets/cypher-app-icon.png"'));
  assert.ok(html.includes('aria-live="polite"'));
  assert.ok(css.includes("@media (prefers-reduced-motion: reduce)"), "must support prefers-reduced-motion");

  // Guard against video-player chrome regression
  for (const forbidden of ["PRODUCT REEL", "1080P60", "SCENE CUE SHEET", "REEL PROGRAMME", 'type="range"']) {
    assert.ok(!html.includes(forbidden), `product page must not include video-player UI (${forbidden})`);
  }
});

test("featured Workspace Connections section is complete, accurate, and references new macro assets", () => {
  assert.ok(html.includes('href="#connections"'), "masthead nav should link to #connections");
  assert.ok(html.includes('id="connections"'), "landing page must include #connections section");
  assert.ok(html.includes("01 / CONNECTED WORKSPACES"), "Workspace Connections must lead as Chapter 01");
  assert.ok(html.includes("/assets/macro-connections.jpg"), "must reference macro-connections.jpg");
  assert.ok(html.includes("/assets/macro-review.jpg"), "must reference macro-review.jpg");

  const connIdx = html.indexOf('id="connections"');
  const execIdx = html.indexOf('id="execution"');
  assert.ok(connIdx > 0 && execIdx > connIdx, "Connected Workspaces chapter must appear before Local Engine");

  const connSection = html.slice(connIdx, execIdx);
  for (const expected of ["ask_bot", "Auto", "Review", "Off", "read-only", "taint", "redaction"]) {
    assert.ok(
      connSection.toLowerCase().includes(expected.toLowerCase()),
      `#connections section must accurately document "${expected}"`
    );
  }
  assert.ok(
    !/end-to-end encrypt|e2e encrypt/i.test(connSection),
    "#connections must not claim cross-workspace BotRoom Q&A is end-to-end encrypted (agent-bots.md §11.6)"
  );
});

test("all referenced static assets exist and no unreferenced files linger in assets/", () => {
  const refs = new Set();
  for (const text of [html, css]) {
    for (const m of text.matchAll(/(?:https:\/\/letscypher\.app)?\/assets\/([a-zA-Z0-9._-]+)/g)) {
      refs.add(m[1]);
    }
  }
  assert.ok(refs.size >= 11, "expected video, poster, seven macro stills, icons, and fonts");
  assert.ok(refs.has("macro-connections.jpg"), "macro-connections.jpg must be referenced");
  assert.ok(refs.has("macro-review.jpg"), "macro-review.jpg must be referenced");
  for (const name of refs) {
    assert.ok(existsSync(new URL(name, assetsDir)), `referenced asset missing: assets/${name}`);
  }
  const actual = readdirSync(assetsDir).filter(name => !name.startsWith("."));
  for (const name of actual) {
    assert.ok(refs.has(name), `unreferenced asset in apps/landing/public/assets/: ${name}`);
  }
});

test("cypher-reel.mp4 is H.264 + AAC, faststart, and well below Cloudflare Workers 25 MiB limit", () => {
  const mp4Url = new URL("cypher-reel.mp4", assetsDir);
  const size = statSync(mp4Url).size;
  assert.ok(size > 500_000, "MP4 unexpectedly tiny");
  assert.ok(size < 25 * 1024 * 1024, `MP4 exceeds 25 MiB Cloudflare limit (${size} bytes)`);

  const buf = readFileSync(mp4Url);
  const atoms = parseMp4Atoms(buf);
  const types = atoms.map(a => a.type);
  assert.ok(types.includes("ftyp"), "MP4 missing ftyp atom");
  assert.ok(types.includes("moov"), "MP4 missing moov atom");
  assert.ok(types.includes("mdat"), "MP4 missing mdat atom");
  assert.ok(types.indexOf("moov") < types.indexOf("mdat"), "MP4 must be faststart (moov before mdat)");

  const moov = atoms.find(a => a.type === "moov");
  const moovSlice = buf.subarray(moov.offset, moov.offset + moov.size);
  assert.ok(moovSlice.includes(Buffer.from("avc1")), "MP4 video codec must be H.264 (avc1)");
  assert.ok(moovSlice.includes(Buffer.from("mp4a")), "MP4 must include AAC audio track (mp4a)");
});

test("latest.txt updates all version labels and dmg links, and ignores malformed or failed responses", async () => {
  const okHarness = makeHarness({
    fetchImpl: async () => ({ ok: true, text: async () => "0.9.4\n" }),
  });
  await new Promise(resolve => setImmediate(resolve));
  for (const node of okHarness.versionNodes) assert.equal(node.textContent, "v0.9.4");
  for (const link of okHarness.downloadNodes) {
    assert.equal(link.href, "https://edge.letscypher.app/releases/cypher-0.9.4-macos-arm64.dmg");
  }

  for (const badFetch of [
    async () => ({ ok: true, text: async () => "0.9.4-beta" }),
    async () => ({ ok: true, text: async () => "<html>not found</html>" }),
    async () => ({ ok: false, text: async () => "0.9.9" }),
    async () => { throw new Error("offline"); },
  ]) {
    const h = makeHarness({ fetchImpl: badFetch });
    await new Promise(resolve => setImmediate(resolve));
    for (const node of h.versionNodes) assert.equal(node.textContent, `v${version}`);
    for (const link of h.downloadNodes) {
      assert.equal(link.href, `https://edge.letscypher.app/releases/cypher-${version}-macos-arm64.dmg`);
    }
  }
});

test("copy buttons support Clipboard API, execCommand fallback, aria-live status, and reset", async () => {
  let copied = "";
  const secure = makeHarness({
    isSecureContext: true,
    clipboardImpl: { writeText: async t => { copied = t; } },
  });
  await secure.copyHero.click();
  assert.equal(copied, INSTALL_CMD);
  assert.equal(secure.copyHero.textContent, "Copied");
  assert.equal(secure.copyHero.getAttribute("data-copied"), "true");
  assert.ok(secure.copyStatus.textContent.toLowerCase().includes("copied"));
  secure.timers.at(-1)();
  assert.equal(secure.copyHero.textContent, "Copy");
  assert.equal(secure.copyStatus.textContent, "");

  const fallback = makeHarness({ isSecureContext: false, execCommandResult: true });
  await fallback.copyLedger.click();
  assert.equal(fallback.appended.length, 1);
  assert.equal(fallback.appended[0].value, INSTALL_CMD);
  assert.equal(fallback.copyLedger.textContent, "Copied");
  fallback.timers.at(-1)();
  assert.equal(fallback.copyLedger.textContent, "Copy command");
});

test("ambient sound toggle and prefers-reduced-motion fallback behave cleanly", async () => {
  const normal = makeHarness({ reducedMotion: false });
  assert.equal(normal.film.muted, true);
  assert.ok(normal.docClasses.has("js-ready"));
  assert.ok(normal.revealClasses.has("is-visible"));

  await normal.soundToggle.click();
  assert.equal(normal.film.muted, false);
  assert.equal(normal.soundToggle.getAttribute("aria-pressed"), "true");
  assert.equal(normal.soundToggle.getAttribute("aria-label"), "Mute ambient sound");

  await normal.soundToggle.click();
  assert.equal(normal.film.muted, true);
  assert.equal(normal.soundToggle.getAttribute("aria-pressed"), "false");

  const reduced = makeHarness({ reducedMotion: true });
  assert.equal(reduced.film.paused, true);
  assert.ok(reduced.film.pauseCalls >= 1);
  assert.ok(!reduced.docClasses.has("js-ready"), "reduced-motion must never hide reveal sections");
});

test("masthead exposes full section navigation, Docs/GitHub/Releases/Download actions, and scroll-spy state", async () => {
  const headerStart = html.indexOf('<header class="masthead">');
  const headerEnd = html.indexOf("</header>", headerStart);
  assert.ok(headerStart >= 0 && headerEnd > headerStart, "masthead header must exist");
  const masthead = html.slice(headerStart, headerEnd);

  for (const href of [
    "#connections",
    "#execution",
    "#permissions",
    "#surfaces",
    "#workspace",
    "#install",
    "https://github.com/GeoffreyChen777/cypher/releases",
    "https://github.com/GeoffreyChen777/cypher/blob/main/docs/README.md",
    "https://github.com/GeoffreyChen777/cypher",
  ]) {
    assert.ok(masthead.includes(`href="${href}"`), `masthead must include link to ${href}`);
  }
  assert.ok(masthead.includes("data-download"), "masthead must include direct macOS download CTA");
  assert.ok(!masthead.includes("masthead-meta"), "masthead must not waste center slot on unclickable static meta text");

  // Hero video must sit inside .hero-grid beside .hero-copy (not pinned to far right edge behind a left veil)
  const heroStart = html.indexOf('<section class="hero"');
  const heroEnd = html.indexOf("</section>", heroStart);
  const hero = html.slice(heroStart, heroEnd);
  const gridIdx = hero.indexOf('class="hero-grid"');
  const copyIdx = hero.indexOf('class="hero-copy"');
  const mediaIdx = hero.indexOf('class="hero-media"');
  const filmIdx = hero.indexOf('id="hero-film"');
  assert.ok(gridIdx > 0 && copyIdx > gridIdx && mediaIdx > copyIdx && filmIdx > mediaIdx, "hero video must sit directly inside .hero-grid beside .hero-copy");
  assert.ok(!hero.includes("hero-veil-left"), "hero must not obscure the left side of the video with a viewport-wide veil");

  // Verify scroll-spy updates aria-current="location" cleanly
  const h = makeHarness({ reducedMotion: false });
  const navObs = h.navObservers.find((o) => o.observed.includes(h.navSections.connections));
  assert.ok(navObs, "scroll-spy observer must watch chapter sections");

  navObs.cb([{ isIntersecting: true, target: h.navSections.execution }]);
  assert.equal(h.navLinks[1].getAttribute("aria-current"), "location");
  assert.equal(h.navLinks[0].getAttribute("aria-current"), null);

  navObs.cb([
    { isIntersecting: false, target: h.navSections.execution },
    { isIntersecting: true, target: h.navSections.permissions },
  ]);
  assert.equal(h.navLinks[1].getAttribute("aria-current"), null);
  assert.equal(h.navLinks[2].getAttribute("aria-current"), "location");

  navObs.cb([{ isIntersecting: false, target: h.navSections.permissions }]);
  assert.equal(h.navLinks[2].getAttribute("aria-current"), null);

  await h.navLinks[5].click();
  assert.equal(h.navLinks[5].getAttribute("aria-current"), "location");
});

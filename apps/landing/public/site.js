(() => {
  "use strict";

  const RELEASE_BASE = "https://edge.letscypher.app/releases/";
  const INSTALL_CMD = "curl -fsSL https://edge.letscypher.app/install.sh | sh";
  const VERSION_RE = /^\d+\.\d+\.\d+$/;

  // 1. Live release version resolution (preserves static fallback if unavailable or malformed).
  function applyVersion(raw) {
    const version = String(raw || "").trim();
    if (!VERSION_RE.test(version)) return;
    document.querySelectorAll("[data-version]").forEach((node) => {
      node.textContent = `v${version}`;
    });
    const dmgUrl = `${RELEASE_BASE}cypher-${version}-macos-arm64.dmg`;
    document.querySelectorAll("[data-download]").forEach((link) => {
      link.href = dmgUrl;
    });
    const primaryDownload = document.getElementById("download");
    if (primaryDownload) primaryDownload.href = dmgUrl;
  }

  if (typeof fetch === "function") {
    fetch(`${RELEASE_BASE}latest.txt`)
      .then((res) => (res && res.ok ? res.text() : Promise.reject(new Error("unavailable"))))
      .then((text) => applyVersion(text))
      .catch(() => {});
  }

  // 2. Linux install command copy (Clipboard API + execCommand fallback + aria-live announcement).
  const copyStatus = document.getElementById("copy-status");
  const copyButtons = Array.from(document.querySelectorAll("[data-copy-command]"));

  function execCopyFallback(text) {
    const area = document.createElement("textarea");
    area.value = text;
    area.setAttribute("readonly", "");
    area.style.cssText = "position:fixed;left:-9999px;top:0;opacity:0;";
    document.body.appendChild(area);
    area.select();
    let ok = false;
    try {
      ok = Boolean(document.execCommand && document.execCommand("copy"));
    } catch {
      ok = false;
    }
    area.remove();
    return ok;
  }

  async function writeClipboard(text) {
    if (typeof navigator !== "undefined" && navigator.clipboard && window.isSecureContext) {
      try {
        await navigator.clipboard.writeText(text);
        return true;
      } catch {
        return execCopyFallback(text);
      }
    }
    return execCopyFallback(text);
  }

  copyButtons.forEach((button) => {
    const defaultLabel = button.textContent.trim();
    let resetTimer = null;

    button.addEventListener("click", async () => {
      const ok = await writeClipboard(INSTALL_CMD);
      button.textContent = ok ? "Copied" : defaultLabel;
      button.setAttribute("data-copied", ok ? "true" : "false");
      if (copyStatus) {
        copyStatus.textContent = ok
          ? "Linux install command copied to clipboard."
          : "Copy failed. Select and copy the command manually.";
      }
      if (resetTimer) window.clearTimeout(resetTimer);
      resetTimer = window.setTimeout(() => {
        button.textContent = defaultLabel;
        button.removeAttribute("data-copied");
        if (copyStatus) copyStatus.textContent = "";
      }, 2000);
    });
  });

  // 3. Ambient hero film sound toggle & reduced-motion enforcement.
  const film = document.getElementById("hero-film");
  const soundToggle = document.getElementById("sound-toggle");
  const reducedMotionQuery =
    typeof window.matchMedia === "function"
      ? window.matchMedia("(prefers-reduced-motion: reduce)")
      : null;

  function syncMotionPreference() {
    if (!film) return;
    if (reducedMotionQuery && reducedMotionQuery.matches) {
      film.pause?.();
      return;
    }
    const playPromise = film.play?.();
    if (playPromise && typeof playPromise.catch === "function") {
      playPromise.catch(() => {});
    }
  }

  if (film && soundToggle) {
    soundToggle.addEventListener("click", () => {
      const nextMuted = !film.muted;
      film.muted = nextMuted;
      const isSoundOn = !nextMuted;
      soundToggle.setAttribute("aria-pressed", String(isSoundOn));
      const label = isSoundOn ? "Mute ambient sound" : "Unmute ambient sound";
      soundToggle.setAttribute("aria-label", label);
      soundToggle.setAttribute("title", label);
      if (isSoundOn) {
        const playPromise = film.play?.();
        if (playPromise && typeof playPromise.catch === "function") {
          playPromise.catch(() => {});
        }
      }
    });
  }

  syncMotionPreference();
  if (reducedMotionQuery && typeof reducedMotionQuery.addEventListener === "function") {
    reducedMotionQuery.addEventListener("change", syncMotionPreference);
  }

  // 4. Restrained editorial scroll reveal (skipped under prefers-reduced-motion).
  const revealNodes = Array.from(document.querySelectorAll("[data-reveal]"));
  const allowReveal =
    revealNodes.length > 0 &&
    typeof IntersectionObserver === "function" &&
    !(reducedMotionQuery && reducedMotionQuery.matches);

  if (allowReveal) {
    document.documentElement?.classList?.add("js-ready");
    const observer = new IntersectionObserver(
      (entries) => {
        entries.forEach((entry) => {
          if (entry.isIntersecting) {
            entry.target.classList.add("is-visible");
            observer.unobserve(entry.target);
          }
        });
      },
      { threshold: 0.08, rootMargin: "0px 0px -40px 0px" }
    );
    revealNodes.forEach((node) => observer.observe(node));
  }

  // 5. Sticky navbar active section highlight (scroll-spy via aria-current="location").
  const navLinks = Array.from(document.querySelectorAll("[data-nav-section]"));
  if (navLinks.length > 0 && typeof IntersectionObserver === "function") {
    const linkById = new Map();
    const sections = [];
    navLinks.forEach((link) => {
      const id = link.getAttribute("data-nav-section");
      const section = id ? document.getElementById(id) : null;
      if (section) {
        linkById.set(id, link);
        sections.push(section);
      }
    });

    if (sections.length > 0) {
      const visible = new Set();
      let activeId = null;

      function setActive(nextId) {
        if (nextId === activeId) return;
        activeId = nextId;
        linkById.forEach((link, id) => {
          if (id === nextId) {
            link.setAttribute("aria-current", "location");
          } else {
            link.removeAttribute("aria-current");
          }
        });
      }

      linkById.forEach((link, id) => {
        link.addEventListener?.("click", () => setActive(id));
      });

      const navObserver = new IntersectionObserver(
        (entries) => {
          entries.forEach((entry) => {
            const id = entry.target && entry.target.id;
            if (!id) return;
            if (entry.isIntersecting) {
              visible.add(id);
            } else {
              visible.delete(id);
            }
          });
          const firstVisible = sections.find((section) => visible.has(section.id));
          setActive(firstVisible ? firstVisible.id : null);
        },
        { rootMargin: "-15% 0px -45% 0px", threshold: 0 }
      );

      sections.forEach((section) => navObserver.observe(section));
    }
  }
})();

(function () {
  var RELEASE_API_URL = "https://api.github.com/repos/jrproq/rustdownload/releases/latest";
  var DOWNLOAD_PREFIX = "https://github.com/jrproq/rustdownload/releases/download/";
  var WIN_ASSET_RE = /^rustdownload-setup-.*-x64\.exe$/i;
  var CHROME_ASSET_RE = /^rustdownload-chrome\.zip$/i;
  var FIREFOX_ASSET_RE = /^rustdownload-firefox\.zip$/i;
  var CACHE_KEY = "rustdownload-latest-release";
  var THEME_KEY = "rustdownload-theme";

  function initThemeAndMenu() {
    var root = document.documentElement;
    var schemeMeta = document.querySelector('meta[name="color-scheme"]');
    var toggles = Array.prototype.slice.call(document.querySelectorAll("[data-theme-toggle]"));
    var headerBtn = document.getElementById("theme-toggle");
    if (headerBtn && toggles.indexOf(headerBtn) === -1) toggles.push(headerBtn);
    var mq = window.matchMedia("(prefers-color-scheme: dark)");

    function systemScheme() {
      return mq.matches ? "dark" : "light";
    }

    function currentScheme() {
      return root.dataset.theme || systemScheme();
    }

    function applyScheme(stored) {
      if (stored === "light" || stored === "dark") {
        root.dataset.theme = stored;
        if (schemeMeta) schemeMeta.setAttribute("content", stored);
      } else {
        delete root.dataset.theme;
        if (schemeMeta) schemeMeta.setAttribute("content", "light dark");
      }
      syncToggleState();
    }

    function syncToggleState() {
      var dark = currentScheme() === "dark";
      var label = dark ? "Switch to light mode" : "Switch to dark mode";
      toggles.forEach(function (el) {
        el.setAttribute("aria-label", label);
        el.setAttribute("aria-pressed", dark ? "true" : "false");
      });
    }

    function syncFromStorage() {
      var saved = null;
      try {
        saved = localStorage.getItem(THEME_KEY);
      } catch (e) {}
      applyScheme(saved === "light" || saved === "dark" ? saved : null);
    }

    toggles.forEach(function (el) {
      el.addEventListener("click", function () {
        var target = currentScheme() === "dark" ? "light" : "dark";
        if (target === systemScheme()) {
          try { localStorage.removeItem(THEME_KEY); } catch (e) {}
          applyScheme(null);
        } else {
          try { localStorage.setItem(THEME_KEY, target); } catch (e) {}
          applyScheme(target);
        }
      });
    });

    if (mq && mq.addEventListener) mq.addEventListener("change", syncToggleState);
    window.addEventListener("storage", function (ev) {
      if (ev.key === THEME_KEY) syncFromStorage();
    });
    window.addEventListener("pageshow", syncFromStorage);
    syncFromStorage();

    var menuBtn = document.getElementById("menu-toggle");
    var primaryNav = document.getElementById("primary-nav");

    function setMenuOpen(open) {
      if (!menuBtn || !primaryNav) return;
      primaryNav.classList.toggle("is-open", open);
      menuBtn.setAttribute("aria-expanded", open ? "true" : "false");
      menuBtn.setAttribute("aria-label", open ? "Close navigation menu" : "Open navigation menu");
    }

    if (menuBtn && primaryNav) {
      menuBtn.addEventListener("click", function () {
        setMenuOpen(!primaryNav.classList.contains("is-open"));
      });
      primaryNav.addEventListener("click", function (ev) {
        if (ev.target && ev.target.tagName === "A") setMenuOpen(false);
      });
      document.addEventListener("keydown", function (ev) {
        if (ev.key === "Escape" && primaryNav.classList.contains("is-open")) {
          setMenuOpen(false);
          menuBtn.focus();
        }
      });
    }
  }

  function detectPlatform(nav) {
    var uad = nav && nav.userAgentData && typeof nav.userAgentData.platform === "string"
      ? nav.userAgentData.platform.trim()
      : "";
    var ua = nav && typeof nav.userAgent === "string" ? nav.userAgent : "";
    var plat = nav && typeof nav.platform === "string" ? nav.platform : "";
    var isWin = function (s) { return /win/i.test(s) && !/darwin/i.test(s); };
    var isDesktopLinux = function (s) { return /linux/i.test(s) && !/android/i.test(s); };

    if (uad) {
      if (isWin(uad)) return "windows";
      if (/android/i.test(uad)) return null;
      if (isDesktopLinux(uad)) return "linux";
    }
    if (/android/i.test(ua) || /android/i.test(plat)) return null;
    if (isWin(ua) || isWin(plat)) return "windows";
    if (isDesktopLinux(ua) || isDesktopLinux(plat)) return "linux";
    return null;
  }

  function isValidDownloadUrl(url) {
    return typeof url === "string" && url.indexOf(DOWNLOAD_PREFIX) === 0;
  }

  function resolveLatestRelease(onResolved) {
    try {
      var raw = sessionStorage.getItem(CACHE_KEY);
      if (raw) {
        var parsed = JSON.parse(raw);
        if (
          parsed &&
          (!parsed.winUrl || isValidDownloadUrl(parsed.winUrl)) &&
          (!parsed.chromeUrl || isValidDownloadUrl(parsed.chromeUrl)) &&
          (!parsed.firefoxUrl || isValidDownloadUrl(parsed.firefoxUrl))
        ) {
          onResolved({
            winUrl: parsed.winUrl || "",
            chromeUrl: parsed.chromeUrl || "",
            firefoxUrl: parsed.firefoxUrl || ""
          });
          return;
        }
      }
    } catch (e) {}

    if (typeof fetch !== "function") return;
    var controller = typeof AbortController === "function" ? new AbortController() : null;
    var timeoutId = controller ? setTimeout(function () { controller.abort(); }, 4000) : null;
    var clearTimer = function () {
      if (timeoutId) {
        clearTimeout(timeoutId);
        timeoutId = null;
      }
    };

    fetch(RELEASE_API_URL, {
      headers: { Accept: "application/vnd.github+json" },
      signal: controller ? controller.signal : undefined
    })
      .then(function (res) {
        clearTimer();
        if (!res.ok) throw new Error("Release lookup failed");
        return res.json();
      })
      .then(function (data) {
        if (!data || !Array.isArray(data.assets)) return;
        var winAsset = null;
        var chromeAsset = null;
        var firefoxAsset = null;
        for (var i = 0; i < data.assets.length; i++) {
          var item = data.assets[i];
          if (!item || typeof item.name !== "string") continue;
          if (!winAsset && WIN_ASSET_RE.test(item.name)) winAsset = item;
          if (!chromeAsset && CHROME_ASSET_RE.test(item.name)) chromeAsset = item;
          if (!firefoxAsset && FIREFOX_ASSET_RE.test(item.name)) firefoxAsset = item;
        }
        var winUrl = winAsset && isValidDownloadUrl(winAsset.browser_download_url) ? winAsset.browser_download_url : "";
        var chromeUrl = chromeAsset && isValidDownloadUrl(chromeAsset.browser_download_url) ? chromeAsset.browser_download_url : "";
        var firefoxUrl = firefoxAsset && isValidDownloadUrl(firefoxAsset.browser_download_url) ? firefoxAsset.browser_download_url : "";
        if (!winUrl && !chromeUrl && !firefoxUrl) return;
        var info = { winUrl: winUrl, chromeUrl: chromeUrl, firefoxUrl: firefoxUrl };
        try { sessionStorage.setItem(CACHE_KEY, JSON.stringify(info)); } catch (e) {}
        onResolved(info);
      })
      .catch(clearTimer);
  }

  function initInstallSwitcher() {
    var switcher = document.querySelector(".os-switcher");
    if (!switcher) return;

    var tabs = Array.prototype.slice.call(switcher.querySelectorAll(".os-tab[data-os]"));
    var panels = {
      linux: document.getElementById("panel-linux"),
      windows: document.getElementById("panel-windows")
    };
    var winCta = document.getElementById("windows-download-cta");
    var chromeCtas = Array.prototype.slice.call(document.querySelectorAll("[data-chrome-zip]"));
    var firefoxCtas = Array.prototype.slice.call(document.querySelectorAll("[data-firefox-zip]"));
    var activeOs = "linux";
    var manualOverride = false;

    function setPlatform(os, userTriggered) {
      if (os !== "linux" && os !== "windows") return;
      activeOs = os;
      if (userTriggered) manualOverride = true;
      switcher.dataset.os = os;

      tabs.forEach(function (tab) {
        var selected = tab.dataset.os === os;
        tab.classList.toggle("is-active", selected);
        tab.setAttribute("aria-selected", selected ? "true" : "false");
        tab.setAttribute("tabindex", selected ? "0" : "-1");
      });

      Object.keys(panels).forEach(function (key) {
        var panel = panels[key];
        if (!panel) return;
        var selected = key === os;
        panel.classList.toggle("is-active", selected);
        panel.hidden = !selected;
      });
    }

    tabs.forEach(function (tab, index) {
      tab.addEventListener("click", function () {
        setPlatform(tab.dataset.os, true);
      });
      tab.addEventListener("keydown", function (ev) {
        var nextIdx = -1;
        if (ev.key === "ArrowRight" || ev.key === "ArrowDown") {
          nextIdx = (index + 1) % tabs.length;
        } else if (ev.key === "ArrowLeft" || ev.key === "ArrowUp") {
          nextIdx = (index - 1 + tabs.length) % tabs.length;
        } else if (ev.key === "Home") {
          nextIdx = 0;
        } else if (ev.key === "End") {
          nextIdx = tabs.length - 1;
        }
        if (nextIdx >= 0) {
          ev.preventDefault();
          var target = tabs[nextIdx];
          setPlatform(target.dataset.os, true);
          if (typeof target.focus === "function") target.focus();
        }
      });
    });

    function selectText(node) {
      if (!window.getSelection || !document.createRange) return;
      try {
        var range = document.createRange();
        range.selectNodeContents(node);
        var sel = window.getSelection();
        if (sel) {
          sel.removeAllRanges();
          sel.addRange(range);
        }
      } catch (e) {}
    }

    function wireCopy(btnId, codeId, statusId, label) {
      var copyBtn = document.getElementById(btnId);
      var cmdCode = document.getElementById(codeId);
      var copyStatus = document.getElementById(statusId);
      var timer = null;
      if (!copyBtn || !cmdCode) return;
      var defaultAria = copyBtn.getAttribute("aria-label") || "Copy to clipboard";

      function announce(copiedState, ariaLabel, msg) {
        if (copiedState) {
          copyBtn.setAttribute("data-copied", "true");
        } else {
          copyBtn.removeAttribute("data-copied");
        }
        copyBtn.setAttribute("aria-label", ariaLabel);
        if (copyStatus) copyStatus.textContent = msg;
        if (timer) clearTimeout(timer);
        timer = setTimeout(function () {
          copyBtn.removeAttribute("data-copied");
          copyBtn.setAttribute("aria-label", defaultAria);
          if (copyStatus) copyStatus.textContent = "";
        }, 2500);
      }

      copyBtn.addEventListener("click", function () {
        var text = cmdCode.textContent || "";
        if (!navigator.clipboard || typeof navigator.clipboard.writeText !== "function") {
          selectText(cmdCode);
          announce(false, defaultAria, "Copy unavailable. Command selected for manual copy.");
          return;
        }
        navigator.clipboard.writeText(text).then(function () {
          announce(true, "Copied " + label, label + " copied to clipboard.");
        }).catch(function () {
          selectText(cmdCode);
          announce(false, defaultAria, "Could not copy automatically. Command selected for manual copy.");
        });
      });
    }

    wireCopy("copy-cmd-btn", "linux-install-cmd", "copy-status", "Linux install command");
    wireCopy("win-copy-cmd-btn", "win-install-cmd", "win-copy-status", "Windows PowerShell install command");

    setPlatform(detectPlatform(navigator) || "linux", false);
    resolveLatestRelease(function (info) {
      if (winCta && info.winUrl) winCta.setAttribute("href", info.winUrl);
      if (info.chromeUrl) {
        chromeCtas.forEach(function (link) { link.setAttribute("href", info.chromeUrl); });
      }
      if (info.firefoxUrl) {
        firefoxCtas.forEach(function (link) { link.setAttribute("href", info.firefoxUrl); });
      }
    });

    window.addEventListener("pageshow", function () {
      setPlatform(manualOverride ? activeOs : (detectPlatform(navigator) || "linux"), false);
    });
  }

  function initScrollSpy() {
    function wireSpy(selector, alwaysSelectFirst) {
      var links = Array.prototype.slice.call(document.querySelectorAll(selector)).filter(function (a) {
        var href = a.getAttribute("href") || "";
        return href.charAt(0) === "#" && href.length > 1;
      });
      if (!links.length) return;

      var entries = links.map(function (link) {
        var id = link.getAttribute("href").slice(1);
        return { id: id, link: link, target: document.getElementById(id) };
      }).filter(function (item) {
        return !!item.target;
      });
      if (!entries.length) return;

      function setActive(activeId) {
        entries.forEach(function (item) {
          var on = item.id === activeId;
          item.link.classList.toggle("is-active", on);
          if (on) item.link.setAttribute("aria-current", "location");
          else item.link.removeAttribute("aria-current");
        });
      }

      function computeActive() {
        var doc = document.documentElement;
        var atBottom = window.innerHeight + window.scrollY >= doc.scrollHeight - 24;
        if (atBottom && window.scrollY > 40) {
          return entries[entries.length - 1].id;
        }
        var header = document.querySelector(".site-header");
        var offset = (header ? header.getBoundingClientRect().height : 56) + 56;
        var current = null;
        for (var i = 0; i < entries.length; i++) {
          var top = entries[i].target.getBoundingClientRect().top;
          if (top <= offset) current = entries[i].id;
        }
        if (!current && alwaysSelectFirst) return entries[0].id;
        return current;
      }

      var ticking = false;
      function onScroll() {
        if (ticking) return;
        ticking = true;
        window.requestAnimationFrame(function () {
          ticking = false;
          setActive(computeActive());
        });
      }

      entries.forEach(function (item) {
        item.link.addEventListener("click", function () {
          setActive(item.id);
        });
      });

      window.addEventListener("scroll", onScroll, { passive: true });
      window.addEventListener("resize", onScroll, { passive: true });
      window.addEventListener("hashchange", function () {
        var h = (window.location.hash || "").replace(/^#/, "");
        var match = entries.some(function (e) { return e.id === h; });
        setActive(match ? h : computeActive());
      });

      var initialHash = (window.location.hash || "").replace(/^#/, "");
      var hasHash = entries.some(function (e) { return e.id === initialHash; });
      setActive(hasHash ? initialHash : computeActive());
    }

    wireSpy(".site-nav a", false);
    wireSpy(".docs-nav a", true);
  }

  initThemeAndMenu();
  initInstallSwitcher();
  initScrollSpy();
})();

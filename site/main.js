// Tokencup download site. No trackers, no storage, no network except release.json from this site.
(function () {
  "use strict";
  var d = document.documentElement;
  var reduce = window.matchMedia && matchMedia("(prefers-reduced-motion: reduce)").matches;
  var titles = {
    "zh-CN": "Tokencup · 看清 AI 编程额度花在了哪里",
    en: "Tokencup · See where your AI coding limit went",
  };
  var t = function (zh, en) { return '<span lang="zh-CN">' + zh + '</span><span lang="en">' + en + "</span>"; };
  var $ = function (s, r) { return (r || document).querySelector(s); };
  var $$ = function (s, r) { return Array.prototype.slice.call((r || document).querySelectorAll(s)); };

  // ---- Language -----------------------------------------------------------
  function setLang(lang) {
    d.lang = lang;
    document.title = titles[lang];
  }
  document.title = titles[d.lang] || titles.en;
  var toggle = $("#lang-toggle");
  if (toggle) toggle.addEventListener("click", function () {
    var next = d.lang === "en" ? "zh-CN" : "en";
    setLang(next);
    // Remember the choice in the address only: no cookies, no storage.
    var url = new URL(location.href);
    url.searchParams.set("lang", next === "en" ? "en" : "zh");
    history.replaceState(null, "", url);
  });

  // ---- Platform -----------------------------------------------------------
  function detect() {
    var q = new URLSearchParams(location.search).get("os");
    if (q && /^(windows|macos|linux|mobile)$/.test(q)) return q;
    var uad = navigator.userAgentData;
    if (uad && uad.platform) {
      var p = uad.platform.toLowerCase();
      if (uad.mobile || p === "android" || p === "ios") return "mobile";
      if (p.indexOf("win") === 0) return "windows";
      if (p.indexOf("mac") === 0) return "macos";
      if (p.indexOf("linux") === 0 || p.indexOf("chrome os") === 0 || p === "chromeos") return "linux";
    }
    var ua = navigator.userAgent || "";
    if (/Android|iPhone|iPad|iPod|Mobile/i.test(ua)) return "mobile";
    // iPadOS reports itself as a Mac; a touch screen gives it away.
    if (/Macintosh|Mac OS X/i.test(ua)) return navigator.maxTouchPoints > 1 ? "mobile" : "macos";
    if (/Windows/i.test(ua)) return "windows";
    if (/Linux|X11|CrOS/i.test(ua)) return "linux";
    return "windows";
  }
  var os = detect();
  d.setAttribute("data-os", os);
  var names = { windows: "Windows", macos: "macOS", linux: "Linux" };

  function fileUrl(host, repo, tag, file) {
    var base = host === "gitee" ? "https://gitee.com/" : "https://github.com/";
    return base + repo + "/releases/download/" + tag + "/" + encodeURIComponent(file);
  }

  function arrange(release) {
    var box = $("#platforms");
    var target = os === "mobile" ? "windows" : os;
    var card = box && $('[data-os="' + target + '"]', box);
    if (card) {
      card.classList.add("primary");
      box.insertBefore(card, box.firstChild);
    }
    var entry = release && release.platforms && release.platforms[target];
    var available = release ? !!(entry && entry.file) : target === "windows";
    var hint = $("#dl-hint");
    var cta = $("#hero-cta-text");
    if (os === "mobile") {
      if (hint) hint.innerHTML = t("Tokencup 是电脑软件。请在电脑上打开 tokencup.seekseed.site 下载。",
        "Tokencup is a desktop app. Open tokencup.seekseed.site on your computer to download it.");
      if (cta) cta.innerHTML = t("查看下载", "See downloads");
    } else if (available) {
      var preview = !!(entry && entry.preview);
      if (cta) cta.innerHTML = t("下载 " + names[target] + (preview ? " 预览版" : " 版"),
        "Download for " + names[target] + (preview ? " (preview)" : ""));
      if (hint) hint.innerHTML = t("已为你识别出 " + names[target] + "，其他系统在下方。",
        "We picked " + names[target] + " for you. Other systems are listed below.");
      // The button's icon is the Windows logo.
      var logo = $("#hero-cta .os-ico");
      if (logo && target !== "windows") logo.style.display = "none";
    } else {
      if (cta) cta.innerHTML = t(names[target] + " 版即将推出", names[target] + " version coming soon");
      if (hint) hint.innerHTML = t(names[target] + " 版还在测试中。可以先关注新版本，Windows 版现在就能下载。",
        "The " + names[target] + " version is still being tested. Watch for releases; Windows is available now.");
      var ico = $("#hero-cta .os-ico");
      if (ico) ico.style.display = "none";
    }
  }

  function mb(bytes) { return (bytes / 1048576).toFixed(1) + " MB"; }

  function apply(release) {
    var tag = release.tag, gh = release.repo.github, ge = release.repo.gitee;
    $$("[data-ver]").forEach(function (el) { el.textContent = tag; });
    $$("[data-date]").forEach(function (el) { el.textContent = release.date; });
    $$("[data-notes]").forEach(function (el) { el.href = "https://github.com/" + gh + "/releases/tag/" + tag; });
    Object.keys(release.platforms || {}).forEach(function (name) {
      var entry = release.platforms[name];
      var card = $('.plat[data-os="' + name + '"]');
      if (!card) return;
      if (!entry || !entry.file) return; // stays "coming soon"
      // A platform shipped: its card shows the download part of its markup.
      card.classList.remove("soon");
      // Links with data-more point to another file of the platform, such as the Linux deb.
      $$("[data-dl]", card).forEach(function (a) {
        var more = a.getAttribute("data-more");
        var file = more ? (entry.more || []).filter(function (m) { return m.id === more; })[0] : entry;
        if (!file || !file.file) return; // keeps the link to the releases page
        // Keep a working fallback URL, but show only the real download source.
        var host = file.gitee === false ? "github" : a.getAttribute("data-dl");
        a.href = fileUrl(host, host === "gitee" ? ge : gh, tag, file.file);
        if (file.gitee === false) {
          if (a.getAttribute("data-dl") === "gitee") {
            (a.closest("[data-mirror]") || a).style.display = "none";
          } else if (!more) {
            a.classList.replace("btn-glass", "btn-dark");
          }
        }
      });
      $$("[data-size]", card).forEach(function (el) {
        if (entry.size) el.textContent = mb(entry.size); else el.remove();
      });
    });
  }

  fetch("release.json", { cache: "no-cache" })
    .then(function (r) { if (!r.ok) throw new Error(r.status); return r.json(); })
    .then(function (release) { apply(release); arrange(release); })
    .catch(function () { arrange(null); }); // links fall back to the releases pages

  // ---- One-shot reveal and count-up ---------------------------------------
  function countUp(el) {
    var end = parseFloat(el.getAttribute("data-count"));
    var dec = parseInt(el.getAttribute("data-dec"), 10) || 0;
    if (reduce || !isFinite(end)) return;
    var start = null, dur = 1100;
    el.textContent = (0).toFixed(dec);
    function step(now) {
      if (start === null) start = now;
      var k = Math.min(1, (now - start) / dur);
      var e = 1 - Math.pow(1 - k, 4);
      el.textContent = (end * e).toFixed(dec);
      if (k < 1) requestAnimationFrame(step); // stops by itself; rAF also pauses in hidden tabs
    }
    requestAnimationFrame(step);
  }
  var blocks = $$(".reveal");
  if (reduce || !("IntersectionObserver" in window)) {
    blocks.forEach(function (el) { el.classList.add("in"); });
    return;
  }
  var io = new IntersectionObserver(function (entries) {
    entries.forEach(function (entry) {
      if (!entry.isIntersecting) return;
      var el = entry.target;
      el.classList.add("in");
      $$("[data-count]", el).forEach(countUp);
      io.unobserve(el);
    });
  }, { rootMargin: "0px 0px -8% 0px", threshold: 0.08 });
  blocks.forEach(function (el) { io.observe(el); });
})();

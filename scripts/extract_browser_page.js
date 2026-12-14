async () => {
  const TARGETS = [
    {
      site: "youtube",
      match: (pathname, search) => new URLSearchParams(search).get("v") === "vZRP-dSqHpI",
      name: "YouTube Walkthrough",
      url: "https://youtu.be/vZRP-dSqHpI",
      idPrefix: "yt:",
    },
    {
      site: "nexus",
      match: (pathname) => /^\/unrealtournament2004\/mods\/2516(?:\/|$)/i.test(pathname),
      name: "Nexus Mods",
      url: "https://www.nexusmods.com/unrealtournament2004/mods/2516",
      idPrefix: "nexus:",
    },
    {
      site: "reddit",
      match: (pathname) => /^\/r\/unrealtournament\/comments\/1yaj3f8(?:\/|$)/i.test(pathname),
      name: "Reddit r/unrealtournament",
      url: "https://www.reddit.com/r/unrealtournament/comments/1yaj3f8/i_built_unrealizer_v010_an_opensource_3d_viewer/",
      idPrefix: "rd-ut:",
    },
    {
      site: "reddit",
      match: (pathname) => /^\/r\/unrealengine\/comments\/1yaj426(?:\/|$)/i.test(pathname),
      name: "Reddit r/unrealengine",
      url: "https://www.reddit.com/r/unrealengine/comments/1yaj426/i_built_unrealizer_v010_an_opensource_3d_viewer/",
      idPrefix: "rd-ue:",
    },
  ];

  const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

  const parseCount = (raw) => {
    if (raw === null || raw === undefined) return null;
    const s = String(raw).trim().replace(/,/g, "");
    if (!s) return null;
    const m =
      s.match(/^(-?\d+(?:\.\d+)?)\s*([kKmMbB])?$/) ||
      s.match(/(-?\d+(?:\.\d+)?)\s*([kKmMbB])?(?![A-Za-z])/);
    if (!m) return null;
    const num = parseFloat(m[1]);
    if (!Number.isFinite(num)) return null;
    const mult = { k: 1e3, m: 1e6, b: 1e9 }[(m[2] || "").toLowerCase()] || 1;
    return Math.round(num * mult);
  };

  const cleanText = (raw, limit = 200) => {
    const s = String(raw || "").replace(/\s+/g, " ").trim();
    const chars = Array.from(s);
    if (chars.length <= limit) return s;
    return chars.slice(0, Math.max(0, limit - 3)).join("") + "...";
  };

  const simpleHash = (str) => {
    let h = 0x811c9dc5;
    const s = String(str || "");
    for (let i = 0; i < s.length; i++) {
      h ^= s.charCodeAt(i);
      h = Math.imul(h, 0x01000193);
    }
    return (h >>> 0).toString(16).padStart(8, "0");
  };

  const hostname = (location.hostname || "").toLowerCase();
  const isHost = (domain) => hostname === domain || hostname.endsWith("." + domain);
  const pathname = location.pathname || "";
  const search = location.search || "";

  let siteKey = "unknown";
  if (isHost("nexusmods.com")) siteKey = "nexus";
  else if (isHost("youtube.com")) siteKey = "youtube";
  else if (isHost("reddit.com")) siteKey = "reddit";

  const target = TARGETS.find((t) => t.site === siteKey && t.match(pathname, search)) || null;
  const canonicalName = target ? target.name : (document.title || hostname);
  const canonicalUrl = target ? target.url : location.href;
  const idPrefix = target ? target.idPrefix : "";

  const muteAndPauseAll = () => {
    document.querySelectorAll("video").forEach((v) => {
      try {
        if (!v.paused) v.pause();
        v.muted = true;
      } catch (_) {}
    });
    const player = document.getElementById("movie_player");
    if (player) {
      try {
        if (typeof player.mute === "function") player.mute();
        if (typeof player.pauseVideo === "function") player.pauseVideo();
      } catch (_) {}
    }
  };

  if (siteKey === "youtube") {
    muteAndPauseAll();
    if (!window.__monitorPlayGuard) {
      window.__monitorPlayGuard = true;
      document.addEventListener(
        "play",
        (ev) => {
          const t = ev.target;
          if (t && t.tagName === "VIDEO") {
            try {
              t.muted = true;
              t.pause();
            } catch (_) {}
          }
        },
        true
      );
    }
  }

  const queryAllWithShadow = (selector, root = document, depth = 0) => {
    const out = [];
    if (!root || depth > 4) return out;
    try {
      out.push(...root.querySelectorAll(selector));
      const all = root.querySelectorAll("*");
      for (let i = 0; i < all.length && i < 400; i++) {
        if (all[i].shadowRoot) {
          out.push(...queryAllWithShadow(selector, all[i].shadowRoot, depth + 1));
        }
      }
    } catch (_) {}
    return out;
  };

  const isVisibleEl = (el) => {
    if (!el) return false;
    try {
      const style = window.getComputedStyle(el);
      if (style.display === "none" || style.visibility === "hidden" || parseFloat(style.opacity) === 0) {
        return false;
      }
      const rect = el.getBoundingClientRect();
      return rect.width > 10 && rect.height > 10;
    } catch (_) {
      return true;
    }
  };

  const detectBotGate = () => {
    try {
      const nav = performance.getEntriesByType("navigation")[0];
      if (nav && (nav.responseStatus === 403 || nav.responseStatus === 429 || nav.responseStatus === 503)) {
        return true;
      }
    } catch (_) {}

    const titleLower = (document.title || "").toLowerCase();
    const titleMarkers = [
      "just a moment",
      "attention required",
      "verify you are human",
      "access denied",
      "robot check",
      "security verification",
    ];
    for (const marker of titleMarkers) {
      if (titleLower.includes(marker)) return true;
    }

    const alwaysBlockSelectors = [
      "#challenge-running",
      "#cf-challenge-running",
      "#challenge-form",
      ".cf-turnstile",
      'iframe[src*="challenges.cloudflare.com"]',
      'iframe[src*="turnstile"]',
      'iframe[title*="challenge" i]',
    ];
    for (const sel of alwaysBlockSelectors) {
      if (queryAllWithShadow(sel).length > 0) return true;
    }

    const hasMainContent = !!document.querySelector(
      "shreddit-post, .thing.link, li.stat-totaldls, ytd-watch-metadata"
    );
    const captchaNodes = queryAllWithShadow(
      'iframe[src*="recaptcha"], iframe[src*="hcaptcha"], .g-recaptcha, .h-captcha, [data-sitekey]'
    );
    for (const node of captchaNodes) {
      const src = (node.getAttribute?.("src") || "").toLowerCase();
      const isInvisibleBadge =
        node.tagName === "IFRAME" &&
        src.includes("recaptcha") &&
        src.includes("/anchor") &&
        src.includes("size=invisible") &&
        !src.includes("bframe");
      if (!hasMainContent || (isVisibleEl(node) && !isInvisibleBadge)) {
        return true;
      }
    }

    const bodyLower = (document.body?.innerText || "")
      .slice(0, 2000)
      .toLowerCase()
      .replace(/[\u2018\u2019]/g, "'");
    const bodyMarkers = [
      "verify you are human",
      "checking your browser before accessing",
      "checking if the site connection is secure",
      "performing security verification",
      "please complete the security check",
      "unusual traffic",
      "whoa there, pardner",
      "you've been blocked by network security",
    ];
    for (const marker of bodyMarkers) {
      if (bodyLower.includes(marker)) return true;
    }
    return false;
  };

  const botBlockedResult = () => ({
    name: canonicalName,
    url: canonicalUrl,
    status: "manual_check_needed",
    bot_blocked: true,
    note: "CAPTCHA or bot check shown (stopped without bypassing)",
    stats: {},
    items: [],
  });

  if (detectBotGate()) {
    return botBlockedResult();
  }

  if (!target) {
    return {
      name: canonicalName,
      url: canonicalUrl,
      status: "manual_check_needed",
      note: siteKey === "unknown" ? "Unsupported hostname for extractor" : `Unexpected ${siteKey} path: ${currentPath}`,
      stats: {},
      items: [],
    };
  }

  if (siteKey === "nexus") {
    const deadline = Date.now() + 4000;
    while (Date.now() < deadline) {
      if (detectBotGate()) return botBlockedResult();
      if (
        document.querySelector(
          "li.comment, .comment-content-text, .comments-empty, .no-comments, #comment-container"
        )
      ) {
        break;
      }
      await sleep(300);
    }
    if (detectBotGate()) return botBlockedResult();

    const stats = {};
    const statSelectors = {
      endorsements: "li.stat-endorsements .stat",
      unique_downloads: "li.stat-uniquedls .stat",
      downloads: "li.stat-totaldls .stat",
      views: "li.stat-totalviews .stat",
    };
    for (const [key, sel] of Object.entries(statSelectors)) {
      const val = parseCount(document.querySelector(sel)?.innerText);
      if (val !== null) stats[key] = val;
    }
    const postsVal = parseCount(document.querySelector("#mod-page-tab-posts")?.innerText);
    if (postsVal !== null) stats.comments = postsVal;
    const bugsVal = parseCount(document.querySelector("#mod-page-tab-bugs")?.innerText);
    if (bugsVal !== null) stats.bugs = bugsVal;

    if (stats.downloads === undefined && stats.views === undefined) {
      return {
        name: canonicalName,
        url: canonicalUrl,
        status: "manual_check_needed",
        note: "Could not locate Nexus Mods stats in page DOM.",
        stats: {},
        items: [],
      };
    }

    const items = [];
    const seenIds = new Set();
    for (const li of Array.from(document.querySelectorAll('li.comment[id^="comment-"]')).slice(0, 40)) {
      const rawId = (li.id || "").replace(/^comment-/, "");
      const author =
        li.querySelector(".comment-name a, .comment-name")?.innerText?.trim() ||
        li.querySelector(".comment-user img")?.getAttribute("alt")?.trim() ||
        "unknown";
      const when =
        li.querySelector("time")?.getAttribute("datetime") ||
        li.querySelector("time")?.innerText?.trim() ||
        "";
      const text = cleanText(li.querySelector(".comment-content-text")?.innerText || "");
      const id = rawId ? `${idPrefix}${rawId}` : `${idPrefix}h:${simpleHash(`${author}|${text}`)}`;
      if (seenIds.has(id)) continue;
      seenIds.add(id);
      items.push({ id, author, when, text });
    }

    return {
      name: canonicalName,
      url: canonicalUrl,
      status: "ok",
      stats,
      items,
    };
  }

  if (siteKey === "youtube") {
    muteAndPauseAll();
    window.scrollTo(0, 750);

    const deadline = Date.now() + 4000;
    while (Date.now() < deadline) {
      muteAndPauseAll();
      if (detectBotGate()) return botBlockedResult();
      const countTxt = (
        document.querySelector("ytd-comments-header-renderer #count")?.innerText || ""
      ).trim();
      const disabledTxt = (
        document.querySelector("#comments ytd-message-renderer #message")?.innerText || ""
      ).trim();
      if (countTxt || disabledTxt || document.querySelector("ytd-comment-thread-renderer")) {
        break;
      }
      await sleep(300);
    }
    muteAndPauseAll();
    if (detectBotGate()) return botBlockedResult();

    const h1Title = (document.querySelector("h1.ytd-watch-metadata")?.innerText || "").trim();
    const title = (
      h1Title ||
      document.title.replace(/^\(\d+\)\s*/, "").replace(/\s*-\s*YouTube$/, "")
    ).trim();

    let views = parseCount(window.ytInitialPlayerResponse?.videoDetails?.viewCount);
    if (views === null) {
      const infoText =
        document.querySelector("#info span, ytd-video-view-count-renderer, #description-inner")
          ?.innerText || "";
      const vm = infoText.match(/([\d,.]+[kKmMbB]?)\s+views?/i);
      if (vm) views = parseCount(vm[1]);
    }

    if (views === null) {
      return {
        name: canonicalName,
        url: canonicalUrl,
        status: "manual_check_needed",
        note: "Could not locate YouTube view count (consent, unavailable, or still loading).",
        stats: {},
        items: [],
      };
    }

    let likes = null;
    const likeBtn = document.querySelector(
      'like-button-view-model button, #segmented-like-button button, button[aria-label*="like this video"]'
    );
    if (likeBtn) {
      const btnText = (likeBtn.innerText || "").trim();
      if (btnText) likes = parseCount(btnText);
      if (likes === null) {
        const aria = likeBtn.getAttribute("aria-label") || "";
        const am =
          aria.match(/(\d[\d,.]*[kKmMbB]?)\s+other\s+people/i) ||
          aria.match(/(\d[\d,.]*[kKmMbB]?)\s+likes?/i);
        if (am) likes = parseCount(am[1]);
      }
    }

    const commentHeader =
      document.querySelector("ytd-comments-header-renderer #count, #comments #count")?.innerText || "";
    const comments = parseCount(commentHeader);

    const stats = { views };
    if (title) stats.title = title;
    if (likes !== null) stats.likes = likes;
    if (comments !== null) stats.comments = comments;

    const items = [];
    const seenIds = new Set();
    for (const t of Array.from(document.querySelectorAll("ytd-comment-thread-renderer")).slice(0, 30)) {
      const timeLink = t.querySelector("#published-time-text a, .published-time-text a");
      const href = timeLink?.href || "";
      const lc = (href.match(/[?&]lc=([^&]+)/) || [])[1];
      const author = (t.querySelector("#author-text")?.innerText || "unknown").trim();
      const when = (timeLink?.innerText || "").trim();
      const text = cleanText(t.querySelector("#content-text")?.innerText || "");
      const id = lc ? `${idPrefix}${lc}` : `${idPrefix}h:${simpleHash(`${author}|${text}`)}`;
      if (seenIds.has(id)) continue;
      seenIds.add(id);
      items.push({ id, author, when, text });
    }

    return {
      name: canonicalName,
      url: canonicalUrl,
      status: "ok",
      stats,
      items,
    };
  }

  if (siteKey === "reddit") {
    const deadline = Date.now() + 3000;
    while (Date.now() < deadline) {
      if (detectBotGate()) return botBlockedResult();
      if (document.querySelector("shreddit-post, .thing.link")) break;
      await sleep(300);
    }
    if (detectBotGate()) return botBlockedResult();

    const post = document.querySelector("shreddit-post");
    if (post) {
      const stats = {};
      const upvotes = parseCount(post.getAttribute("score"));
      if (upvotes !== null) stats.upvotes = upvotes;
      const replies = parseCount(post.getAttribute("comment-count"));
      if (replies !== null) stats.replies = replies;

      const items = [];
      const seenIds = new Set();
      for (const c of Array.from(document.querySelectorAll("shreddit-comment")).slice(0, 40)) {
        const author = (c.getAttribute("author") || "unknown").trim();
        const timeEl = c.querySelector("faceplate-timeago time");
        const when = (timeEl?.getAttribute("datetime") || timeEl?.innerText || "").trim();
        const text = cleanText(c.querySelector('[slot="comment"]')?.innerText || "");
        const thingId = c.getAttribute("thingid");
        const id = thingId ? `${idPrefix}${thingId}` : `${idPrefix}h:${simpleHash(`${author}|${text}`)}`;
        if (seenIds.has(id)) continue;
        seenIds.add(id);
        items.push({ id, author, when, text });
      }

      return {
        name: canonicalName,
        url: canonicalUrl,
        status: "ok",
        stats,
        items,
      };
    }

    const oldPost = document.querySelector(".thing.link");
    if (oldPost) {
      const stats = {};
      const upvotes = parseCount(oldPost.querySelector(".score.unvoted")?.innerText);
      if (upvotes !== null) stats.upvotes = upvotes;
      const replies = parseCount(oldPost.querySelector(".comments")?.innerText);
      if (replies !== null) stats.replies = replies;

      const items = [];
      const seenIds = new Set();
      for (const c of Array.from(document.querySelectorAll(".thing.comment")).slice(0, 40)) {
        const author = (c.querySelector("a.author")?.innerText || "unknown").trim();
        const timeEl = c.querySelector("time");
        const when = (timeEl?.getAttribute("datetime") || timeEl?.innerText || "").trim();
        const text = cleanText(c.querySelector(".usertext-body .md")?.innerText || "");
        const thingId = c.getAttribute("data-fullname");
        const id = thingId ? `${idPrefix}${thingId}` : `${idPrefix}h:${simpleHash(`${author}|${text}`)}`;
        if (seenIds.has(id)) continue;
        seenIds.add(id);
        items.push({ id, author, when, text });
      }

      return {
        name: canonicalName,
        url: canonicalUrl,
        status: "ok",
        stats,
        items,
      };
    }

    return {
      name: canonicalName,
      url: canonicalUrl,
      status: "manual_check_needed",
      note: "Could not locate Reddit post/comments in page DOM.",
      stats: {},
      items: [],
    };
  }

  return {
    name: canonicalName,
    url: canonicalUrl,
    status: "manual_check_needed",
    note: "Unsupported hostname for extractor",
    stats: {},
    items: [],
  };
}

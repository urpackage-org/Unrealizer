#!/usr/bin/env python3
"""Monitor all 10 Unrealizer v0.1.0 release channels for feedback, downloads, and status updates.

Stdlib-only (`python3 -I` safe). Never solves or bypasses CAPTCHAs or bot challenges:
sites that return HTTP 403/429/503 or Cloudflare/JS interstitials are marked `manual_check_needed`.
Persists state under `work/monitor/state.json` and writes daily reports under
`work/monitor/reports/YYYY-MM-DD.md`.
"""
from __future__ import annotations

import argparse
import html
import json
import re
import urllib.error
import urllib.parse
import urllib.request
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

REPO = Path(__file__).resolve().parents[1]
MONITOR_DIR = REPO / "work" / "monitor"
STATE_PATH = MONITOR_DIR / "state.json"
REPORTS_DIR = MONITOR_DIR / "reports"

HEADERS = {
    "User-Agent": "UnrealizerReleaseMonitor/1.0 (+https://github.com/urpackage-org/Unrealizer; Unreal community release monitor)",
    "Accept": "text/html,application/xhtml+xml,application/json;q=0.9,*/*;q=0.8",
    "Accept-Language": "en-US,en;q=0.9",
}

INTERSTITIAL_MARKERS = (
    "<title>just a moment...</title>",
    "cf-browser-verification",
    "attention required! | cloudflare",
    "checking your browser before accessing",
    "verify you are human",
)


def fetch_text(url: str, timeout: int = 20, extra_headers: dict[str, str] | None = None) -> tuple[int, str, str]:
    """Return (status_code, final_text, error_or_reason)."""
    hdrs = dict(HEADERS)
    if extra_headers:
        hdrs.update(extra_headers)
    req = urllib.request.Request(url, headers=hdrs)
    try:
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            raw = resp.read(2 * 1024 * 1024)
            charset = resp.headers.get_content_charset() or "utf-8"
            return resp.status, raw.decode(charset, errors="replace"), ""
    except urllib.error.HTTPError as e:
        body = ""
        try:
            body = e.read(64 * 1024).decode("utf-8", errors="replace")
        except Exception:
            pass
        return e.code, body, f"HTTP {e.code} {e.reason}"
    except Exception as e:
        return 0, "", f"{type(e).__name__}: {e}"


def is_bot_challenge(status: int, body: str, *, is_json: bool = False) -> str | None:
    if status in (403, 429, 503):
        return f"HTTP {status} (access blocked / rate limited)"
    if is_json:
        return None
    head = body[:12000].lower()
    for marker in INTERSTITIAL_MARKERS:
        if marker in head:
            return f"Bot/CAPTCHA challenge ({marker})"
    if status != 200 and ("g-recaptcha" in head or "hcaptcha" in head):
        return "CAPTCHA gate"
    return None


def strip_tags(raw_html: str) -> str:
    txt = re.sub(r"(?is)<(script|style)[^>]*>.*?</\1>", " ", raw_html)
    txt = re.sub(r"(?i)<br\s*/?>", "\n", txt)
    txt = re.sub(r"<[^>]+>", " ", txt)
    txt = html.unescape(txt)
    return re.sub(r"\s+", " ", txt).strip()


def snippet(txt: str, limit: int = 200) -> str:
    txt = re.sub(r"\s+", " ", txt).strip()
    return txt if len(txt) <= limit else txt[: limit - 3] + "..."


def check_github(prev_stats: dict[str, Any]) -> dict[str, Any]:
    repo_url = "https://api.github.com/repos/urpackage-org/Unrealizer"
    rel_url = "https://api.github.com/repos/urpackage-org/Unrealizer/releases/tags/v0.1.0"
    issues_url = "https://api.github.com/repos/urpackage-org/Unrealizer/issues?state=open&per_page=50"
    gh_headers = {"Accept": "application/vnd.github+json", "X-GitHub-Api-Version": "2022-11-28"}
    res: dict[str, Any] = {
        "name": "GitHub (urpackage-org/Unrealizer)",
        "url": "https://github.com/urpackage-org/Unrealizer/releases/tag/v0.1.0",
        "status": "ok",
        "stats": {},
        "items": [],
    }
    old_st = prev_stats.get(res["name"]) or {}

    st1, b1, err1 = fetch_text(repo_url, extra_headers=gh_headers)
    ch1 = is_bot_challenge(st1, b1, is_json=True)
    if ch1 or st1 != 200:
        res["status"] = "manual_check_needed"
        res["note"] = ch1 or err1 or f"HTTP {st1}"
        return res
    try:
        repo = json.loads(b1)
        res["stats"]["stars"] = repo.get("stargazers_count", 0)
        res["stats"]["forks"] = repo.get("forks_count", 0)
        res["stats"]["open_issues"] = repo.get("open_issues_count", 0)
    except Exception as e:
        res["status"] = "manual_check_needed"
        res["note"] = f"Repo JSON parse failed: {e}"
        return res

    st2, b2, err2 = fetch_text(rel_url, extra_headers=gh_headers)
    if st2 == 200 and b2:
        try:
            rel = json.loads(b2)
            assets = rel.get("assets") or []
            res["stats"]["downloads"] = sum(int(a.get("download_count", 0)) for a in assets)
            parts = [f"{a.get('name')}: {a.get('download_count', 0)}" for a in assets if a.get("name")]
            if parts:
                res["note"] = "; ".join(parts)
        except Exception as e:
            if isinstance(old_st.get("downloads"), int):
                res["stats"]["downloads"] = old_st["downloads"]
            res["note"] = f"Release JSON parse warning: {e}"
    else:
        if isinstance(old_st.get("downloads"), int):
            res["stats"]["downloads"] = old_st["downloads"]
        if err2 or st2 != 200:
            res["note"] = f"Release fetch warning: {err2 or f'HTTP {st2}'}"

    st3, b3, err3 = fetch_text(issues_url, extra_headers=gh_headers)
    if st3 == 200 and b3:
        try:
            issues = json.loads(b3)
            for iss in issues:
                num = iss.get("number")
                if num is None:
                    continue
                kind = "PR" if "pull_request" in iss else "Issue"
                author = (iss.get("user") or {}).get("login") or "unknown"
                when = (iss.get("created_at") or "").replace("T", " ").replace("Z", " UTC")
                title = iss.get("title") or ""
                item_url = iss.get("html_url") or res["url"]
                res["items"].append({
                    "id": f"gh-issue:{num}",
                    "author": author,
                    "when": when,
                    "text": snippet(f"[{kind} #{num}] {title}"),
                    "url": item_url,
                })
        except Exception as e:
            res["note"] = f"{res.get('note', '')} Issues JSON parse warning: {e}".strip()
    elif err3 or st3 != 200:
        res["note"] = f"{res.get('note', '')} Issues fetch warning: {err3 or f'HTTP {st3}'}".strip()
    return res


def check_youtube() -> dict[str, Any]:
    url = "https://www.youtube.com/watch?v=vZRP-dSqHpI"
    status, body, err = fetch_text(url)
    res: dict[str, Any] = {"name": "YouTube Walkthrough", "url": "https://youtu.be/vZRP-dSqHpI", "status": "ok", "stats": {}, "items": []}
    challenge = is_bot_challenge(status, body)
    if challenge or status != 200:
        res["status"] = "manual_check_needed"
        res["note"] = challenge or err or f"HTTP {status}"
        return res

    title_m = re.search(r'<meta\s+name="title"\s+content="([^"]+)"', body)
    views_m = re.search(r'"viewCount"\s*:\s*"(\d+)"', body)
    comments_m = re.search(r'"commentCount"\s*:\s*\{\s*"simpleText"\s*:\s*"([\d,]+)"', body)
    if not title_m or not views_m:
        res["status"] = "manual_check_needed"
        res["note"] = "YouTube watch metadata missing (consent/unavailable/interstitial)."
        return res

    res["stats"]["title"] = html.unescape(title_m.group(1))
    res["stats"]["views"] = int(views_m.group(1))
    if comments_m:
        res["stats"]["comments"] = int(comments_m.group(1).replace(",", ""))
    else:
        res["note"] = "Watch page reached; comment count/text hidden until comments load or in Studio."
    return res


def check_gamebanana() -> dict[str, Any]:
    prof_url = "https://gamebanana.com/apiv11/Tool/25223/ProfilePage"
    posts_url = "https://gamebanana.com/apiv11/Tool/25223/Posts?_nPage=1&_nPerpage=20"
    res: dict[str, Any] = {"name": "GameBanana", "url": "https://gamebanana.com/tools/25223", "status": "ok", "stats": {}, "items": []}
    st1, b1, err1 = fetch_text(prof_url, extra_headers={"Accept": "application/json"})
    ch1 = is_bot_challenge(st1, b1, is_json=True)
    if ch1 or st1 != 200:
        res["status"] = "manual_check_needed"
        res["note"] = ch1 or err1 or f"HTTP {st1}"
        return res
    try:
        prof = json.loads(b1)
        if not isinstance(prof, dict) or "_sErrorCode" in prof or "_idRow" not in prof:
            res["status"] = "manual_check_needed"
            res["note"] = f"GameBanana API error: {prof.get('_sErrorMessage') if isinstance(prof, dict) else 'unexpected payload'}"
            return res
        res["stats"]["views"] = prof.get("_nViewCount", 0)
        res["stats"]["likes"] = prof.get("_nLikeCount", 0)
        res["stats"]["downloads"] = prof.get("_nDownloadCount", 0)
        res["stats"]["comments"] = prof.get("_nPostCount", 0)
    except Exception as e:
        res["status"] = "manual_check_needed"
        res["note"] = f"Profile JSON parse failed: {e}"
        return res

    st2, b2, err2 = fetch_text(posts_url, extra_headers={"Accept": "application/json"})
    if st2 == 200 and b2:
        try:
            pdata = json.loads(b2)
            for rec in pdata.get("_aRecords", []):
                pid_val = rec.get("_idRow")
                if not pid_val:
                    continue
                author = (rec.get("_aPoster") or {}).get("_sName") or "unknown"
                ts = rec.get("_tsDateAdded")
                when = datetime.fromtimestamp(ts, tz=timezone.utc).strftime("%Y-%m-%d %H:%M UTC") if ts else ""
                text = strip_tags(rec.get("_sText") or "")
                res["items"].append({"id": f"gb:{pid_val}", "author": author, "when": when, "text": snippet(text)})
        except Exception as e:
            res["note"] = f"Posts JSON parse warning: {e}"
    elif err2:
        res["note"] = f"Posts fetch warning: {err2}"
    return res


def parse_phpbb_posts(url: str, name: str, op_id: str | None) -> dict[str, Any]:
    res: dict[str, Any] = {"name": name, "url": url, "status": "ok", "stats": {}, "items": []}
    next_url: str | None = url
    seen_pages: set[str] = set()
    replies: list[dict[str, Any]] = []
    total_posts = 0

    for page_idx in range(5):
        if not next_url or next_url in seen_pages:
            break
        seen_pages.add(next_url)
        status, body, err = fetch_text(next_url)
        ch = is_bot_challenge(status, body)
        if ch or status != 200:
            if page_idx == 0:
                res["status"] = "manual_check_needed"
                res["note"] = ch or err or f"HTTP {status}"
                return res
            res["note"] = f"Stopped at page {page_idx + 1}: {ch or err or f'HTTP {status}'}"
            break

        starts = [(m.start(), m.group(1)) for m in re.finditer(r'<div[^>]+id="p(\d+)"[^>]*class="[^"]*\bpost\b', body)]
        if not starts:
            starts = [(m.start(), m.group(1)) for m in re.finditer(r'<div[^>]+class="[^"]*\bpost\b[^"]*"[^>]+id="p(\d+)"', body)]
        if not starts:
            if page_idx == 0:
                res["status"] = "manual_check_needed"
                res["note"] = "Could not locate forum posts in HTML (theme or auth wall)."
                return res
            break

        total_posts += len(starts)
        for idx, (pos, pid) in enumerate(starts):
            end = starts[idx + 1][0] if idx + 1 < len(starts) else min(len(body), pos + 35000)
            chunk = body[pos:end]
            if op_id and pid == op_id:
                continue
            if not op_id and page_idx == 0 and idx == 0:
                continue
            auth_m = re.search(r'class="username[^"]*"[^>]*>([^<]+)<', chunk)
            time_m = re.search(r'<time[^>]*datetime="([^"]+)"[^>]*>([^<]*)<', chunk)
            content_m = re.search(r'<div class="content"[^>]*>(.*?)(?:<div\s+id="sig\d*"|<div\s+class="back2top"|</div>\s*</div>)', chunk, re.S)
            if not content_m:
                content_m = re.search(r'<div class="content"[^>]*>(.*?)</div>\s*(?:<div|<dl|<ul|</div)', chunk, re.S)
            author = html.unescape(auth_m.group(1)).strip() if auth_m else "unknown"
            when = (time_m.group(1) or time_m.group(2)).strip() if time_m else ""
            text = strip_tags(content_m.group(1)) if content_m else ""
            replies.append({"id": f"{name}:{pid}", "author": author, "when": when, "text": snippet(text)})

        next_m = re.search(r'<a[^>]+href="([^"]+)"[^>]+rel="next"', body) or re.search(
            r'<a[^>]+rel="next"[^>]+href="([^"]+)"', body
        )
        next_url = urllib.parse.urljoin(next_url, html.unescape(next_m.group(1))) if next_m else None

    res["stats"]["total_posts"] = total_posts
    res["stats"]["replies"] = len(replies)
    res["items"] = replies
    return res


def check_reddit(name: str, rss_url: str, post_url: str, id_prefix: str) -> dict[str, Any]:
    res: dict[str, Any] = {"name": name, "url": post_url, "status": "ok", "stats": {}, "items": []}
    ua = "linux:unrealizer-release-monitor:1.0 (Unreal community release monitor)"
    status, body, err = fetch_text(
        rss_url,
        extra_headers={"User-Agent": ua, "Accept": "application/atom+xml,application/xml;q=0.9,*/*;q=0.8"},
    )
    ch = is_bot_challenge(status, body)
    if ch or status != 200:
        res["status"] = "manual_check_needed"
        res["note"] = ch or err or f"HTTP {status}"
        return res

    entries = re.findall(r"<entry>(.*?)</entry>", body, re.S)
    if not entries:
        res["status"] = "manual_check_needed"
        res["note"] = "Could not parse Reddit RSS entries."
        return res

    replies = []
    for entry in entries[1:]:
        id_m = re.search(r"<id>([^<]+)</id>", entry)
        auth_m = re.search(r"<author>.*?<name>([^<]+)</name>", entry, re.S)
        upd_m = re.search(r"<updated>([^<]+)</updated>", entry)
        cnt_m = re.search(r"<content[^>]*>(.*?)</content>", entry, re.S)
        cid = id_m.group(1) if id_m else str(len(replies))
        author = html.unescape(auth_m.group(1)) if auth_m else "unknown"
        when = upd_m.group(1) if upd_m else ""
        text = strip_tags(html.unescape(cnt_m.group(1))) if cnt_m else ""
        replies.append({"id": f"{id_prefix}:{cid}", "author": author, "when": when, "text": snippet(text)})

    res["stats"]["replies"] = len(replies)
    res["items"] = replies
    return res


def parse_moddb_comments(body: str, site_key: str) -> tuple[int, list[dict[str, Any]]]:
    """Extract ModDB comment rows from public HTML anchored on <div id="<id>" class="row...">."""
    rows = [(m.start(), m.group(1)) for m in re.finditer(r'<div\s+id="(\d+)"\s+class="row\b[^"]*"', body)]
    items: list[dict[str, Any]] = []
    seen_local: set[str] = set()
    for idx, (pos, cid) in enumerate(rows):
        end = rows[idx + 1][0] if idx + 1 < len(rows) else min(len(body), pos + 8000)
        chunk = body[pos:end]
        auth_m = re.search(r'class="author"[^>]*>(.*?)</(?:a|span)>', chunk, re.S) or re.search(
            r'href="https?://[^"]*/members/[^"]+"[^>]*>([^<]+)</a>', chunk
        )
        time_m = re.search(r'<time[^>]*datetime="([^"]+)"[^>]*>(.*?)</time>', chunk, re.S)
        body_m = re.search(r'<div\s+class="comment"[^>]*>(.*?)</div>\s*<span\s+class="actions"', chunk, re.S) or re.search(
            r'<div\s+class="comment"[^>]*>(.*?)</div>', chunk, re.S
        )
        author = strip_tags(auth_m.group(1)) if auth_m else ""
        text = strip_tags(body_m.group(1)) if body_m else ""
        if not author or not text:
            continue
        when = ""
        if time_m:
            g2 = strip_tags(time_m.group(2))
            when = g2 or time_m.group(1).strip()
        item_id = f"{site_key}:{cid}"
        if item_id in seen_local:
            continue
        seen_local.add(item_id)
        items.append({"id": item_id, "author": author, "when": when, "text": snippet(text)})
    return len(rows), items


def check_nexus_or_moddb(name: str, url: str, site: str) -> dict[str, Any]:
    res: dict[str, Any] = {"name": name, "url": url, "status": "ok", "stats": {}, "items": []}
    status, body, err = fetch_text(url)
    ch = is_bot_challenge(status, body)
    if ch or status != 200:
        res["status"] = "manual_check_needed"
        res["note"] = ch or err or f"HTTP {status}"
        return res

    if site == "moddb":
        if "awaiting authorisation" in body.lower() or "currently being processed" in body.lower():
            res["stats"]["approval"] = "pending_review"
        elif "downloadsform" in body or "Download Now" in body:
            res["stats"]["approval"] = "live"
        site_key = re.sub(r"[^a-z0-9]+", "-", name.lower()).strip("-")
        block_count, items = parse_moddb_comments(body, site_key)
        res["stats"]["comment_blocks"] = block_count
        res["items"] = items
    else:
        dl_m = re.search(r"Total DLs(?:</[^>]+>|<[^>]+>|\s)*(\d[\d,]*)", body, re.S)
        if dl_m:
            res["stats"]["downloads"] = int(dl_m.group(1).replace(",", ""))
    return res


def check_website() -> dict[str, Any]:
    url = "https://urpackage.github.io/"
    res: dict[str, Any] = {"name": "urPackage Website", "url": url, "status": "ok", "stats": {}, "items": []}
    status, body, err = fetch_text(url)
    if status != 200 or not body:
        res["status"] = "manual_check_needed"
        res["note"] = err or f"HTTP {status}"
        return res
    res["stats"]["site"] = "up"
    return res


def load_state() -> dict[str, Any]:
    if not STATE_PATH.is_file():
        return {"seen_ids": [], "last_stats": {}, "last_status": {}, "last_run": None}
    try:
        data = json.loads(STATE_PATH.read_text(encoding="utf-8"))
        if not isinstance(data, dict):
            return {"seen_ids": [], "last_stats": {}, "last_status": {}, "last_run": None}
        data.setdefault("last_status", {})
        return data
    except Exception:
        return {"seen_ids": [], "last_stats": {}, "last_status": {}, "last_run": None}


def save_state(seen_ids: set[str], stats_map: dict[str, Any], status_map: dict[str, str], now_iso: str) -> None:
    MONITOR_DIR.mkdir(parents=True, exist_ok=True)
    tmp = STATE_PATH.with_suffix(".json.tmp")
    capped_seen = sorted(seen_ids)[-5000:]
    payload = {"last_run": now_iso, "seen_ids": capped_seen, "last_stats": stats_map, "last_status": status_map}
    tmp.write_text(json.dumps(payload, indent=2) + "\n", encoding="utf-8")
    tmp.replace(STATE_PATH)


def build_report(
    results: list[dict[str, Any]], prev: dict[str, Any], now: datetime
) -> tuple[str, set[str], dict[str, Any], dict[str, str], bool]:
    prev_seen = set(prev.get("seen_ids") or [])
    prev_stats = prev.get("last_stats") or {}
    prev_status = prev.get("last_status") or {}
    new_seen = set(prev_seen)
    cur_stats: dict[str, Any] = {}
    cur_status: dict[str, str] = {}
    new_items: list[tuple[dict[str, Any], dict[str, Any]]] = []
    status_changes: list[str] = []

    for r in results:
        name = r["name"]
        cur_status[name] = r["status"]
        old_st = prev_stats.get(name) or {}
        old_reach = prev_status.get(name)
        if old_reach and old_reach != r["status"]:
            status_changes.append(f"{name} reachability changed: {old_reach} -> {r['status']}")

        if r["status"] != "ok":
            cur_stats[name] = old_st
            continue

        new_st = r.get("stats") or {}
        cur_stats[name] = new_st
        if name == "ModDB":
            if old_st.get("approval") != new_st.get("approval") and new_st.get("approval"):
                old_label = old_st.get("approval") or "unknown"
                status_changes.append(f"ModDB approval changed: {old_label} -> {new_st['approval']}")
            old_blocks = old_st.get("comment_blocks")
            new_blocks = new_st.get("comment_blocks")
            if isinstance(old_blocks, int) and isinstance(new_blocks, int) and new_blocks > old_blocks and not r.get("items"):
                status_changes.append(f"ModDB comment blocks increased: {old_blocks} -> {new_blocks}")

        for metric in ("downloads", "stars", "views", "likes", "open_issues", "comments"):
            old_v = old_st.get(metric)
            new_v = new_st.get(metric)
            if isinstance(old_v, int) and isinstance(new_v, int) and new_v != old_v:
                status_changes.append(f"{name} {metric}: {old_v} -> {new_v}")

        for item in r.get("items") or []:
            if item["id"] not in prev_seen:
                new_items.append((r, item))
                new_seen.add(item["id"])

    lines = [
        f"# Unrealizer v0.1.0 Release Monitor Report ({now.strftime('%Y-%m-%d %H:%M')})",
        "",
        f"Previous check: {prev.get('last_run') or 'first run'}",
        "",
        "## New Feedback, Issues & Replies",
    ]
    if new_items:
        for r, item in new_items:
            link_url = item.get("url") or r["url"]
            lines.append(f"- **{r['name']}** ({item['author']}, {item['when'] or 'recent'}): {item['text']} ([link]({link_url}))")
    else:
        lines.append("- None since last check.")

    lines.extend(["", "## Status & Metric Changes"])
    if status_changes:
        for ch in status_changes:
            lines.append(f"- {ch}")
    else:
        lines.append("- No approval, reachability, download, view, like, or star changes since last check.")

    lines.extend(["", "## Platform Summary"])
    for r in results:
        st = ", ".join(f"{k}={v}" for k, v in (r.get("stats") or {}).items()) or "no metrics"
        if r["status"] == "ok":
            extra = f" ({r['note']})" if r.get("note") else ""
            lines.append(f"- [{r['name']}]({r['url']}): {st}{extra}")
        else:
            lines.append(f"- [{r['name']}]({r['url']}): manual check needed ({r.get('note', 'unavailable')})")

    has_updates = bool(new_items or status_changes)
    return "\n".join(lines) + "\n", new_seen, cur_stats, cur_status, has_updates


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--no-save", action="store_true", help="Do not update state or daily report file.")
    ap.add_argument("--json", action="store_true", help="Print raw JSON results.")
    args = ap.parse_args()

    now = datetime.now().astimezone()
    prev = load_state()
    prev_stats = prev.get("last_stats") or {}

    results = [
        check_github(prev_stats),
        check_youtube(),
        check_nexus_or_moddb("Nexus Mods", "https://www.nexusmods.com/unrealtournament2004/mods/2516", "nexus"),
        check_nexus_or_moddb(
            "ModDB",
            "https://www.moddb.com/games/unreal-tournament-2004/downloads/unrealizer-v010",
            "moddb",
        ),
        check_gamebanana(),
        parse_phpbb_posts("https://www.oldunreal.com/phpBB3/viewtopic.php?t=11553", "OldUnreal Forums", op_id=None),
        parse_phpbb_posts("https://ut99.org/viewtopic.php?t=17421", "UT99.org", op_id=None),
        check_reddit(
            "Reddit r/unrealtournament",
            "https://www.reddit.com/r/unrealtournament/comments/1yaj3f8.rss",
            "https://www.reddit.com/r/unrealtournament/comments/1yaj3f8/i_built_unrealizer_v010_an_opensource_3d_viewer/",
            "rd-ut",
        ),
        check_reddit(
            "Reddit r/unrealengine",
            "https://www.reddit.com/r/unrealengine/comments/1yaj426.rss",
            "https://www.reddit.com/r/unrealengine/comments/1yaj426/i_built_unrealizer_v010_an_opensource_3d_viewer/",
            "rd-ue",
        ),
        check_website(),
    ]

    if args.json:
        print(json.dumps(results, indent=2))
        return 0

    report_md, new_seen, cur_stats, cur_status, has_updates = build_report(results, prev, now)

    print(report_md)
    if not args.no_save:
        REPORTS_DIR.mkdir(parents=True, exist_ok=True)
        report_path = REPORTS_DIR / f"{now.strftime('%Y-%m-%d')}.md"
        if report_path.exists():
            if has_updates or not report_path.read_text(encoding="utf-8").strip():
                with report_path.open("a", encoding="utf-8") as fh:
                    fh.write("\n---\n\n" + report_md)
        else:
            report_path.write_text(report_md, encoding="utf-8")
        save_state(new_seen, cur_stats, cur_status, now.isoformat(timespec="seconds"))
        print(f"Saved report: {report_path} (updates={has_updates})")
    else:
        print(f"Dry run complete (updates={has_updates}, no files saved)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

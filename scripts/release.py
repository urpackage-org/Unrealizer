#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Jared Fisher and Unrealizer contributors
"""Cut an Unrealizer release from start to finish, through the GitHub API.

    python3 scripts/release.py run X.Y.Z               # does every step, asks before each write
    python3 scripts/release.py run X.Y.Z --dry-run     # shows the plan, changes nothing
    python3 scripts/release.py run X.Y.Z --yes         # no questions
    python3 scripts/release.py video X.Y.Z https://youtu.be/ID 3:17
    python3 scripts/release.py check                   # version files agree (local checkout)
    python3 scripts/release.py bump X.Y.Z              # edit the local version files only
    python3 scripts/release.py tidy-branches           # list (or --yes delete) merged branches
    python3 scripts/release.py changelog               # rebuild CHANGELOG.md from every release

`run` works out what is already done from GitHub and skips it, so rerun it after
any stop. Steps: bump PR -> CI -> squash merge -> tag -> wait for release.yml's
draft -> publish with notes -> CHANGELOG.md PR -> Mod Hub and profile PRs -> merge them.

Needs Python 3.9+ and an authenticated `gh` CLI. No local clone state is used
or changed by `run`/`video`/`tidy-branches`.
"""

from __future__ import annotations

import argparse
import base64
import json
import os
import re
import subprocess
import sys
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import pr_guard  # noqa: E402

REPO = "urpackage-org/Unrealizer"
HUB_REPO = "urpackage/urpackage.github.io"
PROFILE_REPO = "urpackage/urpackage"
CRATES = ("unrealizer-cli", "unrealizer-core", "unrealizer-print", "unrealizer-viewer")
ASSETS = (
    "unrealizer-{v}-windows-x86_64-setup.exe",
    "unrealizer-{v}-windows-x86_64.zip",
    "unrealizer-{v}-linux-x86_64.tar.gz",
    "SHA256SUMS.txt",
)
OK_CHECKS = {"success", "skipped", "neutral"}
SEMVER = re.compile(r"^\d+\.\d+\.\d+$")
VER = r"\d+\.\d+\.\d+"
NOTES_MARKER = "<!-- EDIT: write the summary, then delete this line -->"
ROOT = Path(__file__).resolve().parent.parent


# --------------------------------------------------------------------------
# Version rules: (path, regex with groups (prefix)(version)(suffix))
# --------------------------------------------------------------------------
def _cargo_lock_rule(crate: str) -> str:
    return rf'(name = "{crate}"\nversion = ")({VER})(")'


VERSION_FILES: dict[str, list[str]] = {
    "Cargo.toml": [rf'(\[workspace\.package\]\nversion = ")({VER})(")'],
    "Cargo.lock": [_cargo_lock_rule(c) for c in CRATES],
    "README.md": [
        rf"(badge/release-v)({VER})(-)",
        rf'(alt="Release v)({VER})(")',
        rf"(Unrealizer/releases/tag/v)({VER})(\))",
    ],
    "blender/unrealizer_import/blender_manifest.toml": [rf'(^version = ")({VER})(")'],
    "blender/unrealizer_import/__init__.py": [r'("version": \()(\d+, \d+, \d+)(\))'],
    "docs/assets/unrealizer-banner.svg": [rf"(>v)({VER})( // GPL)"],
    "docs/guide/README.md": [rf"(teaches Unrealizer v)({VER})( )"],
    "docs/guide/install.md": [
        rf"(unrealizer-)({VER})(-windows)",
        rf"(unrealizer-)({VER})(-linux)",
        rf"(print `unrealizer )({VER})(`)",
    ],
}


def _norm(v: str) -> str:
    return v.replace(", ", ".")


def find_versions(path: str, text: str) -> list[str]:
    found = []
    for pat in VERSION_FILES[path]:
        ms = re.findall(pat, text, flags=re.M)
        if not ms:
            raise ValueError(f"{path}: pattern not found: {pat}")
        found += [_norm(m[1]) for m in ms]
    return found


def set_version(path: str, text: str, new: str) -> str:
    for pat in VERSION_FILES[path]:
        rep = new.replace(".", ", ") if "(\\d+, " in pat else new
        text = re.sub(pat, lambda m: m.group(1) + rep + m.group(3), text, flags=re.M)
    return text


def site_bump(text: str, old: str, new: str) -> str:
    """Replace the current Unrealizer version in Mod Hub / profile text.

    Only touches `old` right after `v`, `unrealizer-` or `Unrealizer `, and leaves
    the `vX walkthrough video` label for the `video` step."""
    pat = rf"(\bv|\bunrealizer-|\bUnrealizer )({re.escape(old)})(?![\d])(?! walkthrough)"
    return re.sub(pat, lambda m: m.group(1) + new, text, flags=re.I)


def site_version(text: str) -> str | None:
    vs = re.findall(rf"Unrealizer/releases/(?:tag|download)/v({VER})", text)
    return max(vs, key=lambda s: tuple(map(int, s.split(".")))) if vs else None


# --------------------------------------------------------------------------
# gh helpers
# --------------------------------------------------------------------------
class Stop(Exception):
    """A step needs something from a person before the run can go on."""


_tokens: dict[str, str] = {}


def gh(args: list[str], user: str | None = None, data: dict | None = None, ok404: bool = False):
    env = dict(os.environ)
    if user:
        if user not in _tokens:
            r = subprocess.run(["gh", "auth", "token", "--user", user], capture_output=True, text=True)
            _tokens[user] = r.stdout.strip() if r.returncode == 0 else ""
            if not _tokens[user]:
                print(f"  note: no gh login for '{user}', using the active account")
        if _tokens[user]:
            env["GH_TOKEN"] = _tokens[user]
    cmd = ["gh", "api", *args]
    if data is not None:
        cmd += ["--input", "-"]
    r = subprocess.run(cmd, input=json.dumps(data) if data is not None else None,
                       capture_output=True, text=True, env=env)
    if r.returncode != 0:
        if ok404 and ("404" in r.stderr or "Not Found" in r.stdout):
            return None
        raise RuntimeError(f"gh api {' '.join(args)} failed:\n{r.stderr.strip() or r.stdout.strip()}")
    return json.loads(r.stdout) if r.stdout.strip() else None


def get_file(repo: str, path: str, ref: str, user: str | None) -> str:
    j = gh([f"repos/{repo}/contents/{path}?ref={ref}"], user)
    return base64.b64decode(j["content"]).decode("utf-8")


def default_branch(repo: str, user: str | None) -> str:
    return gh([f"repos/{repo}"], user)["default_branch"]


def branch_head(repo: str, branch: str, user: str | None) -> str:
    return gh([f"repos/{repo}/git/ref/heads/{branch}"], user)["object"]["sha"]


def find_pr(repo: str, branch: str, user: str | None):
    owner = repo.split("/")[0]
    prs = gh([f"repos/{repo}/pulls?head={owner}:{branch}&state=all&per_page=5"], user)
    return prs[0] if prs else None


class Run:
    def __init__(self, args):
        self.a = args
        self.dry = args.dry_run

    # -- gating -------------------------------------------------------------
    def ok(self, what: str) -> bool:
        """Ask before a write. Returns False in dry-run (caller prints the plan)."""
        if self.dry:
            print(f"  would: {what}")
            return False
        if self.a.yes:
            print(f"  doing: {what}")
            return True
        if not sys.stdin.isatty():
            raise Stop(f"needs a go: {what}. Rerun with --yes.")
        ans = input(f"  {what}? [y/N] ").strip().lower()
        if ans not in ("y", "yes"):
            raise Stop(f"skipped by you: {what}")
        return True

    # -- generic "commit these files as a PR, then merge" -------------------
    def pr_files(self, repo: str, user: str | None, branch: str, title: str,
                 edits: dict[str, str], merge: bool = True, need_checks: bool = True,
                 base_sha: str | None = None) -> None:
        base = default_branch(repo, user)
        pr = find_pr(repo, branch, user)
        if pr and pr.get("merged_at"):
            print(f"  done: {repo} PR #{pr['number']} merged")
            return
        if not pr or pr["state"] == "closed":
            if not edits:
                print(f"  done: {repo} already up to date")
                return
            for p in edits:
                print(f"  edit: {repo}:{p}")
            if not self.ok(f"push branch {branch} to {repo} and open a PR"):
                return
            head = base_sha or branch_head(repo, base, user)
            base_tree = gh([f"repos/{repo}/git/commits/{head}"], user)["tree"]["sha"]
            tree = gh([f"repos/{repo}/git/trees"], user, {
                "base_tree": base_tree,
                "tree": [{"path": p, "mode": "100644", "type": "blob", "content": t} for p, t in edits.items()],
            })["sha"]
            commit = gh([f"repos/{repo}/git/commits"], user,
                        {"message": title, "tree": tree, "parents": [head]})["sha"]
            if gh([f"repos/{repo}/git/ref/heads/{branch}"], user, ok404=True):
                gh(["-X", "PATCH", f"repos/{repo}/git/refs/heads/{branch}"], user, {"sha": commit, "force": True})
            else:
                gh([f"repos/{repo}/git/refs"], user, {"ref": f"refs/heads/{branch}", "sha": commit})
            pr = gh([f"repos/{repo}/pulls"], user, {"title": title, "head": branch, "base": base, "body": ""})
            print(f"  opened: {pr['html_url']}")
        else:
            print(f"  open: {pr['html_url']}")
        if not merge:
            return
        if need_checks:
            self.wait_checks(repo, pr["head"]["sha"], user)
        self.guard(repo, pr, user, base)
        if self.ok(f"squash-merge {repo} PR #{pr['number']}"):
            gh(["-X", "PUT", f"repos/{repo}/pulls/{pr['number']}/merge"], user,
               {"merge_method": "squash", "commit_title": f"{title} (#{pr['number']})", "commit_message": ""})
            print(f"  merged: {repo} PR #{pr['number']}")
            gh(["-X", "DELETE", f"repos/{repo}/git/refs/heads/{branch}"], user, ok404=True)

    def guard(self, repo: str, pr: dict, user: str | None, base: str) -> None:
        """Refuse to merge a PR that is behind `base` or deletes protected files (see pr_guard.py)."""
        if self.dry:
            return
        pr = gh([f"repos/{repo}/pulls/{pr['number']}"], user)
        cmp = gh([f"repos/{repo}/compare/{base}...{pr['head']['sha']}"], user)
        files, page = [], 1
        while True:
            batch = gh([f"repos/{repo}/pulls/{pr['number']}/files?per_page=100&page={page}"], user)
            files += batch
            if len(batch) < 100:
                break
            page += 1
        deleted = [f["filename"] for f in files if f["status"] == "removed"]
        if any(lb["name"] == "allow-deletions" for lb in pr.get("labels", [])):
            deleted = []
        found = pr_guard.problems(deleted, cmp.get("behind_by", 0))
        if found:
            raise Stop(f"won't merge {repo} PR #{pr['number']}:\n" + "\n".join(found)
                       + "\nUpdate the branch (or fix the deletions), wait for CI, and rerun.")

    def wait_checks(self, repo: str, sha: str, user: str | None) -> None:
        if self.dry:
            print("  would: wait for CI")
            return
        deadline = time.time() + self.a.timeout * 60
        last = None
        while True:
            runs = gh([f"repos/{repo}/commits/{sha}/check-runs?per_page=100"], user)["check_runs"]
            pending = [r["name"] for r in runs if r["status"] != "completed"]
            failed = [r["name"] for r in runs if r["status"] == "completed" and r["conclusion"] not in OK_CHECKS]
            state = f"{len(runs)} checks, {len(pending)} running, {len(failed)} failed"
            if state != last:
                print(f"  ci: {state}")
                last = state
            if failed:
                raise Stop(f"CI failed on {repo}@{sha[:7]}: {', '.join(failed)}")
            if runs and not pending:
                return
            if time.time() > deadline:
                raise Stop(f"CI still running after {self.a.timeout} min; rerun later")
            time.sleep(20)

    # -- steps ---------------------------------------------------------------
    def step_bump(self, v: str) -> None:
        print(f"[1/6] Bump version to {v}")
        user = self.a.gh_user
        base = default_branch(REPO, user)
        head = branch_head(REPO, base, user)
        edits = {}
        for path in VERSION_FILES:
            text = get_file(REPO, path, head, user)
            vers = set(find_versions(path, text))
            if vers != {v}:
                edits[path] = set_version(path, text, v)
        if not edits:
            print(f"  done: {base} is already {v}")
            return
        self.pr_files(REPO, user, f"release/v{v}", f"Release Unrealizer v{v}", edits, base_sha=head)

    def step_tag(self, v: str) -> None:
        print(f"[2/6] Tag v{v}")
        user = self.a.gh_user
        if gh([f"repos/{REPO}/git/ref/tags/v{v}"], user, ok404=True):
            print(f"  done: tag v{v} exists")
            return
        base = default_branch(REPO, user)
        sha = gh([f"repos/{REPO}/git/ref/heads/{base}"], user)["object"]["sha"]
        if not self.dry:
            cargo = get_file(REPO, "Cargo.toml", sha, user)
            if find_versions("Cargo.toml", cargo) != [v]:
                raise Stop(f"{base} is not at {v} yet")
        if self.ok(f"push tag v{v} at {base}@{sha[:7]} (starts release.yml)"):
            gh([f"repos/{REPO}/git/refs"], user, {"ref": f"refs/tags/v{v}", "sha": sha})

    def release(self, v: str):
        rels = gh([f"repos/{REPO}/releases?per_page=20"], self.a.gh_user)
        return next((r for r in rels if r["tag_name"] == f"v{v}"), None)

    def step_publish(self, v: str) -> None:
        print(f"[3/6] Publish the release")
        rel = self.release(v)
        if rel and not rel["draft"]:
            print(f"  done: {rel['html_url']}")
            return
        notes = self.notes(v)
        if self.dry:
            print("  would: wait for release.yml's draft with 4 assets, then set notes and publish")
            return
        deadline = time.time() + self.a.timeout * 60
        last = None
        while True:
            rel = self.release(v)
            have = {x["name"] for x in rel["assets"]} if rel else set()
            want = {a.format(v=v) for a in ASSETS}
            state = f"draft {'found' if rel else 'not made yet'}, {len(have & want)}/4 assets"
            if state != last:
                print(f"  release: {state}")
                last = state
            if rel and want <= have:
                break
            if time.time() > deadline:
                raise Stop("release.yml has not finished; check the Actions tab, then rerun")
            time.sleep(30)
        if self.ok(f"set notes from {notes} and publish v{v}"):
            gh(["-X", "PATCH", f"repos/{REPO}/releases/{rel['id']}"], self.a.gh_user,
               {"body": notes.read_text(encoding="utf-8"), "draft": False, "make_latest": "true",
                "name": f"Unrealizer v{v}"})
            print(f"  published: https://github.com/{REPO}/releases/tag/v{v}")

    def notes(self, v: str) -> Path:
        """Release notes file. Writes a draft on the first run and stops until it is edited."""
        path = Path(self.a.notes) if self.a.notes else ROOT / ".release" / f"v{v}" / "notes.md"
        if path.is_file():
            if NOTES_MARKER in path.read_text(encoding="utf-8"):
                raise Stop(f"edit {path} (delete the EDIT line), then rerun")
            return path
        if self.dry:
            print(f"  would: write draft notes to {path} and stop for you to edit them")
            return path
        user = self.a.gh_user
        prev = gh([f"repos/{REPO}/releases/latest"], user, ok404=True)
        prs = gh([f"repos/{REPO}/releases/generate-notes"], user,
                 {"tag_name": f"v{v}", **({"previous_tag_name": prev["tag_name"]} if prev else {})})["body"]
        lines = [l for l in prs.splitlines() if l.startswith("* ")]
        tail = ""
        if prev:
            old = prev["tag_name"].lstrip("v")
            body = prev["body"] or ""
            i = body.find("### Downloads")
            tail = body[i:].replace(old, v) if i >= 0 else ""
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(
            f"{NOTES_MARKER}\nUnrealizer v{v} ...\n\n### Changes\n\n"
            + "\n".join("- " + re.sub(r" by @\S+ in (\S+)$", r" (\1)", l[2:]) for l in lines)
            + "\n\n" + tail.rstrip() + "\n",
            encoding="utf-8",
        )
        raise Stop(f"draft notes written to {path}: edit them (delete the EDIT line), then rerun")

    def step_changelog(self, v: str) -> None:
        print(f"[4/6] Changelog")
        user = self.a.gh_user
        rel = None if self.dry else self.release(v)
        if not rel or rel["draft"]:
            print(f"  would: add v{v} to CHANGELOG.md once the release is published")
            return
        base = default_branch(REPO, user)
        head = branch_head(REPO, base, user)
        text = get_file(REPO, "CHANGELOG.md", head, user)
        new = changelog_add(text, changelog_entry(rel["tag_name"], rel["published_at"][:10], rel["body"]))
        self.pr_files(REPO, user, f"changelog/v{v}", f"Add v{v} to the changelog",
                      {"CHANGELOG.md": new} if new != text else {}, base_sha=head)

    def step_sites(self, v: str) -> None:
        print(f"[5/6] Mod Hub and profile")
        for repo, files in ((HUB_REPO, ("index.html", "app.js")), (PROFILE_REPO, ("README.md",))):
            user = self.a.site_user
            base = default_branch(repo, user)
            head = branch_head(repo, base, user)
            texts = {f: get_file(repo, f, head, user) for f in files}
            old = next((site_version(t) for t in texts.values() if site_version(t)), None)
            edits = {}
            if old and old != v:
                for f, text in texts.items():
                    new = site_bump(text, old, v)
                    if new != text:
                        edits[f] = new
            self.pr_files(repo, user, f"unrealizer-v{v}", f"Unrealizer v{v}", edits,
                          need_checks=False, base_sha=head)

    def step_done(self, v: str) -> None:
        print("[6/6] Manual follow-ups")
        print("  - Build the walkthrough video and post text, upload the video, then run:")
        print(f"      python3 scripts/release.py video {v} https://youtu.be/<id> <m:ss>")
        print("  - Post on ModDB, Nexus, GameBanana and the forums from RELEASE_POSTS.md")


# --------------------------------------------------------------------------
# CHANGELOG.md: one section per release, taken from its published notes
# --------------------------------------------------------------------------
CHANGELOG_HEAD = (
    "# Changelog\n\n"
    "Every Unrealizer release, newest first, from its release notes. "
    "Downloads are on [Releases](https://github.com/urpackage-org/Unrealizer/releases).\n"
)
_DROP_HEADING = re.compile(r"(?i)^#+\s*(downloads?|links( &| and) mirrors|download mirrors.*|urpackage\W* links)\s*$")


def changelog_entry(tag: str, date: str, body: str) -> str:
    """A CHANGELOG.md section for one release: notes without downloads and link lists."""
    out, dropping = [], False
    for line in (body or "").replace("\r\n", "\n").split("\n"):
        if line.startswith("#"):
            if re.match(r"^#+\s*Unrealizer v" + VER, line):
                continue
            dropping = bool(_DROP_HEADING.match(line))
            if not dropping:
                out.append(line)
            continue
        if dropping or line.startswith("**Full Changelog**") or line.startswith("Every download includes"):
            continue
        out.append(line)
    levels = [len(l) - len(l.lstrip("#")) for l in out if l.startswith("#")]
    if levels:  # the notes' top headings sit one level below the release heading
        shift = 3 - min(levels)
        out = [("#" * shift + l if shift > 0 else l[-shift:]) if l.startswith("#") else l for l in out]
    text = re.sub(r"\n{3,}", "\n\n", "\n".join(out)).strip()
    return f"## {tag} ({date})\n\n{text}\n"


def changelog_add(text: str, entry: str) -> str:
    """Put a release section at the top of CHANGELOG.md, unless it is already there."""
    head = entry.split("\n", 1)[0].split(" (")[0]
    if not text.strip():
        text = CHANGELOG_HEAD
    if any(l.split(" (")[0] == head for l in text.split("\n") if l.startswith("## ")):
        return text
    i = text.find("\n## ")
    if i < 0:
        return text.rstrip("\n") + "\n\n" + entry
    return text[: i + 1] + entry + "\n" + text[i + 1 :]


def cmd_changelog(args) -> int:
    rels, page = [], 1
    while True:
        chunk = gh([f"repos/{REPO}/releases?per_page=100&page={page}"], args.gh_user)
        rels += chunk
        if len(chunk) < 100:
            break
        page += 1
    rels = [r for r in rels if not r["draft"] and r.get("published_at")]
    rels.sort(key=lambda r: r["published_at"], reverse=True)
    text = CHANGELOG_HEAD + "".join("\n" + changelog_entry(r["tag_name"], r["published_at"][:10], r["body"]) for r in rels)
    (ROOT / "CHANGELOG.md").write_text(text, encoding="utf-8")
    print(f"Wrote CHANGELOG.md with {len(rels)} releases")
    return 0


# --------------------------------------------------------------------------
# video: swap the walkthrough link everywhere
# --------------------------------------------------------------------------
def video_edits(text: str, old_id: str, new_id: str, length: str, v: str) -> str:
    """Point walkthrough links at the new video, with its length and version."""
    text = text.replace(f"youtu.be/{old_id}", f"youtu.be/{new_id}")
    out = []
    for line in text.split("\n"):
        if "walkthrough" in line.lower() and "youtu.be/" in line:
            line = re.sub(r"youtu\.be/[\w-]+", f"youtu.be/{new_id}", line)
            line = re.sub(r"(?i)(walkthrough(?: video)? \()\d+:\d\d(\))", lambda m: m.group(1) + length + m.group(2), line)
            line = re.sub(rf"(?i)\bv{VER}( walkthrough)", lambda m: f"v{v}" + m.group(1), line)
        out.append(line)
    return "\n".join(out)


def cmd_video(args) -> int:
    r = Run(args)
    v, new_id, length = args.version, args.url.rstrip("/").split("/")[-1].split("=")[-1], args.length
    if not re.fullmatch(r"\d+:\d\d", length):
        print("length must look like 3:17", file=sys.stderr)
        return 2
    repo_base = default_branch(REPO, args.gh_user)
    repo_head = branch_head(REPO, repo_base, args.gh_user)
    readme = get_file(REPO, "README.md", repo_head, args.gh_user)
    m = re.search(r"YouTube Walkthrough \(\d+:\d\d\)\]\(https://youtu\.be/([\w-]+)\)", readme)
    if not m:
        print("README has no 'YouTube Walkthrough (m:ss)](https://youtu.be/ID)' link", file=sys.stderr)
        return 1
    old_id = m.group(1)
    try:
        print("Unrealizer README")
        new = video_edits(readme, old_id, new_id, length, v)
        r.pr_files(REPO, args.gh_user, f"video-v{v}", f"docs: link the v{v} walkthrough video",
                   {"README.md": new} if new != readme else {}, base_sha=repo_head)
        rel = r.release(v)
        if rel and rel["body"]:
            body = video_edits(rel["body"], old_id, new_id, length, v)
            if body != rel["body"] and r.ok(f"update the video link in the v{v} release notes"):
                gh(["-X", "PATCH", f"repos/{REPO}/releases/{rel['id']}"], args.gh_user, {"body": body})
        for repo, files in () if args.skip_sites else ((HUB_REPO, ("index.html", "README.md")), (PROFILE_REPO, ("README.md",))):
            print(repo)
            base = default_branch(repo, args.site_user)
            head = branch_head(repo, base, args.site_user)
            edits = {}
            for f in files:
                t = get_file(repo, f, head, args.site_user)
                n = video_edits(t, old_id, new_id, length, v)
                if n != t:
                    edits[f] = n
            r.pr_files(repo, args.site_user, f"video-v{v}", f"Link the Unrealizer v{v} video", edits,
                       need_checks=False, base_sha=head)
    except Stop as s:
        print(f"\nStopped: {s}")
        return 3
    return 0


# --------------------------------------------------------------------------
# local helpers
# --------------------------------------------------------------------------
def cmd_check(args) -> int:
    seen: dict[str, list[str]] = {}
    for path in VERSION_FILES:
        seen[path] = find_versions(path, (ROOT / path).read_text(encoding="utf-8"))
        print(f"  {path}: {', '.join(sorted(set(seen[path])))}")
    allv = {x for vs in seen.values() for x in vs}
    if len(allv) != 1:
        print(f"Versions disagree: {sorted(allv)}", file=sys.stderr)
        return 1
    print(f"All version files at {allv.pop()}")
    return 0


def cmd_bump(args) -> int:
    for path in VERSION_FILES:
        p = ROOT / path
        old = p.read_text(encoding="utf-8")
        new = set_version(path, old, args.version)
        print(f"  {'would update' if args.dry_run else 'updated'}: {path}" if new != old else f"  unchanged: {path}")
        if new != old and not args.dry_run:
            p.write_text(new, encoding="utf-8")
    return 0 if args.dry_run else cmd_check(args)


def cmd_tidy_branches(args) -> int:
    user = args.gh_user
    keep = {default_branch(REPO, user)}
    branches: list[tuple[str, str | None]] = []
    page = 1
    while True:
        chunk = gh([f"repos/{REPO}/branches?per_page=100&page={page}"], user)
        branches += [(b["name"], (b.get("commit") or {}).get("sha")) for b in chunk]
        if len(chunk) < 100:
            break
        page += 1
    gone = 0
    for b, tip in branches:
        if b in keep:
            continue
        pr = find_pr(REPO, b, user)
        if not pr or pr["state"] != "closed":
            print(f"  keep: {b} ({'open PR #%d' % pr['number'] if pr else 'no PR'})")
            continue
        pr_head = (pr.get("head") or {}).get("sha")
        ref = gh([f"repos/{REPO}/git/ref/heads/{b}"], user, ok404=True)
        if ref is None:
            continue
        live_tip = (ref.get("object") or {}).get("sha")
        if not pr_head or not live_tip or (tip and tip != pr_head) or live_tip != pr_head:
            shown = live_tip or tip or "?"
            print(f"  keep: {b} (tip {shown[:7]} differs from PR #{pr['number']} head {(pr_head or '?')[:7]})")
            continue
        label = f"delete {b} (PR #{pr['number']} {'merged' if pr.get('merged_at') else 'closed'})"
        if args.yes:
            gh(["-X", "DELETE", f"repos/{REPO}/git/refs/heads/{b}"], user, ok404=True)
            print(f"  deleted: {b}")
            gone += 1
        else:
            print(f"  would: {label}")
    if not args.yes:
        print("Dry run. Add --yes to delete.")
    return 0


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest="cmd", required=True)

    def common(p, writes=True):
        p.add_argument("--gh-user", default=os.environ.get("UNREALIZER_GH_USER"),
                       help="gh account for urpackage-org/Unrealizer (default: active account)")
        p.add_argument("--site-user", default=os.environ.get("UNREALIZER_SITE_USER", "urpackage"),
                       help="gh account for the Mod Hub and profile repos (default: urpackage)")
        if writes:
            p.add_argument("--dry-run", action="store_true", help="show what would happen, change nothing")
            p.add_argument("--yes", action="store_true", help="don't ask before pushes, merges and publishing")
            p.add_argument("--timeout", type=int, default=45, help="minutes to wait for CI or release.yml")

    p = sub.add_parser("run", help="do the whole release, skipping finished steps")
    p.add_argument("version")
    p.add_argument("--notes", help="release notes file (default .release/v<ver>/notes.md)")
    p.add_argument("--skip-sites", action="store_true")
    common(p)
    p = sub.add_parser("status", help="same as run --dry-run")
    p.add_argument("version")
    p.add_argument("--notes")
    p.add_argument("--skip-sites", action="store_true")
    common(p, writes=False)
    p = sub.add_parser("video", help="point every walkthrough link at a new video")
    p.add_argument("version")
    p.add_argument("url")
    p.add_argument("length", help="video length, e.g. 3:17")
    p.add_argument("--skip-sites", action="store_true")
    common(p)
    sub.add_parser("check", help="local version files agree")
    p = sub.add_parser("bump", help="edit the local version files")
    p.add_argument("version")
    p.add_argument("--dry-run", action="store_true")
    p = sub.add_parser("changelog", help="rebuild the local CHANGELOG.md from every published release")
    common(p, writes=False)
    p = sub.add_parser("tidy-branches", help="delete branches whose PR is merged or closed")
    p.add_argument("--yes", action="store_true")
    common(p, writes=False)

    a = ap.parse_args()
    if getattr(a, "version", None) and not SEMVER.match(a.version.lstrip("v")):
        print("version must look like 0.3.6", file=sys.stderr)
        return 2
    if getattr(a, "version", None):
        a.version = a.version.lstrip("v")
    if a.cmd == "status":
        a.dry_run, a.yes, a.timeout = True, False, 0
    try:
        if a.cmd == "check":
            return cmd_check(a)
        if a.cmd == "bump":
            return cmd_bump(a)
        if a.cmd == "video":
            return cmd_video(a)
        if a.cmd == "changelog":
            return cmd_changelog(a)
        if a.cmd == "tidy-branches":
            return cmd_tidy_branches(a)
        r = Run(a)
        v = a.version
        try:
            r.step_bump(v)
            r.step_tag(v)
            r.step_publish(v)
            r.step_changelog(v)
            if not a.skip_sites:
                r.step_sites(v)
            r.step_done(v)
        except Stop as s:
            print(f"\nStopped: {s}\nRerun the same command to carry on.")
            return 3
        return 0
    except RuntimeError as e:
        print(f"Error: {e}", file=sys.stderr)
        return 1
    except KeyboardInterrupt:
        return 130


if __name__ == "__main__":
    sys.exit(main())

"""Luma Arena v2 sync, silent anti-troll voter trust engine, and task-clustered Elo publisher.

Commands:
    python3 sync.py [--local] init-schema
    python3 sync.py [--local] load-clips [CLIPS_JSON]
    python3 sync.py [--local] upload-clips [--jobs 6]
    python3 sync.py [--local] voters                   # audit all voters + trust scores + troll flags
    python3 sync.py [--local] push-weights
    python3 sync.py [--local] push-standings [--draws 200]
    python3 sync.py [--local] feature [N]
    python3 sync.py [--local] invite NAME
    python3 sync.py [--local] revoke TOKEN
"""
from __future__ import annotations

import argparse
import collections
import datetime
import json
import math
import os
import random
import re
import secrets
import statistics
import subprocess
import sys
import tempfile
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

HERE = Path(__file__).resolve().parent
WORKER = HERE
DATA_ROOT = Path(os.environ.get("LUMA_ARENA_DATA", "/mnt/data/arena_v2"))
CLIPS_DIR = DATA_ROOT / "clips"
CLIPS_JSON = DATA_ROOT / "clips.json"
SCHEMA_SQL = HERE / "schema.sql"
DB, BUCKET = "luma-arena", "luma-arena-clips"
WHERE = "--remote"


def default_suite() -> str:
    txt = (WORKER / "wrangler.jsonc").read_text()
    m = re.search(r'"ACTIVE_SUITE"\s*:\s*"([^"]+)"', txt)
    return m.group(1) if m else "v4"


def hidden_models() -> set[str]:
    """The Worker's HIDDEN_MODELS secret, repeated here in the environment."""
    return {s.strip() for s in os.environ.get("HIDDEN_MODELS", "").split(",") if s.strip()}


def suite_root(suite: str) -> Path:
    return DATA_ROOT if suite == "v4" else DATA_ROOT / "suites" / suite


def wrangler(*args: str) -> str:
    r = subprocess.run(["bunx", "wrangler", *args, WHERE], cwd=WORKER, capture_output=True, text=True)
    if r.returncode:
        sys.exit(f"wrangler {' '.join(args[:4])} failed:\n{r.stdout[-2000:]}{r.stderr[-2000:]}")
    return r.stdout


def query(command: str) -> list[dict]:
    out = wrangler("d1", "execute", DB, "--command", command, "--json", "-y")
    return json.loads(out)[-1]["results"]


def execute(statements: list[str]) -> None:
    if not statements:
        return
    with tempfile.NamedTemporaryFile("w", suffix=".sql", delete=False) as f:
        f.write(";\n".join(statements) + ";\n")
        tmp = f.name
    try:
        wrangler("d1", "execute", DB, "--file", tmp, "-y")
    finally:
        os.unlink(tmp)


def q(v) -> str:
    if v is None:
        return "NULL"
    if isinstance(v, bool):
        return "1" if v else "0"
    if isinstance(v, (int, float)):
        return repr(v)
    return "'" + str(v).replace("'", "''") + "'"


# --- Model display names (every model + reasoning effort is tracked as its own entry!) ------------------------------

DISPLAY_NAMES = {
    "claude-fable-5-2": ("Claude Fable 5.2", "Anthropic"),
    "claude-opus-5-6": ("Claude Opus 5.6", "Anthropic"),
    "claude-opus-5-5": ("Claude Opus 5.5", "Anthropic"),
    "claude-sonnet-5-6": ("Claude Sonnet 5.6", "Anthropic"),
    "claude-sonnet-5-5": ("Claude Sonnet 5.5", "Anthropic"),
    "claude-sonnet-4-6": ("Claude Sonnet 4.6", "Anthropic"),
    "claude-haiku-5-5": ("Claude Haiku 5.5", "Anthropic"),
    "claude-haiku-4-5": ("Claude Haiku 4.5", "Anthropic"),
    "gpt-6.3-astra": ("GPT-6.3 Astra", "OpenAI"),
    "gpt-6.2-sol": ("GPT-6.2 Sol", "OpenAI"),
    "gpt-6.2-astra": ("GPT-6.2 Astra", "OpenAI"),
    "gpt-6.1-terra": ("GPT-6.1 Terra", "OpenAI"),
    "gpt-6-luna": ("GPT-6 Luna", "OpenAI"),
    "gemini-4-neon": ("Gemini 4 Neon", "Google"),
}


PROFILE_LABELS = {
    "video": "video plugin",
    "video-raw": "video plugin, no audio tools",
    "native-av": "native audio + video",
    "luma-tools": "Luma tools only",
    "raw": "no audio tools",
}


def parse_author(author: str) -> tuple[str, str, str, str]:
    """Return (display_name, maker, effort, note) from canonical author string."""
    parts = [p.strip() for p in author.split(" \u00b7 ")]
    model_id = parts[0] if parts else ""
    effort = parts[1].lower() if len(parts) > 1 else ""
    profile = parts[2].lower() if len(parts) > 2 else ""
    if model_id in DISPLAY_NAMES:
        name, maker = DISPLAY_NAMES[model_id]
    else:
        name = model_id
        if model_id.startswith("claude-"):
            maker = "Anthropic"
        elif model_id.startswith("gpt-"):
            maker = "OpenAI"
        elif model_id.startswith("gemini-"):
            maker = "Google"
        elif model_id.startswith("luma-"):
            maker = "Luma"
        else:
            maker = ""
    if profile:
        label = PROFILE_LABELS.get(profile, profile)
        name = f"{name} ({label})"
    if maker == "Luma" and not effort:
        effort = "local"
    base_note = f"{effort} reasoning" if effort and effort != "local" else ("local 3D model" if effort == "local" else "")
    if profile:
        label = PROFILE_LABELS.get(profile, profile)
        note = " \u00b7 ".join(x for x in (base_note, label) if x)
    else:
        note = base_note
    return name, maker, effort, note


# --- Silent Anti-Troll Voter Trust Engine ---------------------------------------------------------------------------

def fetch_all_votes() -> list[dict]:
    rows, after = [], 0
    while True:
        page = query(
            "SELECT v.id, v.voter, v.suite, v.task, v.section, v.left_clip, v.right_clip, "
            "v.left_author, v.right_author, v.a, v.b, v.choice, v.kind, v.watch_ms, v.sound_on, v.ip_hash, v.at, "
            "r.kind AS voter_kind, r.country, r.asn "
            f"FROM votes_v2 v JOIN voters_v2 r ON r.id = v.voter "
            f"WHERE v.undone = 0 AND r.active = 1 AND v.id > {after} ORDER BY v.id LIMIT 5000"
        )
        if not page:
            break
        after = page[-1]["id"]
        rows.extend(page)
    return rows


def compute_voter_trust(
    votes: list[dict],
    sentinel_authors: set[str],
    settled_winners: dict[tuple[str, str], str],
    active_suite: str = "v4",
) -> dict[int, dict]:
    """Compute continuous trust weight w in [0, 1] and diagnostic stats per voter."""
    by_voter: dict[int, list[dict]] = collections.defaultdict(list)
    for v in votes:
        by_voter[v["voter"]].append(v)

    trust: dict[int, dict] = {}
    for vid, vs in by_voter.items():
        vkind = vs[0].get("voter_kind", "public")
        n_total = len(vs)
        watch_list = [v["watch_ms"] for v in vs if v["watch_ms"] and v["watch_ms"] > 0]
        med_watch = statistics.median(watch_list) if watch_list else 0.0

        # 1) Speed check (rapid blind clicking)
        if med_watch < 2300:
            s_time = 0.0
        elif med_watch < 4500:
            s_time = 0.25 + 0.75 * ((med_watch - 2300.0) / 2200.0)
        else:
            s_time = 1.0

        # 2) Sentinel accuracy (real show vs hidden broken/dim sentinel)
        sent_hits, sent_n = 0, 0
        for v in vs:
            l_s = v["left_author"] in sentinel_authors
            r_s = v["right_author"] in sentinel_authors
            if l_s ^ r_s:
                sent_n += 1
                good_side = "right" if l_s else "left"
                if v["choice"] == good_side:
                    sent_hits += 1
        if sent_n >= 3 and (sent_hits / sent_n) < 0.60:
            s_sent = 0.0
        elif sent_n >= 2:
            s_sent = max(0.0, min(1.0, ((sent_hits + 1.0) / (sent_n + 1.5) - 0.45) / 0.40))
        elif sent_n == 1:
            s_sent = 0.92 if sent_hits == 1 else 0.55
        else:
            s_sent = 0.85 if vkind == "public" else 0.95

        # 3) Settled check-pair agreement (scoped to active_suite where settled_winners were computed)
        chk_hits, chk_n = 0, 0
        for v in vs:
            if (v.get("suite") or "v4") != active_suite:
                continue
            pair = (v["a"], v["b"])
            if v["kind"] == "check" and pair in settled_winners and v["choice"] in ("left", "right"):
                chk_n += 1
                picked = v["left_author"] if v["choice"] == "left" else v["right_author"]
                if picked == settled_winners[pair]:
                    chk_hits += 1
        s_chk = 1.0 if chk_n < 3 else max(0.0, min(1.0, (chk_hits / chk_n - 0.40) / 0.45))

        # 4) Flipped repeat consistency (keyed by suite so cross-suite same-author comparisons aren't treated as repeats)
        seen_pair: dict[tuple[str, str, int, str, str], str] = {}
        rep_hits, rep_n = 0, 0
        for v in vs:
            if v["choice"] not in ("left", "right") or v["kind"] == "sentinel":
                continue
            key = (v.get("suite") or "v4", v["task"], v["section"], v["a"], v["b"])
            picked_author = v["left_author"] if v["choice"] == "left" else v["right_author"]
            if key in seen_pair:
                rep_n += 1
                if seen_pair[key] == picked_author:
                    rep_hits += 1
            else:
                seen_pair[key] = picked_author
        if rep_n >= 6 and (rep_hits / rep_n) < 0.45:
            s_rep = 0.15
        elif rep_n >= 4:
            s_rep = max(0.25, min(1.0, (rep_hits / rep_n - 0.35) / 0.35))
        elif rep_n == 3 and rep_hits == 0:
            s_rep = 0.6
        else:
            s_rep = 1.0

        # 5) Side-bias & spam-choice detector (impossible under 50/50 side shuffle)
        lr = [v["choice"] for v in vs if v["choice"] in ("left", "right")]
        left_frac = (sum(1 for c in lr if c == "left") / len(lr)) if lr else 0.5
        non_lr_frac = sum(1 for v in vs if v["choice"] in ("tie", "bad")) / max(1, n_total)
        side_skew = abs(left_frac - 0.5) * 2.0  # 0 = balanced, 1 = 100% one side
        s_bias = 1.0
        if len(lr) >= 10 and side_skew > 0.70:  # >85% one side
            s_bias = 0.0
        elif len(lr) >= 14 and side_skew > 0.50:  # >75% one side
            s_bias = 0.25
        if n_total >= 10 and non_lr_frac > 0.78:
            s_bias = min(s_bias, 0.1)

        # Combine multiplicatively so failing ANY hard troll test crushes weight!
        w = s_time * s_sent * s_chk * s_rep * s_bias
        if vkind == "invite" and s_bias > 0 and s_time > 0:
            w = max(w, 0.85)
        w = round(max(0.0, min(1.0, w)), 3)

        if w <= 0.15:
            label = "troll"
        elif n_total < 5 and vkind == "public":
            label = "new"
        elif w < 0.55:
            label = "probation"
        else:
            label = "trusted"

        trust[vid] = {
            "voter": vid,
            "kind": vkind,
            "votes": n_total,
            "trust": w,
            "label": label,
            "med_watch_s": round(med_watch / 1000.0, 1),
            "sent_acc": f"{sent_hits}/{sent_n}" if sent_n else "-",
            "rep_acc": f"{rep_hits}/{rep_n}" if rep_n else "-",
            "side_left_pct": round(100 * left_frac),
            "country": vs[0].get("country", ""),
            "asn": vs[0].get("asn", ""),
            "ip_hash": vs[0].get("ip_hash", ""),
        }
    return trust


def effective_votes(votes: list[dict], trust: dict[int, dict], sentinel_authors: set[str]) -> list[tuple[dict, float]]:
    """Deduplicate per (voter, task, section, a, b), exclude sentinels, apply voter trust + per-IP Sybil cap."""
    latest: dict[tuple[int, str, int, str, str], dict] = {}
    for v in votes:
        if v["kind"] == "sentinel" or v["left_author"] in sentinel_authors or v["right_author"] in sentinel_authors:
            continue
        key = (v["voter"], v["task"], v["section"], v["a"], v["b"])
        latest[key] = v

    # Sybil cap: if N tokens from the same ip_hash vote on the exact same (task, section, a, b),
    # cap their combined weight to 1.0 so incognito tab spamming has zero leverage.
    ip_spot_sum: dict[tuple[str, str, int, str, str], float] = collections.defaultdict(float)
    raw_items = []
    for v in latest.values():
        w = trust.get(v["voter"], {}).get("trust", 0.5)
        if w <= 0.0:
            continue
        ipk = (v.get("ip_hash") or f"v{v['voter']}", v["task"], v["section"], v["a"], v["b"])
        ip_spot_sum[ipk] += w
        raw_items.append((v, w, ipk))

    out = []
    for v, w, ipk in raw_items:
        tot = ip_spot_sum[ipk]
        scale = 1.0 / tot if tot > 1.0 else 1.0
        out.append((v, w * scale))
    return out


# --- Weighted Bradley-Terry Elo Solver ------------------------------------------------------------------------------

def fit_bradley_terry(weighted_votes: list[tuple[dict, float]], models: list[str], l2: float = 0.02, iters: int = 80) -> dict[str, float]:
    """L2-regularized weighted Bradley-Terry MLE via Minorization-Maximization (MM)."""
    idx = {m: i for i, m in enumerate(models)}
    n = len(models)
    if n == 0:
        return {}
    wins = [0.0] * n
    pair_n: dict[tuple[int, int], float] = collections.defaultdict(float)
    for v, w in weighted_votes:
        if v["choice"] == "bad":
            continue
        la, ra = v["left_author"], v["right_author"]
        if la not in idx or ra not in idx:
            continue
        i, j = idx[la], idx[ra]
        if i == j:
            continue
        a, b = (i, j) if i < j else (j, i)
        pair_n[(a, b)] += w
        if v["choice"] == "left":
            wins[i] += w
        elif v["choice"] == "right":
            wins[j] += w
        elif v["choice"] == "tie":
            wins[i] += 0.5 * w
            wins[j] += 0.5 * w

    # Prior: weak virtual half-win against average to keep disconnected/low-vote models finite
    theta = [0.0] * n
    for _ in range(iters):
        p = [math.exp(t) for t in theta]
        new_theta = []
        for i in range(n):
            denom = (l2 * 2.0) / (p[i] + 1.0)  # prior pull toward 0 (dummy 1500 opponent)
            for j in range(n):
                if i == j:
                    continue
                nij = pair_n.get((i, j) if i < j else (j, i), 0.0)
                if nij > 0:
                    denom += nij / (p[i] + p[j])
            num = wins[i] + l2
            new_theta.append(math.log(max(num, 1e-9) / max(denom, 1e-9)))
        mean_t = sum(new_theta) / n
        theta = [t - mean_t for t in new_theta]
    return {m: theta[i] for i, m in enumerate(models)}


def elo_of(theta: float) -> float:
    return 1500.0 + 400.0 * theta / math.log(10.0)


# --- CLI Commands ---------------------------------------------------------------------------------------------------

def cmd_init_schema() -> None:
    wrangler("d1", "execute", DB, "--file", str(SCHEMA_SQL), "-y")
    print("Applied v2 schema cleanly.")


def cmd_load_clips(path: Path, suite: str) -> None:
    clips = json.loads(path.read_text())
    names = [c["clip"][:-4] if c["clip"].endswith(".mp4") else c["clip"] for c in clips]
    stmts = []
    if names:
        stmts.append(f"DELETE FROM clips_v2 WHERE suite = {q(suite)} AND name NOT IN ({', '.join(map(q, names))})")
    for name, c in zip(names, clips):
        author = c["author"]
        parts = [p.strip() for p in author.split(" \u00b7 ")]
        model_id = parts[0] if parts else ""
        effort = parts[1].lower() if len(parts) > 1 else ""
        stmts.append(
            f"DELETE FROM clips_v2 WHERE suite = {q(suite)} AND task = {q(c['task'])} AND section = {q(c['section'])} AND author = {q(author)} AND name != {q(name)}"
        )
        stmts.append(
            "INSERT INTO clips_v2 (name, suite, task, section, section_label, author, model_id, effort, title, venue, seconds, is_sentinel) "
            f"VALUES ({', '.join(map(q, (name, suite, c['task'], c['section'], c.get('section_label', ''), author, model_id.strip(), effort.strip().lower(), c['title'], c['venue'], c['seconds'], 1 if c.get('is_sentinel') else 0)))}) "
            "ON CONFLICT (name) DO UPDATE SET suite=excluded.suite, title=excluded.title, venue=excluded.venue, seconds=excluded.seconds, section_label=excluded.section_label, is_sentinel=excluded.is_sentinel"
        )
    execute(stmts)
    rem = query(f"SELECT count(*) AS n FROM clips_v2 WHERE suite = {q(suite)} AND uploaded = 0")[0]["n"]
    print(f"[{suite}] {len(clips)} clips in D1 clips_v2; {rem} pending upload.")


def cmd_upload_clips(jobs: int, suite: str, clips_dir: Path) -> None:
    todo = [r["name"] for r in query(f"SELECT name FROM clips_v2 WHERE suite = {q(suite)} AND uploaded = 0 ORDER BY name")]
    todo = [n for n in todo if (clips_dir / f"{n}.mp4").exists()]
    if not todo:
        print(f"[{suite}] Nothing to upload.")
        return

    def put(name: str) -> str:
        wrangler(
            "r2", "object", "put", f"{BUCKET}/v2/{name}.mp4",
            "--file", str(clips_dir / f"{name}.mp4"),
            "--content-type", "video/mp4",
            "--cache-control", "public, max-age=31536000, immutable",
        )
        return name

    done, batch = 0, []
    with ThreadPoolExecutor(1 if WHERE == "--local" else jobs) as pool:
        for name in pool.map(put, todo):
            done += 1
            batch.append(name)
            if len(batch) >= 40 or done == len(todo):
                execute([f"UPDATE clips_v2 SET uploaded = 1 WHERE name IN ({', '.join(map(q, batch))})"])
                batch = []
                print(f"[{suite}] {done}/{len(todo)} uploaded", flush=True)


def get_sentinel_authors() -> set[str]:
    return {r["author"] for r in query("SELECT DISTINCT author FROM clips_v2 WHERE is_sentinel = 1")}


def cmd_voters(suite: str) -> None:
    sent = get_sentinel_authors()
    wrows = query("SELECT a, b, winner FROM weights_v2 WHERE winner IS NOT NULL")
    settled = {(r["a"], r["b"]): r["winner"] for r in wrows}
    votes = fetch_all_votes()
    trust = compute_voter_trust(votes, sent, settled, suite)
    print(f"{'ID':>4} {'Kind':6} {'Label':9} {'Trust':>5} {'Votes':>5} {'Watch':>6} {'Sent':>6} {'Rep':>6} {'Left%':>5} {'Ctry':4} {'ASN':>7}")
    print("-" * 76)
    for t in sorted(trust.values(), key=lambda x: (-x["votes"], x["voter"])):
        print(
            f"{t['voter']:>4} {t['kind']:6} {t['label']:9} {t['trust']:5.2f} {t['votes']:>5} "
            f"{t['med_watch_s']:5.1f}s {t['sent_acc']:>6} {t['rep_acc']:>6} {t['side_left_pct']:>4}% {t['country'][:4]:4} {t['asn'][:7]:>7}"
        )


def cmd_push_weights(suite: str, draws: int = 4000) -> None:
    """Active matchmaking weights via Fisher information + posterior uncertainty:
        score(a, b) = (p_ab * (1 - p_ab)) / (N_ab + 2) * (var_a + var_b)
    Guarantees:
      1. Brand-new models (N_ab = 0, huge var) immediately get top priority until Elo stabilizes.
      2. Close rivals (p_ab ~ 0.5 -> p(1-p) = 0.25) get refined over blowouts (p(1-p) -> 0).
      3. Heavily-voted pairs decay as 1/(N_ab + 2) so they never starve under-sampled pairs.
    """
    sent = get_sentinel_authors()
    hidden = hidden_models()
    all_votes = fetch_all_votes()
    trust = compute_voter_trust(all_votes, sent, {}, suite)
    suite_votes = [v for v in all_votes if (v.get("suite") or "v4") == suite and v["left_author"] not in hidden and v["right_author"] not in hidden]
    wvotes = effective_votes(suite_votes, trust, sent)

    spots = collections.defaultdict(set)
    for c in query(f"SELECT task, section, author FROM clips_v2 WHERE suite = {q(suite)} AND uploaded = 1 AND is_sentinel = 0"):
        if c["author"] in hidden:
            continue
        spots[(c["task"], c["section"])].add(c["author"])
    pairings = sorted({(a, b) for authors in spots.values() for a in authors for b in authors if a < b})
    if not pairings:
        sys.exit(f"[{suite}] No uploaded non-sentinel clips to weigh.")

    models = sorted({m for k in pairings for m in k})
    theta = fit_bradley_terry(wvotes, models)

    pts = collections.defaultdict(lambda: [0.0, 0.0])
    model_info = collections.defaultdict(float)
    for v, w in wvotes:
        if v["choice"] == "bad":
            continue
        a, b = v["a"], v["b"]
        p_ab = 1.0 / (1.0 + math.exp(-(theta.get(a, 0.0) - theta.get(b, 0.0))))
        info = w * p_ab * (1.0 - p_ab)
        model_info[a] += info
        model_info[b] += info
        if v["choice"] == "tie":
            pts[(a, b)][0] += 0.5 * w
            pts[(a, b)][1] += 0.5 * w
        else:
            winner = v["left_author"] if v["choice"] == "left" else v["right_author"]
            pts[(a, b)][0 if winner == a else 1] += w

    # Approximate posterior variance per model: 1 / (prior_info + observed_fisher_info)
    model_var = {m: 1.0 / (0.25 + model_info[m]) for m in models}

    raw_scores = {}
    for a, b in pairings:
        n_ab = sum(pts[(a, b)])
        p_ab = 1.0 / (1.0 + math.exp(-(theta.get(a, 0.0) - theta.get(b, 0.0))))
        # Keep small floor on p(1-p) when n_ab is tiny so a new model's early upsets still get explored
        close = max(p_ab * (1.0 - p_ab), 0.08 if n_ab < 4 else 0.01)
        raw_scores[(a, b)] = (close / (n_ab + 2.0)) * (model_var[a] + model_var[b])

    tot = sum(raw_scores.values()) or 1.0
    stmts = ["DELETE FROM weights_v2"]
    for a, b in pairings:
        w_norm = max(raw_scores[(a, b)] / tot, 0.005)
        clear = sum(pts[(a, b)]) >= 8.0 and abs(theta.get(a, 0.0) - theta.get(b, 0.0)) > 1.6
        winner = (a if theta[a] > theta[b] else b) if clear else None
        stmts.append(f"INSERT INTO weights_v2 (a, b, weight, winner) VALUES ({q(a)}, {q(b)}, {round(w_norm, 5)}, {q(winner)})")
    execute(stmts)
    print(f"Weighed {len(pairings)} pairings (Fisher-info active sampling) from {len(wvotes)} trust-weighted votes.")


def cmd_push_standings(suite: str, draws: int = 200) -> None:
    sent = get_sentinel_authors()
    hidden = hidden_models()
    wrows = query("SELECT a, b, winner FROM weights_v2 WHERE winner IS NOT NULL")
    settled = {(r["a"], r["b"]): r["winner"] for r in wrows}
    all_votes = fetch_all_votes()
    trust = compute_voter_trust(all_votes, sent, settled, suite)
    suite_votes = [v for v in all_votes if (v.get("suite") or "v4") == suite]
    vis_votes = [v for v in suite_votes if v["left_author"] not in hidden and v["right_author"] not in hidden]
    wvotes = effective_votes(vis_votes, trust, sent)

    # Update voter trust scores in D1 (earned across all suites)
    trust_stmts = [
        f"UPDATE voters_v2 SET trust_score = {q(t['trust'])}, trust_label = {q(t['label'])} WHERE id = {q(vid)}"
        for vid, t in trust.items()
    ]
    if trust_stmts:
        execute(trust_stmts)

    clip_rows = query(f"SELECT DISTINCT task, author FROM clips_v2 WHERE suite = {q(suite)} AND uploaded = 1 AND is_sentinel = 0")
    model_tasks: dict[str, set[str]] = collections.defaultdict(set)
    all_tasks: set[str] = set()
    for r in clip_rows:
        if r["author"] in hidden:
            continue
        model_tasks[r["author"]].add(r["task"])
        all_tasks.add(r["task"])
    models = sorted(model_tasks.keys())
    if not models:
        sys.exit(f"[{suite}] No uploaded non-sentinel models.")

    theta = fit_bradley_terry(wvotes, models)

    # Task-clustered bootstrap for statistically honest 90% CIs!
    by_task: dict[str, list[tuple[dict, float]]] = collections.defaultdict(list)
    for item in wvotes:
        by_task[item[0]["task"]].append(item)
    active_tasks = sorted(by_task.keys())
    rng = random.Random(42)
    drawn = {m: [] for m in models}
    if active_tasks and draws > 0:
        for _ in range(draws):
            sampled_tasks = rng.choices(active_tasks, k=len(active_tasks))
            sample_votes = [it for tk in sampled_tasks for it in by_task[tk]]
            th = fit_bradley_terry(sample_votes, models, iters=45)
            for m in models:
                drawn[m].append(elo_of(th[m]))

    # Tally raw W/L/Same/Bad on trusted votes (weight >= 0.25)
    rec = {m: {"won": 0, "lost": 0, "same": 0, "bad": 0} for m in models}
    h2h = collections.defaultdict(lambda: [0.0, 0.0, set()])
    for v, w in wvotes:
        if w < 0.25:
            continue
        la, ra, c = v["left_author"], v["right_author"], v["choice"]
        if la not in rec or ra not in rec:
            continue
        a, b = v["a"], v["b"]
        h2h[(a, b)][2].add(v["task"])
        if c == "tie":
            rec[la]["same"] += 1; rec[ra]["same"] += 1
            h2h[(a, b)][0] += 0.5 * w; h2h[(a, b)][1] += 0.5 * w
        elif c == "bad":
            rec[la]["bad"] += 1; rec[ra]["bad"] += 1
        else:
            win_m = la if c == "left" else ra
            los_m = ra if c == "left" else la
            rec[win_m]["won"] += 1; rec[los_m]["lost"] += 1
            h2h[(a, b)][0 if win_m == a else 1] += w

    stmts = [
        f"DELETE FROM standings_v2 WHERE suite = {q(suite)}",
        f"DELETE FROM head_to_head_v2 WHERE suite = {q(suite)}",
        f"DELETE FROM published_v2 WHERE suite = {q(suite)}",
    ]
    ranked = sorted(models, key=lambda m: -theta[m])
    for m in ranked:
        rating = round(elo_of(theta[m]))
        ds = sorted(drawn[m]) or [rating]
        lo = min(round(ds[int(0.05 * (len(ds) - 1))]), rating)
        hi = max(round(ds[math.ceil(0.95 * (len(ds) - 1))]), rating)
        name, maker, effort, note = parse_author(m)
        stmts.append(
            "INSERT INTO standings_v2 (suite, model, name, maker, effort, note, rating, low, high, won, lost, same, bad, tasks) VALUES ("
            + ", ".join(map(q, (suite, m, name, maker, effort, note, rating, lo, hi, rec[m]["won"], rec[m]["lost"], rec[m]["same"], rec[m]["bad"], len(model_tasks[m]))))
            + ")"
        )
        print(f"  {rating:4d} ({lo:4d}-{hi:4d})  {len(model_tasks[m]):2d} tasks  {name} [{effort}]")

    for (a, b), (ap, bp, tks) in sorted(h2h.items()):
        shared_n = len(model_tasks[a] & model_tasks[b])
        stmts.append(
            f"INSERT INTO head_to_head_v2 (suite, a, b, a_points, b_points, tasks_judged, tasks_shared) VALUES ({q(suite)}, {q(a)}, {q(b)}, {round(ap, 2)}, {round(bp, 2)}, {len(tks)}, {shared_n})"
        )

    suite_voters = {v["voter"] for v in suite_votes}
    trusted_raters = sum(1 for vid, t in trust.items() if vid in suite_voters and t["label"] != "troll")
    flagged_raters = sum(1 for vid, t in trust.items() if vid in suite_voters and t["label"] == "troll")
    countable_raw = sum(
        1 for v in vis_votes
        if v["kind"] != "sentinel" and v["left_author"] not in sent and v["right_author"] not in sent
    )
    facts = {
        "suite": suite,
        "updated": datetime.datetime.now(datetime.timezone.utc).isoformat(timespec="seconds"),
        "votes": round(sum(w for _, w in wvotes)),
        "raw_votes": countable_raw,
        "all_suites_votes": len(all_votes),
        "raters": trusted_raters,
        "flagged_raters": flagged_raters,
        "tasks": len(all_tasks),
    }
    for k, v in facts.items():
        stmts.append(f"INSERT INTO published_v2 (suite, key, value) VALUES ({q(suite)}, {q(k)}, {q(str(v))})")
    execute(stmts)
    print(f"[{suite}] Published {len(models)} models from {facts['votes']} verified votes ({facts['raw_votes']} raw, {facts['all_suites_votes']} all-suites) by {trusted_raters} voters ({flagged_raters} trolls filtered).")


def brightness(name: str, clips_dir: Path) -> float:
    r = subprocess.run(
        ["ffmpeg", "-v", "error", "-i", str(clips_dir / f"{name}.mp4"), "-an",
         "-vf", "fps=2,scale=64:36,format=gray", "-f", "rawvideo", "-"],
        capture_output=True,
    )
    return sum(r.stdout) / len(r.stdout) if r.stdout else 0.0


def cmd_feature(suite: str, clips_dir: Path, count: int = 4) -> None:
    spots = collections.defaultdict(list)
    for c in query(f"SELECT name, task, section FROM clips_v2 WHERE suite = {q(suite)} AND uploaded = 1 AND is_sentinel = 0 ORDER BY name"):
        if (clips_dir / f"{c['name']}.mp4").exists():
            spots[(c["task"], c["section"])].append(c["name"])
    cand = [k for k, v in spots.items() if len(v) >= 2]
    rng = random.Random(7)
    tried = rng.sample(cand, min(32, len(cand)))
    scored = []
    for k in tried:
        lit = sorted(((brightness(n, clips_dir), n) for n in spots[k]), reverse=True)[:2]
        scored.append((lit[1][0], k[0], [lit[0][1], lit[1][1]]))
    stmts, seen_tasks = ["DELETE FROM featured_v2"], set()
    for score, task, pair in sorted(scored, reverse=True):
        if task not in seen_tasks and len(seen_tasks) < count:
            seen_tasks.add(task)
            rng.shuffle(pair)
            stmts.append(f"INSERT INTO featured_v2 (position, left_clip, right_clip) VALUES ({len(seen_tasks)}, {q(pair[0])}, {q(pair[1])})")
            print(f"  [{suite}] featured #{len(seen_tasks)}: {task} luma={score:.1f} {pair[0]} vs {pair[1]}")
    execute(stmts)


def cmd_invite(name: str, base: str) -> None:
    token = "inv_" + secrets.token_hex(16)
    now = datetime.datetime.now(datetime.timezone.utc).isoformat(timespec="seconds")
    execute([f"INSERT INTO voters_v2 (token, kind, name, created, last_seen, trust_score, trust_label) VALUES ({q(token)}, 'invite', {q(name)}, {q(now)}, {q(now)}, 0.95, 'trusted')"])
    print(f"{base}/vote?k={token}")


def cmd_revoke(token: str) -> None:
    execute([f"UPDATE voters_v2 SET active = 0, trust_score = 0, trust_label = 'troll' WHERE token = {q(token)}"])
    print("Revoked", token)


# Standard Tier API list pricing (USD per 1M tokens: input, cache_read, cache_write, output).
MODEL_PRICING = {
    "claude-fable-5-2":  (8.00, 0.20, 10.00, 40.00),
    "claude-opus-5-6":   (4.00, 0.20,  5.00, 20.00),
    "claude-opus-5-5":   (4.00, 0.20,  5.00, 20.00),
    "claude-sonnet-5-6": (2.00, 0.10,  2.50, 10.00),
    "claude-sonnet-5-5": (2.00, 0.10,  2.50, 10.00),
    "claude-sonnet-4-6": (3.00, 0.30,  3.75, 15.00),
    "claude-haiku-5-5":  (0.10, 0.01,  0.125, 0.50),
    "claude-haiku-4-5":  (1.00, 0.10,  1.25,  5.00),
    "gpt-6.3-astra":     (8.00, 0.40,  0.00, 40.00),
    "gpt-6.2-astra":     (8.00, 0.40,  0.00, 40.00),
    "gpt-6.2-sol":       (2.00, 0.10,  0.00, 10.00),
    "gpt-6.1-terra":     (1.00, 0.10,  0.00,  5.00),
    "gpt-6-luna":        (0.10, 0.01,  0.00,  0.50),
    "gemini-4-neon":     (3.00, 0.15,  0.00, 15.00),
}


def cmd_load_stats(runs_dir: Path, suite: str) -> None:
    by_author: dict[str, list[dict]] = collections.defaultdict(list)
    for mp in sorted(runs_dir.glob("*/meta.json")):
        meta = json.loads(mp.read_text())
        if meta.get("is_sentinel"):
            continue
        author = meta["author"]
        model_id = author.split(" \u00b7 ")[0].strip()
        log = mp.parent / "agent.log"
        usage, steps = {}, 0
        if log.exists():
            for line in log.read_text(errors="ignore").splitlines():
                if not line.startswith("{"):
                    continue
                try:
                    ev = json.loads(line)
                except Exception:
                    continue
                if ev.get("type") == "stepEnded":
                    steps += 1
                elif ev.get("type") == "messageEnded" and isinstance(ev.get("usage"), dict):
                    usage = ev["usage"]
        inp = int(usage.get("inputTokens", 0) or 0)
        cr = int(usage.get("cacheReadInputTokens", 0) or 0)
        cw = int(usage.get("cacheCreationInputTokens", 0) or 0)
        out = int(usage.get("outputTokens", 0) or 0)
        rates = MODEL_PRICING.get(model_id)
        cost = ((inp * rates[0] + cr * rates[1] + cw * rates[2] + out * rates[3]) / 1_000_000.0) if rates else None
        by_author[author].append({
            "sec": float(meta.get("gen_sec", 0.0) or 0.0),
            "cost": cost, "in": inp, "cr": cr, "cw": cw, "out": out, "steps": steps,
        })

    if not by_author:
        sys.exit(f"No runs found in {runs_dir}")
    stmts = []
    for author, rows in sorted(by_author.items()):
        n = len(rows)
        avg_sec = round(sum(r["sec"] for r in rows) / n, 1)
        costs = [r["cost"] for r in rows if r["cost"] is not None]
        avg_cost = round(sum(costs) / len(costs), 4) if costs else None
        avg_in = round(sum(r["in"] for r in rows) / n)
        avg_cr = round(sum(r["cr"] for r in rows) / n)
        avg_cw = round(sum(r["cw"] for r in rows) / n)
        avg_out = round(sum(r["out"] for r in rows) / n)
        avg_steps = round(sum(r["steps"] for r in rows) / n, 1)
        stmts.append(
            "INSERT INTO model_stats_v2 (suite, model, avg_seconds, avg_cost_usd, avg_input_tokens, avg_cache_read_tokens, avg_cache_write_tokens, avg_output_tokens, avg_steps, runs) "
            f"VALUES ({', '.join(map(q, (suite, author, avg_sec, avg_cost, avg_in, avg_cr, avg_cw, avg_out, avg_steps, n)))}) "
            "ON CONFLICT (suite, model) DO UPDATE SET avg_seconds=excluded.avg_seconds, avg_cost_usd=excluded.avg_cost_usd, "
            "avg_input_tokens=excluded.avg_input_tokens, avg_cache_read_tokens=excluded.avg_cache_read_tokens, "
            "avg_cache_write_tokens=excluded.avg_cache_write_tokens, avg_output_tokens=excluded.avg_output_tokens, "
            "avg_steps=excluded.avg_steps, runs=excluded.runs"
        )
        c_str = f"${avg_cost:.2f}" if avg_cost is not None else "-"
        print(f"  [{suite}] {author:28s}  {n:2d} runs  {avg_sec:6.1f}s  {c_str:>6s}/song  out={avg_out:6d}")
    execute(stmts)
    print(f"[{suite}] Loaded stats for {len(by_author)} models into model_stats_v2.")


def _index_local_runs(suites: set[str]) -> dict[tuple[str, str, str], str]:
    """Map (suite, task, author) -> local luma.db path for preference-pair export."""
    idx: dict[tuple[str, str, str], str] = {}
    for s in suites:
        rdir = suite_root(s) / "runs"
        if not rdir.exists():
            continue
        for mp in rdir.glob("*/meta.json"):
            try:
                meta = json.loads(mp.read_text())
            except Exception:
                continue
            db_path = mp.parent / "config/luma.db"
            if db_path.exists() and meta.get("task") and meta.get("author"):
                idx[(s, meta["task"], meta["author"])] = str(db_path)
    return idx


def cmd_export_prefs(out_path: Path, suite_filter: str | None) -> None:
    """Export all non-undone, non-sentinel votes as a permanent JSONL preference-pair dataset."""
    sent = get_sentinel_authors()
    active_suite = default_suite()
    wrows = query("SELECT a, b, winner FROM weights_v2 WHERE winner IS NOT NULL")
    settled = {(r["a"], r["b"]): r["winner"] for r in wrows}
    all_votes = fetch_all_votes()
    trust = compute_voter_trust(all_votes, sent, settled, active_suite)

    clips_by_name = {
        c["name"]: c
        for c in query("SELECT name, suite, task, section, section_label, title, venue, seconds FROM clips_v2")
    }

    # Compute per-suite effective (deduped + IP-Sybil-capped) weights by vote id
    eff_by_id: dict[int, float] = {}
    suites_present = sorted({(v.get("suite") or "v4") for v in all_votes})
    for s in suites_present:
        sv = [v for v in all_votes if (v.get("suite") or "v4") == s]
        for v, w in effective_votes(sv, trust, sent):
            eff_by_id[v["id"]] = round(w, 4)

    run_dbs = _index_local_runs(set(suites_present))
    out_path.parent.mkdir(parents=True, exist_ok=True)
    exported, kept_eff = 0, 0
    with out_path.open("w") as f:
        for v in all_votes:
            s = v.get("suite") or "v4"
            if suite_filter and suite_filter != "all" and s != suite_filter:
                continue
            if v["kind"] == "sentinel" or v["left_author"] in sent or v["right_author"] in sent:
                continue
            tinfo = trust.get(v["voter"], {})
            tw = float(tinfo.get("trust", 0.5))
            ew = eff_by_id.get(v["id"])
            if ew is not None:
                kept_eff += 1
            lc = clips_by_name.get(v["left_clip"], {})
            cdir = suite_root(s) / "clips"
            l_mp4 = cdir / f"{v['left_clip']}.mp4"
            r_mp4 = cdir / f"{v['right_clip']}.mp4"
            choice = v["choice"]
            if choice == "left":
                win_a, los_a = v["left_author"], v["right_author"]
                win_c, los_c = v["left_clip"], v["right_clip"]
            elif choice == "right":
                win_a, los_a = v["right_author"], v["left_author"]
                win_c, los_c = v["right_clip"], v["left_clip"]
            else:
                win_a = los_a = win_c = los_c = None
            rec = {
                "vote_id": v["id"],
                "suite": s,
                "at": v["at"],
                "task": v["task"],
                "section": v["section"],
                "section_label": lc.get("section_label", ""),
                "title": lc.get("title", ""),
                "venue": lc.get("venue", ""),
                "seconds": lc.get("seconds"),
                "kind": v["kind"],
                "choice": choice,
                "left_author": v["left_author"],
                "right_author": v["right_author"],
                "left_clip": v["left_clip"],
                "right_clip": v["right_clip"],
                "winner_author": win_a,
                "loser_author": los_a,
                "winner_clip": win_c,
                "loser_clip": los_c,
                "left_clip_path": str(l_mp4) if l_mp4.exists() else None,
                "right_clip_path": str(r_mp4) if r_mp4.exists() else None,
                "left_db_path": run_dbs.get((s, v["task"], v["left_author"])),
                "right_db_path": run_dbs.get((s, v["task"], v["right_author"])),
                "watch_ms": v["watch_ms"],
                "sound_on": bool(v["sound_on"]),
                "voter_id": v["voter"],
                "voter_kind": v.get("voter_kind", "public"),
                "trust_weight": tw,
                "trust_label": tinfo.get("label", "new"),
                "effective_weight": ew,
                "in_bt_fit": ew is not None,
            }
            f.write(json.dumps(rec) + "\n")
            exported += 1
    label = suite_filter or "all"
    print(f"Exported {exported} preference pairs ({kept_eff} deduped BT-fit pairs, suite={label}) -> {out_path}")


def main() -> None:
    global WHERE
    ap = argparse.ArgumentParser()
    ap.add_argument("--local", action="store_true")
    ap.add_argument("--suite", default=None, help="Arena suite/generation (default: ACTIVE_SUITE from wrangler.jsonc)")
    sub = ap.add_subparsers(dest="cmd", required=True)
    sub.add_parser("init-schema")
    p_lc = sub.add_parser("load-clips"); p_lc.add_argument("path", nargs="?", default=None)
    p_ls = sub.add_parser("load-stats"); p_ls.add_argument("runs_dir", nargs="?", default=None)
    p_uc = sub.add_parser("upload-clips"); p_uc.add_argument("--jobs", type=int, default=6)
    sub.add_parser("voters")
    sub.add_parser("push-weights")
    p_ps = sub.add_parser("push-standings"); p_ps.add_argument("--draws", type=int, default=200)
    p_ft = sub.add_parser("feature"); p_ft.add_argument("count", nargs="?", type=int, default=4)
    p_ep = sub.add_parser("export-prefs")
    p_ep.add_argument("--out", default=None, help="Output JSONL path (default: /mnt/data/arena_v2/prefs_<suite>.jsonl)")
    p_ep.add_argument("--only-suite", default="all", help="Filter export to one suite or 'all' (default: all)")
    p_iv = sub.add_parser("invite"); p_iv.add_argument("name")
    p_rv = sub.add_parser("revoke"); p_rv.add_argument("token")
    args = ap.parse_args()
    WHERE = "--local" if args.local else "--remote"
    suite = args.suite or default_suite()
    sroot = suite_root(suite)
    base = "http://localhost:8787/arena" if args.local else "https://luma.show/arena"
    {
        "init-schema": cmd_init_schema,
        "load-clips": lambda: cmd_load_clips(Path(args.path) if args.path else sroot / "clips.json", suite),
        "load-stats": lambda: cmd_load_stats(Path(args.runs_dir) if args.runs_dir else sroot / "runs", suite),
        "upload-clips": lambda: cmd_upload_clips(args.jobs, suite, sroot / "clips"),
        "voters": lambda: cmd_voters(suite),
        "push-weights": lambda: cmd_push_weights(suite),
        "push-standings": lambda: cmd_push_standings(suite, args.draws),
        "feature": lambda: cmd_feature(suite, sroot / "clips", args.count),
        "export-prefs": lambda: cmd_export_prefs(
            Path(args.out) if args.out else DATA_ROOT / f"prefs_{args.only_suite}.jsonl",
            args.only_suite,
        ),
        "invite": lambda: cmd_invite(args.name, base),
        "revoke": lambda: cmd_revoke(args.token),
    }[args.cmd]()


if __name__ == "__main__":
    main()

// Luma Arena: server-rendered standings (/arena) and research methodology (/arena/methodology).
// Styling lives in site.css, served at /arena/site.css (versioned link below) so both pages share one cached file.
import css from "./site.css";

const SITE = "https://luma.show/arena";
const ENOUGH_VOTES = 25;
const BASELINE = 1500;

// Short content hash so the stylesheet link changes whenever site.css does.
export const CSS = css;
export const CLIP_VER = "9"; // bump whenever R2 clips are re-rendered to atomically bust edge & browser caches
export const CSS_VERSION = (() => {
  let h = 5381;
  for (let i = 0; i < css.length; i++) h = ((h << 5) + h + css.charCodeAt(i)) >>> 0;
  return h.toString(36);
})();

const esc = s => String(s ?? "").replace(/[&<>"']/g, c => ({
  "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;"
}[c]));
const votesOf = m => (m.won || 0) + (m.lost || 0) + (m.same || 0) + (m.bad || 0);
const plural = (n, one, many = one + "s") => `${n} ${n === 1 ? one : many}`;
const num = n => Number(n || 0).toLocaleString("en-US");

function thin(m, tasks) {
  const why = [];
  const minTasks = Math.min(8, Math.ceil((tasks || 0) / 2));
  if (tasks && m.tasks < minTasks) why.push(`${m.tasks}/${minTasks} tasks`);
  if (votesOf(m) < ENOUGH_VOTES) why.push(plural(votesOf(m), "vote"));
  return why.join(" · ");
}

function facts(board) {
  const f = board.facts || {};
  const updated = f.updated ? new Date(f.updated) : null;
  return {
    votes: Number(f.votes || 0),
    rawVotes: Number(f.raw_votes || 0),
    raters: Number(f.raters || 0),
    flagged: Number(f.flagged_raters || 0),
    tasks: Number(f.tasks || 0),
    day: updated && !isNaN(updated)
      ? updated.toLocaleDateString("en-US", { month: "short", day: "numeric", year: "numeric", timeZone: "UTC" })
      : "",
  };
}

const suiteLabel = id => {
  if (!id) return "";
  return /^v\d+$/i.test(id) ? `Graph ${id.toLowerCase()}` : id;
};

export function publicBoard(board) {
  const f = facts(board);
  return {
    suite: board.suite || board.facts?.suite || "v4",
    voting_suite: board.votingSuite || board.suite || "v5",
    suites: board.suites || [],
    updated: board.facts?.updated || null,
    votes: f.votes,
    raw_votes: f.rawVotes,
    raters: f.raters,
    flagged_raters: f.flagged,
    tasks: f.tasks,
    scale: "1500 is average; +100 Elo is ~64% win rate; 90% CI via task-clustered bootstrap",
    models: board.models.map(m => ({ ...m, votes: votesOf(m), provisional: !!thin(m, f.tasks) })),
    head_to_head: board.pairings,
  };
}

function effortLabel(effort) {
  if (!effort) return "";
  return String(effort).trim().toLowerCase();
}
function effortWord(effort) {
  const label = effortLabel(effort);
  if (!label) return "";
  const key = label.replace(/[^a-z]/g, "");
  return `<span class="effort" data-effort="${esc(key)}" title="Reasoning effort">${esc(label)}</span>`;
}
const songTitle = t => String(t || "");

// --- Shell ------------------------------------------------------------------------------------------------------------

const FONTS = "https://fonts.googleapis.com/css2?family=Inter:wght@400;500;600&family=JetBrains+Mono:wght@400;500&family=Newsreader:ital,opsz,wght@0,6..72,400..500;1,6..72,400&display=swap";

function bar(here) {
  const links = [
    ["/arena#standings", "Standings", "#standings", "wide"],
    ["/arena/methodology", "Methodology", "/methodology"],
    ["/arena/vote", "Vote", "/vote"],
  ].map(([href, label, key, cls]) =>
    `<a href="${href}"${cls ? ` class="${cls}"` : ""}${key === here ? ' aria-current="page"' : ""}>${label}</a>`
  ).join("");
  return `<header class="bar">
    <a class="wordmark" href="/arena">Luma <span>Arena</span></a>
    <nav aria-label="Arena">${links}</nav>
  </header>`;
}

function page({ title, description, path, body, script = "", index = true, cls = "", sky = false, ogImage = "/og.png" }) {
  return `<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover">
<meta name="theme-color" content="#0e0e0e">
<meta name="referrer" content="no-referrer">
<title>${esc(title)}</title>
<meta name="description" content="${esc(description)}">
${index ? `<link rel="canonical" href="${SITE}${path}">` : `<meta name="robots" content="noindex">`}
<meta property="og:type" content="website">
<meta property="og:site_name" content="Luma Arena">
<meta property="og:title" content="${esc(title)}">
<meta property="og:description" content="${esc(description)}">
<meta property="og:image" content="${SITE}${ogImage}">
<meta property="og:image:width" content="1200">
<meta property="og:image:height" content="630">
<meta name="twitter:card" content="summary_large_image">
<link rel="icon" type="image/png" href="/arena/icon.png">
<link rel="apple-touch-icon" href="/arena/icon.png">
<link rel="preconnect" href="https://fonts.googleapis.com">
<link rel="preconnect" href="https://fonts.gstatic.com" crossorigin>
<link rel="stylesheet" href="${FONTS}">
${sky ? `<link rel="preload" as="image" href="/arena/dusk.png">\n` : ""}<link rel="stylesheet" href="/arena/site.css?v=${CSS_VERSION}">
</head>
<body${cls ? ` class="${cls}"` : ""}>
<a class="skip" href="#top">Skip to content</a>
${body}
${script}
</body>
</html>`;
}

function footer() {
  return `<footer class="foot">
    <a class="wordmark" href="https://luma.show">Luma</a>
    <nav aria-label="Footer">
      <a href="https://github.com/lumashow/luma">GitHub</a>
      <a href="/arena/methodology">Methodology</a>
      <a href="/arena/standings.json">Standings JSON</a>
      <a href="/arena/vote">Vote</a>
    </nav>
    <span>Only short clips are published, never full songs.</span>
  </footer>`;
}

// --- Standings --------------------------------------------------------------------------------------------------------

const modelId = m => String(m.model || "").split(" · ")[0];

// One Elo scale for the whole table: 1200 to 1800, widened in steps of 100 if an interval runs past it.
function scale(models) {
  const lows = models.map(m => Number(m.low ?? m.rating)), highs = models.map(m => Number(m.high ?? m.rating));
  const lo = Math.min(1200, Math.floor((Math.min(...lows, BASELINE) - 10) / 100) * 100);
  const hi = Math.max(1800, Math.ceil((Math.max(...highs, BASELINE) + 10) / 100) * 100);
  const at = x => ((x - lo) / (hi - lo)).toFixed(4);
  return { lo, hi, at };
}

function pairingsOf(board, model) {
  const nameCounts = new Map();
  for (const m of board.models) {
    const n = m.name || m.model;
    nameCounts.set(n, (nameCounts.get(n) || 0) + 1);
  }
  const names = new Map(board.models.map(m => {
    const n = m.name || m.model;
    const label = (nameCounts.get(n) || 0) > 1 && m.effort ? `${n} · ${effortLabel(m.effort)}` : n;
    return [m.model, label];
  }));
  return board.pairings
    .filter(p => p.a === model || p.b === model)
    .map(p => {
      const mine = p.a === model ? p.a_points : p.b_points;
      const theirs = p.a === model ? p.b_points : p.a_points;
      const total = Number(mine || 0) + Number(theirs || 0);
      return {
        other: names.get(p.a === model ? p.b : p.a) || (p.a === model ? p.b : p.a),
        mine: Number(mine || 0), theirs: Number(theirs || 0), share: total ? Number(mine || 0) / total : 0.5,
        judged: p.tasks_judged, shared: p.tasks_shared,
      };
    })
    .sort((x, y) => y.share - x.share);
}

const pts = n => (Math.round(n * 10) / 10).toLocaleString("en-US");
function fmtCost(usd) {
  if (usd === null || usd === undefined || !Number.isFinite(Number(usd))) return "";
  const v = Number(usd);
  if (v === 0) return "$0";
  return "$" + v.toFixed(2);
}
function fmtDur(sec) {
  if (sec === null || sec === undefined || !Number.isFinite(Number(sec)) || Number(sec) <= 0) return "";
  const s = Math.round(Number(sec));
  if (s < 60) return `${s}s`;
  const m = Math.floor(s / 60), r = s % 60;
  return r ? `${m}m ${r}s` : `${m}m`;
}
function fmtTok(n) {
  const v = Number(n || 0);
  if (!v) return "0";
  if (v >= 1_000_000) return `${(v / 1_000_000).toFixed(2)}M`;
  if (v >= 1_000) return `${(v / 1_000).toFixed(1)}k`;
  return String(v);
}

function detail(board, m, f) {
  const versus = pairingsOf(board, m.model);
  const h2h = versus.length
    ? `<table class="tbl">
        <thead><tr><th scope="col">Against</th><th scope="col">Share of points</th><th scope="col" class="n">Points</th><th scope="col" class="n">Tasks</th></tr></thead>
        <tbody>${versus.map(v => `<tr>
          <th scope="row">${esc(v.other)}</th>
          <td><span class="share"><span class="meter" style="--s:${v.share.toFixed(3)}"><i></i></span><span class="pct">${Math.round(v.share * 100)}%</span></span></td>
          <td class="n">${pts(v.mine)}–${pts(v.theirs)}</td>
          <td class="n">${num(v.judged)}<span class="dim"> of ${num(v.shared)}</span></td>
        </tr>`).join("")}</tbody>
      </table>`
    : `<p class="note">No head-to-head counts have been published for this model yet.</p>`;
  const cost = fmtCost(m.avg_cost_usd), dur = fmtDur(m.avg_seconds);
  const tokBits = [];
  if (m.avg_input_tokens || m.avg_cache_read_tokens) {
    tokBits.push(`${fmtTok(m.avg_input_tokens)} in`);
    if (m.avg_cache_read_tokens) tokBits.push(`${fmtTok(m.avg_cache_read_tokens)} cached`);
    if (m.avg_output_tokens) tokBits.push(`${fmtTok(m.avg_output_tokens)} out`);
  }
  return `<div class="lb-detail">
    <dl class="tally">
      <div><dt>Won</dt><dd>${num(m.won)}</dd></div>
      <div><dt>Lost</dt><dd>${num(m.lost)}</dd></div>
      <div><dt>Tie</dt><dd>${num(m.same)}</dd></div>
      <div><dt>Both weak</dt><dd>${num(m.bad)}</dd></div>
      <div><dt>Tasks</dt><dd>${num(m.tasks)}${f.tasks ? `<span class="dim"> of ${num(f.tasks)}</span>` : ""}</dd></div>
      ${cost ? `<div><dt>Est. cost / song</dt><dd>${esc(cost)}</dd></div>` : ""}
      ${dur ? `<div><dt>Avg time / song</dt><dd>${esc(dur)}</dd></div>` : ""}
    </dl>
    <p class="entrant">Model id <code>${esc(modelId(m))}</code>${m.effort ? ` · ${esc(effortLabel(m.effort))} reasoning effort` : ""}${tokBits.length ? ` · avg ${esc(tokBits.join(" / "))} tokens` : ""}</p>
    ${h2h}
  </div>`;
}

function matrix(board) {
  const ms = board.models;
  if (!board.pairings.length) return `<p class="note">No head-to-head counts have been published yet.</p>`;
  const cell = new Map();
  for (const p of board.pairings) {
    const t = Number(p.a_points || 0) + Number(p.b_points || 0);
    if (!t) continue;
    cell.set(p.a + "|" + p.b, Number(p.a_points) / t);
    cell.set(p.b + "|" + p.a, Number(p.b_points) / t);
  }
  return `<div class="scroll"><table class="tbl matrix">
    <thead><tr><th scope="col"><span class="sr">Row against column</span></th>${ms.map((m, i) => `<th scope="col" title="${esc(m.name)}">${i + 1}</th>`).join("")}</tr></thead>
    <tbody>${ms.map((r, i) => `<tr><th scope="row"><span class="dim">${i + 1}</span>&ensp;${esc(r.name)}</th>${ms.map(c => {
      if (c.model === r.model) return `<td class="self"></td>`;
      const s = cell.get(r.model + "|" + c.model);
      return s === undefined ? `<td class="none">–</td>` : `<td style="--s:${s.toFixed(3)}">${Math.round(s * 100)}</td>`;
    }).join("")}</tr>`).join("")}</tbody>
  </table></div>
  <p class="note">Each cell is the row model's share of trust-weighted points against the column model, in percent.</p>`;
}

function standings(board, opts = {}) {
  const f = facts(board);
  const ms = board.models;
  const colLabel = opts.colLabel || "Model";
  const hideEffort = !!opts.hideEffort;
  const lbClass = opts.evalMode ? "lb lb-eval" : "lb";
  if (!ms.length) {
    return `<div class="empty">No standings have been published yet. <a class="quiet" href="${esc(opts.voteUrl || "/arena/vote")}">Cast the first votes</a>.</div>`;
  }
  const { lo, hi, at } = scale(ms);
  const ticks = [];
  for (let x = lo; x <= hi; x += 100) ticks.push(`<span class="${x === lo || x === hi || x === BASELINE ? "" : "minor"}" style="--x:${at(x)}">${x}</span>`);
  const rows = ms.map((m, i) => {
    const why = thin(m, f.tasks);
    const effort = hideEffort ? "" : effortWord(m.effort);
    const cost = fmtCost(m.avg_cost_usd), dur = fmtDur(m.avg_seconds);
    const subTag = m.subtitle || m.maker || "";
    const metaBits = [subTag, cost ? `${cost}/song` : "", dur].filter(Boolean).join(" · ");
    return `<li class="lb-row${i === 0 ? " top" : ""}">
      <details>
        <summary aria-label="${esc(`${i + 1}. ${m.name}, Elo ${m.rating}, 90% interval ${m.low} to ${m.high}. Show record`)}">
          <span class="lb-rank">${i + 1}</span>
          <span class="lb-model">
            <span class="lb-name">${esc(m.name)}${effort ? ` ${effort}` : ""}</span>
            <span class="lb-meta">${esc(metaBits)}${why ? `<span class="prov"> · provisional, ${esc(why)}</span>` : ""}</span>
          </span>
          <span class="plot" aria-hidden="true" style="--b:${at(BASELINE)};--lo:${at(m.low)};--hi:${at(m.high)};--v:${at(m.rating)}"><span class="ci"></span><span class="pt"></span></span>
          <span class="lb-elo">${m.rating}</span>
          <span class="lb-ci">${m.low}–${m.high}</span>
        </summary>
        ${detail(board, m, f)}
      </details>
    </li>`;
  }).join("");

  return `<div class="${lbClass}">
    <div class="lb-head" aria-hidden="true">
      <span>#</span><span>${esc(colLabel)}</span>
      <span class="axis">${ticks.join("")}</span>
      <span class="n">Elo</span><span class="n">90% interval</span>
    </div>
    <ol class="lb-list">${rows}</ol>
  </div>
  <details class="full">
    <summary><span>Full breakdown and head-to-head</span></summary>
    <h3>Breakdown</h3>
    <div class="scroll"><table class="tbl">
      <thead><tr><th scope="col">${esc(colLabel)}</th><th scope="col" class="n">Elo</th><th scope="col" class="n">90% interval</th><th scope="col" class="n">Cost/song</th><th scope="col" class="n">Time/song</th><th scope="col" class="n">Won</th><th scope="col" class="n">Lost</th><th scope="col" class="n">Tie</th><th scope="col" class="n">Both weak</th><th scope="col" class="n">Votes</th><th scope="col" class="n">Tasks</th></tr></thead>
      <tbody>${ms.map(m => `<tr>
        <th scope="row">${esc(m.name)}${hideEffort ? "" : ` <span class="dim">${esc(effortLabel(m.effort))}</span>`}</th>
        <td class="n">${m.rating}</td><td class="n dim">${m.low}–${m.high}</td>
        <td class="n">${esc(fmtCost(m.avg_cost_usd) || "–")}</td><td class="n dim">${esc(fmtDur(m.avg_seconds) || "–")}</td>
        <td class="n">${num(m.won)}</td><td class="n">${num(m.lost)}</td><td class="n">${num(m.same)}</td><td class="n">${num(m.bad)}</td>
        <td class="n">${num(votesOf(m))}</td><td class="n">${num(m.tasks)}</td>
      </tr>`).join("")}</tbody>
    </table></div>
    <p class="note">Counts include only votes from voters with a trust weight of at least 0.25. A model is provisional while it has fewer than ${ENOUGH_VOTES} such votes or has been judged on under half the tasks. Cost per song is estimated from each run's logged input, cached, and output tokens (including reasoning tokens) at published standard API list rates.</p>
    <h3>Head to head</h3>
    ${matrix(board)}
  </details>`;
}

// --- /arena -----------------------------------------------------------------------------------------------------------

function stageWindow(board) {
  const pairs = (board.featured || []).filter(p => p.left && p.right);
  if (!pairs.length) {
    return `<div class="window window-empty">
      <p>The featured pair will play here once its clips are uploaded.</p>
      <a class="go" href="/arena/vote">Start voting</a>
    </div>`;
  }
  const p = pairs[0];
  const data = JSON.stringify(pairs.map(x => ({ l: x.left, r: x.right, t: songTitle(x.title), v: x.venue || "" }))).replace(/</g, "\\u003c");
  return `<figure class="window" aria-label="Two blind shows of the same bars, played in sync">
    <div class="pair">
      <div class="show show-a"><video id="fa" autoplay muted loop playsinline preload="auto" src="/arena/clip/${esc(p.left)}.mp4?v=${CLIP_VER}"></video><b>A</b></div>
      <div class="show show-b"><video id="fb" autoplay muted loop playsinline preload="auto" src="/arena/clip/${esc(p.right)}.mp4?v=${CLIP_VER}"></video><b>B</b></div>
    </div>
    <figcaption class="caption">
      <span class="song" id="fsong"><span>${esc(songTitle(p.title))}</span>${p.venue ? ` · ${esc(p.venue)}` : ""}</span>
      <span class="ctl">
        <button type="button" id="fsound" aria-pressed="false">Sound off</button>
        <button type="button" id="fplay">Pause</button>
        ${pairs.length > 1 ? `<button type="button" id="fnext">Next pair</button>` : ""}
      </span>
    </figcaption>
    <script type="application/json" id="fpairs">${data}</script>
  </figure>`;
}

const HOME_SCRIPT = `<script>
(() => {
  const a = document.getElementById("fa"), b = document.getElementById("fb");
  if (a && b) {
    const pairs = JSON.parse(document.getElementById("fpairs").textContent);
    const snd = document.getElementById("fsound"), ply = document.getElementById("fplay"), nxt = document.getElementById("fnext");
    let i = 0, visible = true, paused = matchMedia("(prefers-reduced-motion: reduce)").matches, gen = 0, synced = false;
    const ensurePlaying = () => {
      if (paused || !visible) return;
      if (a.readyState >= 2 && a.paused) a.play().catch(() => {});
      if (b.readyState >= 2 && b.paused) b.play().catch(() => {});
    };
    const syncAndPlay = () => {
      if (paused || !visible) return;
      if (!synced && a.readyState >= 3 && b.readyState >= 3) {
        synced = true;
        try { b.currentTime = a.currentTime; } catch {}
        b.playbackRate = 1;
      }
      ensurePlaying();
    };
    const startPair = () => {
      const g = ++gen;
      synced = false;
      if (paused) { a.pause(); b.pause(); return; }
      syncAndPlay();
      setTimeout(() => { if (g === gen && !paused && visible) ensurePlaying(); }, 600);
      setTimeout(() => { if (g === gen && !paused && visible) ensurePlaying(); }, 1800);
    };
    const label = () => { ply.textContent = paused ? "Play" : "Pause"; };
    for (const ev of ["loadeddata", "canplay", "canplaythrough"]) {
      a.addEventListener(ev, syncAndPlay);
      b.addEventListener(ev, syncAndPlay);
    }
    a.addEventListener("timeupdate", () => {
      if (paused || !visible || b.seeking || b.readyState < 2) return;
      if (b.paused && b.readyState >= 3) b.play().catch(() => {});
      const drift = a.currentTime - b.currentTime;
      const ad = Math.abs(drift);
      if (ad > 0.65) { b.playbackRate = 1; try { b.currentTime = a.currentTime; } catch {} }
      else if (ad > 0.06) { b.playbackRate = drift > 0 ? 1.04 : 0.96; }
      else if (b.playbackRate !== 1) { b.playbackRate = 1; }
    });
    // Periodic keep-alive so transient buffering on one video can never leave either frozen.
    setInterval(() => { if (!paused && visible && (a.paused || b.paused)) ensurePlaying(); }, 1000);
    snd.onclick = () => {
      a.muted = !a.muted;
      snd.setAttribute("aria-pressed", a.muted ? "false" : "true");
      snd.textContent = a.muted ? "Sound off" : "Sound on";
      if (!a.muted) { paused = false; label(); ensurePlaying(); }
    };
    ply.onclick = () => { paused = !paused; label(); if (paused) { a.pause(); b.pause(); } else startPair(); };
    if (nxt) nxt.onclick = () => {
      i = (i + 1) % pairs.length;
      const p = pairs[i], song = document.getElementById("fsong");
      a.src = "/arena/clip/" + p.l + ".mp4?v=${CLIP_VER}"; b.src = "/arena/clip/" + p.r + ".mp4?v=${CLIP_VER}";
      a.load(); b.load();
      song.textContent = "";
      const t = document.createElement("span"); t.textContent = p.t; song.append(t);
      if (p.v) song.append(" · " + p.v);
      startPair();
    };
    label();
    startPair();
    if ("IntersectionObserver" in window) {
      new IntersectionObserver(es => es.forEach(e => {
        visible = e.isIntersecting;
        if (visible) { if (!paused) ensurePlaying(); } else { a.pause(); b.pause(); }
      }), { threshold: 0.1 }).observe(a);
    }
  }
  const list = document.querySelector(".suite-panel:not([hidden]) .lb-list, .lb-list");
  if (list && "IntersectionObserver" in window && !matchMedia("(prefers-reduced-motion: reduce)").matches) {
    list.classList.add("armed");
    const io = new IntersectionObserver(es => {
      if (es.some(e => e.isIntersecting)) { list.classList.add("lit"); list.classList.remove("armed"); io.disconnect(); }
    }, { threshold: 0.2 });
    io.observe(list);
  }
  const tabs = [...document.querySelectorAll(".suite-tab")];
  const panels = [...document.querySelectorAll(".suite-panel")];
  if (tabs.length && panels.length) {
    const note = document.querySelector(".suite-note");
    const showSuite = id => {
      tabs.forEach(t => {
        const on = t.dataset.suite === id;
        if (on) t.setAttribute("aria-current", "true");
        else t.removeAttribute("aria-current");
      });
      panels.forEach(p => {
        const on = p.dataset.suitePanel === id;
        p.hidden = !on;
        if (on) {
          const l = p.querySelector(".lb-list");
          if (l) { l.classList.remove("armed"); l.classList.add("lit"); }
        }
      });
      if (note) note.hidden = note.dataset.forSuite !== id;
    };
    tabs.forEach(t => t.addEventListener("click", e => {
      if (e.metaKey || e.ctrlKey || e.shiftKey || e.altKey || e.button !== 0) return;
      e.preventDefault();
      const id = t.dataset.suite;
      showSuite(id);
      try {
        const url = t.dataset.default === "1" ? "/arena" : "/arena?suite=" + encodeURIComponent(id);
        history.replaceState(null, "", url);
      } catch {}
    }));
  }
})();
</script>`;

function suiteBar(board) {
  const suites = board.suites || [];
  if (suites.length < 2) return "";
  const cur = board.suite;
  const voting = suites.find(s => s.voting);
  const defaultId = (voting && voting.votes >= (board.minSuiteVotes || 15)) ? voting.id : cur;
  const links = suites.map(s => {
    const label = suiteLabel(s.id);
    const active = s.id === cur;
    return `<a class="suite-tab" data-suite="${esc(s.id)}"${s.id === defaultId ? ' data-default="1"' : ""}${active ? ' aria-current="true"' : ""} href="/arena?suite=${encodeURIComponent(s.id)}">${esc(label)}</a>`;
  }).join(`<span class="suite-sep" aria-hidden="true">/</span>`);
  const fallbackNote = (voting && cur !== voting.id && voting.votes < (board.minSuiteVotes || 15))
    ? `<p class="suite-note" data-for-suite="${esc(cur)}">Voting is now live on ${esc(suiteLabel(voting.id))}. Showing ${esc(suiteLabel(cur))} standings until ${esc(suiteLabel(voting.id))} is ready.</p>`
    : "";
  return `<div class="suite-bar"><nav class="suite-nav" aria-label="Arena generation">${links}</nav>${fallbackNote}</div>`;
}

function suitePanels(board) {
  const suites = board.suites || [];
  if (suites.length < 2 || !board.bySuite || !suites.some(s => s.id === board.suite)) {
    return standings(board, board.suite === "v6" ? { voteUrl: "/arena/vote?suite=v6" } : {});
  }
  return suites.map(s => {
    const sub = board.bySuite[s.id];
    if (!sub) return "";
    const hidden = s.id !== board.suite ? " hidden" : "";
    return `<div class="suite-panel" data-suite-panel="${esc(s.id)}"${hidden}>${standings(sub)}</div>`;
  }).join("");
}

export function home(env, board, notFound = false) {
  const f = facts(board);
  const voting = (board.suites || []).find(s => s.voting);
  const onFallback = voting && board.suite && board.suite !== voting.id;
  const line = onFallback
    ? `Showing ${esc(suiteLabel(board.suite))} · voting now on ${esc(suiteLabel(voting.id))}`
    : (f.day ? `Updated ${esc(f.day)}` : "");
  const body = `<main class="hero" id="top">
    <div class="sky" aria-hidden="true"></div>
    ${bar("")}
    <div class="pitch">
      <h1>${notFound ? "Nothing is lit at that address." : "Can AI run the lights?"}</h1>
      <p>${notFound
        ? "The page you asked for is not part of the arena. The standings are below, and the vote is one click away."
        : "AI models light the same bars of a song on the same stage. You watch two at once, without names, and pick the show you would rather see live."}</p>
      <div class="actions">
        <a class="go" href="${board.suite === "v6" && board.votingSuite !== "v6" ? "/arena/vote?suite=v6" : "/arena/vote"}">Start voting</a>
        <a class="quiet" href="/arena/methodology">Methodology</a>
      </div>
      ${line ? `<p class="fineprint">${line}</p>` : ""}
    </div>
    ${stageWindow(board)}
  </main>

  <section class="section" id="standings" aria-labelledby="standings-h">
    <div class="inner">
      <div class="section-head">
        <h2 id="standings-h">Standings</h2>
        <p>Elo on one shared scale, where 1500 is the field average. The bar is each model's 90% interval; open a row for its record.</p>
      </div>
      ${suiteBar(board)}
      ${suitePanels(board)}
    </div>
  </section>

  <section class="closing" aria-label="How the ranking works">
    <p>Every vote is one blind comparison of two models on the same bars, weighted by how reliably its voter has judged hidden test pairs. A Bradley–Terry fit turns those votes into Elo, and the intervals come from resampling whole songs; the <a href="/arena/methodology">methodology</a> has the equations, and <a href="/arena/standings.json">standings.json</a> has the numbers.</p>
  </section>
  ${footer()}`;
  return page({
    title: notFound ? "Not found · Luma Arena" : "Luma Arena · Can AI run the lights?",
    description: "AI models light the same bars of a song on the same stage. Voters watch two at once without names and pick the better show; the votes become Elo standings.",
    path: "",
    index: !notFound,
    body,
    script: HOME_SCRIPT,
    sky: true,
  });
}

// --- /arena/methodology -----------------------------------------------------------------------------------------------

const pct = x => `${Math.round(Number(x) * 100)}%`;
const mi = s => `<mi>${s}</mi>`;
// Each letter of a variable subscript is its own italic identifier (ab is a and b, not a word).
const ids = s => [...s].length > 1 && /^[a-z]+$/i.test(s) && s !== "CI" ? `<mrow>${[...s].map(c => `<mi>${c}</mi>`).join("")}</mrow>` : `<mi>${s}</mi>`;
const sub = (b, s) => `<msub>${b === "CI" ? "<mtext>CI</mtext>" : `<mi>${b}</mi>`}${ids(s)}</msub>`;
const subt = (b, s) => `<msub><mi>${b}</mi><mtext>${s}</mtext></msub>`;

function equation(n, label, maths) {
  return `<figure class="eq" id="eq${n}" aria-label="Equation ${n}: ${esc(label)}">
    <div class="eq-body">${maths.map(m => `<math display="block">${m}</math>`).join("")}</div>
    <span class="eq-n">(${n})</span>
  </figure>`;
}

const WT = `<msub><mover accent="true"><mi>w</mi><mo>~</mo></mover><mi>v</mi></msub>`;

const EQ1 = [
  `<mrow>${sub("W", "ab")}<mo>∝</mo><mfrac><mrow>${sub("p", "ab")}<mo stretchy="false">(</mo><mn>1</mn><mo>−</mo>${sub("p", "ab")}<mo stretchy="false">)</mo></mrow><mrow>${sub("N", "ab")}<mo>+</mo><mn>2</mn></mrow></mfrac><mo>·</mo><mo stretchy="false">(</mo><msubsup><mi>σ</mi><mi>a</mi><mn>2</mn></msubsup><mo>+</mo><msubsup><mi>σ</mi><mi>b</mi><mn>2</mn></msubsup><mo stretchy="false">)</mo></mrow>`,
  `<mrow><msubsup><mi>σ</mi><mi>a</mi><mn>2</mn></msubsup><mo>=</mo><mfrac><mn>1</mn><mrow><mn>0.25</mn><mo>+</mo><munder><mo>∑</mo><mi>v</mi></munder>${sub("w", "v")}<mspace width="0.15em"/>${sub("p", "v")}<mo stretchy="false">(</mo><mn>1</mn><mo>−</mo>${sub("p", "v")}<mo stretchy="false">)</mo></mrow></mfrac></mrow>`,
];

const EQ2 = [
  `<mrow>${sub("w", "u")}<mo>=</mo>${subt("s", "time")}<mo>·</mo>${subt("s", "sentinel")}<mo>·</mo>${subt("s", "check")}<mo>·</mo>${subt("s", "repeat")}<mo>·</mo>${subt("s", "bias")}</mrow>`,
  `<mrow>${WT}<mo>=</mo><mfrac>${sub("w", "u")}<mrow><mi>max</mi><mo stretchy="false">(</mo><mn>1</mn><mo>,</mo><mspace width="0.2em"/><munder><mo>∑</mo><mrow><mi>v</mi><mo>′</mo><mo>∼</mo><mi>v</mi></mrow></munder>${sub("w", "u′")}<mo stretchy="false">)</mo></mrow></mfrac></mrow>`,
];

const EQ3 = [
  `<mrow><mi>P</mi><mo stretchy="false">(</mo><mi>a</mi><mo>≻</mo><mi>b</mi><mo stretchy="false">)</mo><mo>=</mo><mfrac><msup><mi>e</mi>${sub("θ", "a")}</msup><mrow><msup><mi>e</mi>${sub("θ", "a")}</msup><mo>+</mo><msup><mi>e</mi>${sub("θ", "b")}</msup></mrow></mfrac><mo>=</mo><mfrac><mn>1</mn><mrow><mn>1</mn><mo>+</mo><msup><mn>10</mn><mrow><mo stretchy="false">(</mo>${sub("R", "b")}<mo>−</mo>${sub("R", "a")}<mo stretchy="false">)</mo><mo>/</mo><mn>400</mn></mrow></msup></mrow></mfrac></mrow>`,
  `<mrow>${sub("R", "a")}<mo>=</mo><mn>1500</mn><mo>+</mo><mfrac><mrow><mn>400</mn><mspace width="0.15em"/>${sub("θ", "a")}</mrow><mrow><mi>ln</mi><mspace width="0.15em"/><mn>10</mn></mrow></mfrac></mrow>`,
  `<mrow>${sub("CI", "a")}<mo>=</mo><mo>[</mo><mspace width="0.1em"/>${subt("Q", "0.05")}<mo stretchy="false">(</mo><msubsup><mi>R</mi><mi>a</mi><mrow><mo>*</mo><mo stretchy="false">(</mo><mi>k</mi><mo stretchy="false">)</mo></mrow></msubsup><mo stretchy="false">)</mo><mo>,</mo><mspace width="0.3em"/>${subt("Q", "0.95")}<mo stretchy="false">(</mo><msubsup><mi>R</mi><mi>a</mi><mrow><mo>*</mo><mo stretchy="false">(</mo><mi>k</mi><mo stretchy="false">)</mo></mrow></msubsup><mo stretchy="false">)</mo><mspace width="0.1em"/><mo>]</mo><mo>,</mo><mspace width="1em"/><mi>k</mi><mo>=</mo><mn>1</mn><mo>,</mo><mo>…</mo><mo>,</mo><mn>200</mn></mrow>`,
];

export function methodology(board, env = {}) {
  const f = facts(board);
  const sentinel = Number(env.SENTINEL || 0.05), check = Number(env.CHECK || 0.10), repeat = Number(env.REPEAT || 0.10);
  const perMin = Number(env.VOTES_PER_MINUTE || 16), perHour = Number(env.SESSIONS_PER_IP_HOUR || 20);
  const sections = [
    ["vote", "What a vote is"],
    ["pairs", "Choosing the next pair"],
    ["trust", "Weighing each voter"],
    ["elo", "From votes to Elo"],
    ["published", "What is published"],
  ];
  const toc = `<nav class="toc" aria-label="On this page">
    <p>On this page</p>
    <ol>${sections.map(([id, t], i) => `<li><a href="#${id}"><span>${i + 1}</span>${t}</a></li>`).join("")}</ol>
  </nav>`;
  const h = i => `<h2><span class="sn">${i + 1}</span>${sections[i][1]}</h2>`;

  const body = `${bar("/methodology")}
  <div class="doc-grid" id="top">
    ${toc}
    <article class="doc">
      <h1>How the arena ranks models</h1>
      <p class="lead">Each model writes a light show for the same bars of a song on the same stage. Voters see two of those shows side by side with the names hidden and pick the one they would rather watch live. This page sets out how pairs are chosen, how much each vote counts, and how the counted votes become the ratings on the standings.</p>
      ${f.day ? `<p class="dated">Figures as of ${esc(f.day)}.</p>` : ""}
      <dl class="spec">
        <div><dt>Votes counted</dt><dd>${num(f.votes)} trust-weighted, from ${num(f.rawVotes)} cast</dd></div>
        <div><dt>Voters</dt><dd>${num(f.raters)} counted, ${num(f.flagged)} weighted to zero</dd></div>
        <div><dt>Models</dt><dd>${num(board.models.length)}</dd></div>
        <div><dt>Tasks</dt><dd>${num(f.tasks)} songs · 3 sections each</dd></div>
        <div><dt>Rating</dt><dd>Bradley–Terry, on the Elo scale, 1500 the field average</dd></div>
        <div><dt>Interval</dt><dd>90%, from 200 task-clustered bootstrap fits</dd></div>
      </dl>

      <section id="vote">
        ${h(0)}
        <p>A task is one section of one song, a drop or a build, on one venue's rig. Every entrant lights the same section, and each show is rendered on the same 3D stage from the same camera. A pair is two of those renders, played in sync with one audio track.</p>
        <p>The voter sees them as A and B. Which model is on which side is decided at random for every pair, and the names are never shown. There are four answers: <em>A is better</em>, <em>B is better</em>, <em>tie</em>, and <em>both weak</em>. The buttons stay dim for the first 2.8 seconds of each pair, and the time watched is sent with the vote.</p>
      </section>

      <section id="pairs">
        ${h(1)}
        <p>Votes are spent where they teach the most. Each possible pairing of models gets a weight, and the next pair is drawn in proportion to it:</p>
        ${equation(1, "active matchmaking weight", EQ1)}
        <p class="where">Here <math>${sub("p", "ab")}</math> is the current fitted chance that <math>${mi("a")}</math> beats <math>${mi("b")}</math>, <math>${sub("N", "ab")}</math> is the weighted number of votes the pair already has, and <math><msubsup><mi>σ</mi><mi>a</mi><mn>2</mn></msubsup></math> is the approximate uncertainty of model <math>${mi("a")}</math>'s rating, the inverse of the information its votes carry. Close pairs are favoured over blowouts, pairs with many votes give way to pairs with few, and a new model, whose rating is still uncertain, is drawn often until it settles.</p>
        <p>Within a pairing, the voter is given a song they have not judged for that pair, preferring songs the pairing has seen least and avoiding the song they have just watched.</p>
      </section>

      <section id="trust">
        ${h(2)}
        <p>Voting is open to anyone, with no account. Instead of a gate, every voter carries a weight between 0 and 1, the product of five checks. A voter who fails any one of them badly counts for almost nothing, whatever the others say:</p>
        ${equation(2, "voter trust weight and the per-network cap", EQ2)}
        <p class="where">The second line caps a network: when several sessions from the same network vote on the same pair of clips, their weights are scaled so that together they count as at most one vote. Only a voter's latest answer on a given pair and section is kept.</p>
        <div class="scroll"><table class="tbl trust">
          <thead><tr><th scope="col">Factor</th><th scope="col">What it checks</th><th scope="col" class="n">How often</th></tr></thead>
          <tbody>
            <tr><th scope="row"><math>${subt("s", "time")}</math></th><td>The voter's median watch time per pair. Answering faster than a show can be seen lowers the weight, to zero for the fastest.</td><td class="n">Every vote</td></tr>
            <tr><th scope="row"><math>${subt("s", "sentinel")}</math></th><td>Sentinel pairs, where one side is a deliberately dimmed or broken show. A voter who keeps picking it is weighted down.</td><td class="n">${pct(sentinel)}<span class="dim">, 12% in the first 8</span></td></tr>
            <tr><th scope="row"><math>${subt("s", "check")}</math></th><td>Check pairs, drawn from pairings the standings have already settled. Disagreeing with a settled result now and then is normal; disagreeing with most of them is not.</td><td class="n">${pct(check)}</td></tr>
            <tr><th scope="row"><math>${subt("s", "repeat")}</math></th><td>Repeats: a pair the voter judged at least ten votes earlier, shown again with the sides swapped. A careful voter picks the same show.</td><td class="n">${pct(repeat)}</td></tr>
            <tr><th scope="row"><math>${subt("s", "bias")}</math></th><td>Side balance. Sides are shuffled at random, so a voter who picks one side almost every time, or answers almost everything with tie or both weak, is not judging the shows.</td><td class="n">Every vote</td></tr>
          </tbody>
        </table></div>
        <p>Probe votes are never counted in the ratings themselves; they only set the weight. There are also hard limits: ${num(perMin)} votes a minute per voter, ${num(perMin * 3)} a minute per network, and ${num(perHour)} new sessions an hour per network. Networks are stored as a salted hash of the address prefix, never the address itself. The exact thresholds of each check are kept private, so they cannot be voted around.</p>
      </section>

      <section id="elo">
        ${h(3)}
        <p>The counted votes are fitted with a Bradley–Terry model. Each model has a strength <math><mi>θ</mi></math>, and the chance that one show beats another depends only on the difference:</p>
        ${equation(3, "Bradley–Terry win probability, the Elo scale, and the bootstrap interval", EQ3)}
        <p class="where">A win gives the winner the voter's weight <math>${WT}</math>; a tie gives each side half. <em>Both weak</em> votes say nothing about which show is better, so they are left out of the fit and only appear in the counts. The fit is a weighted maximum-likelihood estimate with a light pull toward the average, so a model with very few votes cannot run off to an extreme rating.</p>
        <p>On the Elo scale 1500 is the field average, and a lead of 100 points means winning about 64% of the time. The interval is found by refitting 200 times, each time on a sample of whole tasks drawn with replacement, and taking the 5th and 95th percentiles of each model's rating. Resampling tasks, not single votes, matters: votes on the same song are not independent, and a model that shines on one song should not look surer than it is.</p>
      </section>

      <section id="published">
        ${h(4)}
        <p>${f.votes
          ? `As of ${esc(f.day || "the last update")}, ${num(f.rawVotes)} votes have been cast by ${num(f.raters + f.flagged)} voters. After weighting they count as ${num(f.votes)} votes. ${num(f.flagged)} ${f.flagged === 1 ? "voter has" : "voters have"} been weighted to zero.`
          : "No votes have been counted yet."} The win, loss, tie and both-weak counts on the standings include only votes from voters with a weight of at least 0.25. A model is marked provisional while it has fewer than ${ENOUGH_VOTES} such votes or has been judged on under half the tasks.</p>
        <p>The full standings, with every interval, record, estimated cost and timing per song, and head-to-head count, are at <a href="/arena/standings.json">standings.json</a>. Per-song API costs are estimated from each run's logged uncached input, cached input, and output tokens (including reasoning tokens) at published standard-tier API list prices ($0 for local GPU models). Only short clips of each song are published, never the full track.</p>
      </section>
    </article>
  </div>
  ${footer()}`;
  return page({
    title: "Methodology · Luma Arena",
    description: "How Luma Arena chooses pairs, weighs voters and turns blind votes into Bradley–Terry Elo ratings with task-clustered 90% intervals.",
    path: "/methodology",
    body,
    cls: "doc-page",
  });
}

// --- /arena/openai ----------------------------------------------------------------------------------------------------

export const OPENAI_ABLATION_MODELS = new Set([
  "gpt-6.3-astra · max · native-av",
  "gpt-6.3-astra · max · video",
  "gpt-6.3-astra · max",
  "gpt-6.3-astra · max · luma-tools",
]);

export const OPENAI_ABLATION_ONLY = new Set([
  "gpt-6.3-astra · max · native-av",
  "gpt-6.3-astra · max",
  "gpt-6.3-astra · max · luma-tools",
]);

export const MAIN_HIDDEN_V6 = new Set([
  ...OPENAI_ABLATION_ONLY,
  "gpt-6.3-astra · medium · video",
  "gpt-6.3-astra · high · video",
  "claude-opus-5-6 · medium",
  "claude-sonnet-5-6 · medium",
  "claude-sonnet-5-6 · high",
]);

const OPENAI_TRIALS = {
  "gpt-6.3-astra · max · native-av": {
    name: "Native audio + video",
    subtitle: "No Luma music tools",
  },
  "gpt-6.3-astra · max · video": {
    name: "Luma + native audio + video",
    subtitle: "All tools enabled",
  },
  "gpt-6.3-astra · max": {
    name: "Luma + native audio",
    subtitle: "No video plugin",
  },
  "gpt-6.3-astra · max · luma-tools": {
    name: "Luma tools only",
    subtitle: "No native audio or video",
  },
};

export function openaiTrialBoard(board) {
  return {
    ...board,
    models: (board.models || [])
      .filter(m => OPENAI_ABLATION_MODELS.has(m.model))
      .map(m => {
        const t = OPENAI_TRIALS[m.model];
        return t ? { ...m, name: t.name, subtitle: t.subtitle } : m;
      }),
    pairings: (board.pairings || []).filter(
      p => OPENAI_ABLATION_MODELS.has(p.a) && OPENAI_ABLATION_MODELS.has(p.b)
    ),
  };
}

export function mainPairedBoard(board) {
  if (!board) return board;
  const filterSuite = s => (!s || s.suite !== "v6") ? s : {
    ...s,
    models: (s.models || []).filter(m => !MAIN_HIDDEN_V6.has(m.model)),
    pairings: (s.pairings || []).filter(
      p => !MAIN_HIDDEN_V6.has(p.a) && !MAIN_HIDDEN_V6.has(p.b)
    ),
  };
  const next = filterSuite(board);
  if (next.bySuite && next.bySuite.v6) {
    next.bySuite = { ...next.bySuite, v6: filterSuite(next.bySuite.v6) };
  }
  return next;
}

export function openaiVideoEval(env, board) {
  const f = facts(board);
  const trialBoard = openaiTrialBoard(board);
  const line = `GPT-6.3 Astra · max reasoning · ${num(f.tasks || 32)} songs · ${f.day ? `updated ${esc(f.day)}` : "blind voting open"}`;
  const body = `<main class="hero" id="top">
    <div class="sky" aria-hidden="true"></div>
    ${bar("/openai")}
    <div class="pitch">
      <h1>Native audio &amp; video vs. custom music tools</h1>
      <p>A controlled 4-trial blind eval of GPT-6.3 Astra at max reasoning effort across 32 fresh songs and 32 distinct venues, comparing OpenAI's native audio and Codex video plugin against Luma's DSP analysis tools.</p>
      <div class="actions">
        <a class="go" href="/arena/openai/vote">Vote on this eval</a>
        <a class="quiet" href="/arena">Main leaderboard</a>
      </div>
      <p class="fineprint">${line}</p>
    </div>
    ${stageWindow(board)}
  </main>

  <section class="section" id="standings" aria-labelledby="standings-h">
    <div class="inner">
      <div class="section-head">
        <h2 id="standings-h">Results</h2>
        <p>Every trial runs GPT-6.3 Astra at max reasoning effort on one connected Elo scale. Only the perception inputs change; open any row for its head-to-head record, cost, and timing.</p>
      </div>
      ${standings(trialBoard, { colLabel: "Trial", hideEffort: true, evalMode: true, voteUrl: "/arena/openai/vote" })}
    </div>
  </section>

  <section class="section" id="setup" aria-labelledby="setup-h">
    <div class="inner">
      <div class="section-head">
        <h2 id="setup-h">Experiment setup</h2>
        <p>Four perception trials of GPT-6.3 Astra (max effort) connected via 8 shared bridge songs across 32 previously unscored songs and 32 distinct approved venues.</p>
      </div>
      <div class="scroll"><table class="tbl">
        <thead><tr><th scope="col">Trial</th><th scope="col">Visual feedback</th><th scope="col">Audio &amp; music tools</th><th scope="col" class="n">Songs</th><th scope="col" class="n">Native listens</th><th scope="col" class="n">Video A/V views</th></tr></thead>
        <tbody>
          <tr>
            <th scope="row">Native audio + video</th>
            <td>Stage MP4s via Codex video plugin</td>
            <td>Beat grid + raw native audio (no Luma music tools)</td>
            <td class="n">24</td>
            <td class="n">48.5 med (24/24)</td>
            <td class="n">13 med (24/24)</td>
          </tr>
          <tr>
            <th scope="row">Luma + native audio + video</th>
            <td>Stage MP4s via Codex video plugin</td>
            <td>Luma stems, MERT, onsets, grids + native audio</td>
            <td class="n">16</td>
            <td class="n">48 med (16/16)</td>
            <td class="n">15.5 med (16/16)</td>
          </tr>
          <tr>
            <th scope="row">Luma + native audio</th>
            <td>Still PNG renders &amp; filmstrips</td>
            <td>Luma stems, MERT, onsets, grids + native audio</td>
            <td class="n">16</td>
            <td class="n">45.5 med (16/16)</td>
            <td class="n dim">0 (0/16)</td>
          </tr>
          <tr>
            <th scope="row">Luma tools only</th>
            <td>Still PNG renders &amp; filmstrips</td>
            <td>Luma stems, MERT, onsets, grids (no native audio)</td>
            <td class="n">16</td>
            <td class="n dim">0 (0/16)</td>
            <td class="n dim">0 (0/16)</td>
          </tr>
        </tbody>
      </table></div>
      <p class="note">Songs span 8 balanced lighting genres (House/Disco 25%, Bass/Dubstep 19%, Techno/Trance 13%, DnB/Breaks 13%, Hip-Hop/Trap 13%, Pop/Synth 6%, Rock/Indie 6%, Ambient/Live 6%). Each trial lights the complete song; three contrasting downbeat-aligned 15–20s sections per song are rendered for blind voting. Eight shared bridge songs pair Native audio + video directly against both Luma + native audio and Luma + native audio + video, connecting all four trials on one Bradley–Terry Elo ladder.</p>
    </div>
  </section>
  ${footer()}`;

  return page({
    title: "OpenAI Perception Eval · Luma Arena",
    description: "Controlled 4-trial blind eval of GPT-6.3 Astra at max reasoning effort comparing OpenAI native audio and Codex video perception against Luma's custom music analysis tools across 32 songs.",
    path: "/openai",
    ogImage: "/openai/og.png",
    body,
    script: HOME_SCRIPT,
    cls: "home-page",
    sky: true,
  });
}

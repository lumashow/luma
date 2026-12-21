// Edge recomputation of voter trust, Fisher-info active matchmaking weights,
// weighted Bradley-Terry Elo ratings, head-to-head records, and 200-draw task-clustered 90% CIs.
// Mirrors www/arena/sync.py so Cloudflare Cron & vote hooks keep standings live.

const DISPLAY_NAMES = {
  "claude-fable-5-2": ["Claude Fable 5.2", "Anthropic"],
  "claude-opus-5-6": ["Claude Opus 5.6", "Anthropic"],
  "claude-opus-5-5": ["Claude Opus 5.5", "Anthropic"],
  "claude-sonnet-5-6": ["Claude Sonnet 5.6", "Anthropic"],
  "claude-sonnet-5-5": ["Claude Sonnet 5.5", "Anthropic"],
  "claude-sonnet-4-6": ["Claude Sonnet 4.6", "Anthropic"],
  "claude-haiku-5-5": ["Claude Haiku 5.5", "Anthropic"],
  "claude-haiku-4-5": ["Claude Haiku 4.5", "Anthropic"],
  "gpt-6.3-astra": ["GPT-6.3 Astra", "OpenAI"],
  "gpt-6.2-sol": ["GPT-6.2 Sol", "OpenAI"],
  "gpt-6.2-astra": ["GPT-6.2 Astra", "OpenAI"],
  "gpt-6.1-terra": ["GPT-6.1 Terra", "OpenAI"],
  "gpt-6-luna": ["GPT-6 Luna", "OpenAI"],
  "gemini-4-neon": ["Gemini 4 Neon", "Google"],
};

const PROFILE_LABELS = {
  "video": "video plugin",
  "video-raw": "video plugin, no audio tools",
  "native-av": "native audio + video",
  "luma-tools": "Luma tools only",
  "raw": "no audio tools",
};

function parseAuthor(author) {
  const parts = String(author || "").split(" \u00b7 ").map(s => s.trim());
  const modelId = parts[0] || "";
  let effort = (parts[1] || "").toLowerCase();
  const profile = (parts[2] || "").toLowerCase();
  let name, maker;
  if (DISPLAY_NAMES[modelId]) {
    [name, maker] = DISPLAY_NAMES[modelId];
  } else {
    name = modelId;
    if (modelId.startsWith("claude-")) maker = "Anthropic";
    else if (modelId.startsWith("gpt-")) maker = "OpenAI";
    else if (modelId.startsWith("gemini-")) maker = "Google";
    else if (modelId.startsWith("luma-")) maker = "Luma";
    else maker = "";
  }
  if (profile) {
    const label = PROFILE_LABELS[profile] || profile;
    name = `${name} (${label})`;
  }
  if (maker === "Luma" && !effort) effort = "local";
  const baseNote = effort && effort !== "local"
    ? `${effort} reasoning`
    : (effort === "local" ? "local 3D model" : "");
  const note = profile
    ? [baseNote, PROFILE_LABELS[profile] || profile].filter(Boolean).join(" \u00b7 ")
    : baseNote;
  return { name, maker, effort, note };
}

function median(arr) {
  if (!arr.length) return 0;
  const s = [...arr].sort((a, b) => a - b);
  const m = s.length >> 1;
  return s.length % 2 ? s[m] : (s[m - 1] + s[m]) / 2;
}

function mulberry32(seed) {
  let a = seed >>> 0;
  return () => {
    a = (a + 0x6D2B79F5) >>> 0;
    let t = Math.imul(a ^ (a >>> 15), 1 | a);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

function computeVoterTrust(votes, sentinelAuthors, settledWinners, activeSuite) {
  const byVoter = new Map();
  for (const v of votes) {
    let list = byVoter.get(v.voter);
    if (!list) { list = []; byVoter.set(v.voter, list); }
    list.push(v);
  }
  const trust = new Map();
  for (const [vid, vs] of byVoter) {
    const vkind = vs[0].voter_kind || "public";
    const nTotal = vs.length;
    const watches = vs.map(v => Number(v.watch_ms || 0)).filter(x => x > 0);
    const medWatch = median(watches);

    let sTime;
    if (medWatch < 2300) sTime = 0.0;
    else if (medWatch < 4500) sTime = 0.25 + 0.75 * ((medWatch - 2300) / 2200);
    else sTime = 1.0;

    let sentHits = 0, sentN = 0;
    for (const v of vs) {
      const lS = sentinelAuthors.has(v.left_author);
      const rS = sentinelAuthors.has(v.right_author);
      if (lS !== rS) {
        sentN++;
        if (v.choice === (lS ? "right" : "left")) sentHits++;
      }
    }
    let sSent;
    if (sentN >= 3 && sentHits / sentN < 0.60) sSent = 0.0;
    else if (sentN >= 2) sSent = Math.max(0, Math.min(1, ((sentHits + 1) / (sentN + 1.5) - 0.45) / 0.40));
    else if (sentN === 1) sSent = sentHits === 1 ? 0.92 : 0.55;
    else sSent = vkind === "public" ? 0.85 : 0.95;

    let chkHits = 0, chkN = 0;
    for (const v of vs) {
      if ((v.suite || "v4") !== activeSuite) continue;
      const pk = `${v.a}|${v.b}`;
      if (v.kind === "check" && settledWinners.has(pk) && (v.choice === "left" || v.choice === "right")) {
        chkN++;
        const picked = v.choice === "left" ? v.left_author : v.right_author;
        if (picked === settledWinners.get(pk)) chkHits++;
      }
    }
    const sChk = chkN < 3 ? 1.0 : Math.max(0, Math.min(1, (chkHits / chkN - 0.40) / 0.45));

    const seenPair = new Map();
    let repHits = 0, repN = 0;
    for (const v of vs) {
      if ((v.choice !== "left" && v.choice !== "right") || v.kind === "sentinel") continue;
      const key = `${v.suite || "v4"}|${v.task}|${v.section}|${v.a}|${v.b}`;
      const picked = v.choice === "left" ? v.left_author : v.right_author;
      if (seenPair.has(key)) {
        repN++;
        if (seenPair.get(key) === picked) repHits++;
      } else {
        seenPair.set(key, picked);
      }
    }
    let sRep;
    if (repN >= 6 && repHits / repN < 0.45) sRep = 0.15;
    else if (repN >= 4) sRep = Math.max(0.25, Math.min(1, (repHits / repN - 0.35) / 0.35));
    else if (repN === 3 && repHits === 0) sRep = 0.6;
    else sRep = 1.0;

    let lrN = 0, leftN = 0, nonLrN = 0;
    for (const v of vs) {
      if (v.choice === "left") { lrN++; leftN++; }
      else if (v.choice === "right") { lrN++; }
      else if (v.choice === "tie" || v.choice === "bad") { nonLrN++; }
    }
    const leftFrac = lrN ? leftN / lrN : 0.5;
    const nonLrFrac = nonLrN / Math.max(1, nTotal);
    const sideSkew = Math.abs(leftFrac - 0.5) * 2.0;
    let sBias = 1.0;
    if (lrN >= 10 && sideSkew > 0.70) sBias = 0.0;
    else if (lrN >= 14 && sideSkew > 0.50) sBias = 0.25;
    if (nTotal >= 10 && nonLrFrac > 0.78) sBias = Math.min(sBias, 0.1);

    let w = sTime * sSent * sChk * sRep * sBias;
    if (vkind === "invite" && sBias > 0 && sTime > 0) w = Math.max(w, 0.85);
    w = Math.round(Math.max(0, Math.min(1, w)) * 1000) / 1000;

    const label = w <= 0.15 ? "troll" : (nTotal < 5 && vkind === "public" ? "new" : (w < 0.55 ? "probation" : "trusted"));
    trust.set(vid, { trust: w, label });
  }
  return trust;
}

function effectiveVotes(votes, trust, sentinelAuthors) {
  const latest = new Map();
  for (const v of votes) {
    if (v.kind === "sentinel" || sentinelAuthors.has(v.left_author) || sentinelAuthors.has(v.right_author)) continue;
    latest.set(`${v.voter}|${v.task}|${v.section}|${v.a}|${v.b}`, v);
  }
  const ipSum = new Map();
  const raw = [];
  for (const v of latest.values()) {
    const t = trust.get(v.voter);
    const w = t ? t.trust : 0.5;
    if (w <= 0) continue;
    const ipk = `${v.ip_hash || ("v" + v.voter)}|${v.task}|${v.section}|${v.a}|${v.b}`;
    ipSum.set(ipk, (ipSum.get(ipk) || 0) + w);
    raw.push([v, w, ipk]);
  }
  return raw.map(([v, w, ipk]) => {
    const tot = ipSum.get(ipk);
    return [v, tot > 1 ? w / tot : w];
  });
}

function fitBradleyTerry(wvotes, models, l2 = 0.02, iters = 75) {
  const n = models.length;
  if (!n) return {};
  const idx = new Map(models.map((m, i) => [m, i]));
  const wins = new Float64Array(n);
  const pairN = new Float64Array(n * n);
  for (const [v, w] of wvotes) {
    if (v.choice === "bad") continue;
    const i = idx.get(v.left_author), j = idx.get(v.right_author);
    if (i === undefined || j === undefined || i === j) continue;
    pairN[i * n + j] += w;
    pairN[j * n + i] += w;
    if (v.choice === "left") wins[i] += w;
    else if (v.choice === "right") wins[j] += w;
    else if (v.choice === "tie") { wins[i] += 0.5 * w; wins[j] += 0.5 * w; }
  }
  const theta = new Float64Array(n);
  const next = new Float64Array(n);
  const expT = new Float64Array(n);
  for (let it = 0; it < iters; it++) {
    for (let i = 0; i < n; i++) expT[i] = Math.exp(theta[i]);
    let mean = 0;
    for (let i = 0; i < n; i++) {
      let denom = (l2 * 2) / (expT[i] + 1);
      const row = i * n;
      for (let j = 0; j < n; j++) {
        if (i === j) continue;
        const nij = pairN[row + j];
        if (nij > 0) denom += nij / (expT[i] + expT[j]);
      }
      next[i] = Math.log(Math.max(wins[i] + l2, 1e-9) / Math.max(denom, 1e-9));
      mean += next[i];
    }
    mean /= n;
    for (let i = 0; i < n; i++) theta[i] = next[i] - mean;
  }
  const out = {};
  for (let i = 0; i < n; i++) out[models[i]] = theta[i];
  return out;
}

const ELO_SCALE = 400 / Math.log(10);
const eloOf = t => 1500 + ELO_SCALE * t;

export async function recomputeAll(env) {
  const active = String(env.ACTIVE_SUITE || "v4");
  const extra = String(env.EVAL_SUITES || "")
    .split(",")
    .map(s => s.trim().toLowerCase())
    .filter(s => s && s !== active);
  await recomputeSuite(env, active, true);
  for (const s of extra) {
    await recomputeSuite(env, s, false);
  }
}

async function recomputeSuite(env, suite, updateWeights) {
  const hidden = new Set(String(env.HIDDEN_MODELS || "").split(",").map(s => s.trim()).filter(Boolean));
  const [clipRes, sentRes, weightRes, voteRes] = await env.DB.batch([
    env.DB.prepare("SELECT task, section, author, is_sentinel FROM clips_v2 WHERE uploaded = 1 AND suite = ?").bind(suite),
    env.DB.prepare("SELECT DISTINCT author FROM clips_v2 WHERE is_sentinel = 1"),
    env.DB.prepare("SELECT a, b, winner FROM weights_v2 WHERE winner IS NOT NULL"),
    env.DB.prepare(
      "SELECT v.id, v.voter, v.suite, v.task, v.section, v.left_author, v.right_author, v.a, v.b, v.choice, v.kind, v.watch_ms, v.ip_hash, r.kind AS voter_kind " +
      "FROM votes_v2 v JOIN voters_v2 r ON r.id = v.voter WHERE v.undone = 0 AND r.active = 1 ORDER BY v.id"
    ),
  ]);

  const sentinelAuthors = new Set(sentRes.results.map(r => r.author));
  const modelTasks = new Map();
  const spots = new Map();
  const allTasks = new Set();
  for (const c of clipRes.results) {
    if (c.is_sentinel) {
      sentinelAuthors.add(c.author);
    } else {
      if (hidden.has(c.author)) continue;
      allTasks.add(c.task);
      let ts = modelTasks.get(c.author);
      if (!ts) { ts = new Set(); modelTasks.set(c.author, ts); }
      ts.add(c.task);
      const sk = `${c.task}|${c.section}`;
      let s = spots.get(sk);
      if (!s) { s = new Set(); spots.set(sk, s); }
      s.add(c.author);
    }
  }
  const models = [...modelTasks.keys()].sort();
  if (!models.length) return;

  const pairSet = new Set();
  for (const authors of spots.values()) {
    const list = [...authors].sort();
    for (let i = 0; i < list.length; i++) {
      for (let j = i + 1; j < list.length; j++) pairSet.add(`${list[i]}|${list[j]}`);
    }
  }
  const pairings = [...pairSet].sort().map(k => k.split("|"));

  const settled = new Map(weightRes.results.map(r => [`${r.a}|${r.b}`, r.winner]));
  const allVotes = voteRes.results;
  const trust = computeVoterTrust(allVotes, sentinelAuthors, settled, suite);
  const suiteVotes = allVotes.filter(v => (v.suite || "v4") === suite);
  const visibleSuiteVotes = suiteVotes.filter(v => !hidden.has(v.left_author) && !hidden.has(v.right_author));
  const wvotes = effectiveVotes(visibleSuiteVotes, trust, sentinelAuthors);
  const theta = fitBradleyTerry(wvotes, models, 0.02, 80);

  // 1) Active matchmaking weights (Fisher information + posterior variance)
  const pts = new Map();
  const modelInfo = new Map(models.map(m => [m, 0]));
  for (const [v, w] of wvotes) {
    if (v.choice === "bad") continue;
    const pk = `${v.a}|${v.b}`;
    const pAb = 1 / (1 + Math.exp(-((theta[v.a] || 0) - (theta[v.b] || 0))));
    const info = w * pAb * (1 - pAb);
    modelInfo.set(v.a, (modelInfo.get(v.a) || 0) + info);
    modelInfo.set(v.b, (modelInfo.get(v.b) || 0) + info);
    let pair = pts.get(pk);
    if (!pair) { pair = [0, 0]; pts.set(pk, pair); }
    if (v.choice === "tie") { pair[0] += 0.5 * w; pair[1] += 0.5 * w; }
    else {
      const winner = v.choice === "left" ? v.left_author : v.right_author;
      pair[winner === v.a ? 0 : 1] += w;
    }
  }
  const modelVar = new Map(models.map(m => [m, 1 / (0.25 + (modelInfo.get(m) || 0))]));
  const rawScores = new Map();
  let totScore = 0;
  for (const [a, b] of pairings) {
    const pk = `${a}|${b}`;
    const pair = pts.get(pk) || [0, 0];
    const nAb = pair[0] + pair[1];
    const ta = modelTasks.get(a), tb = modelTasks.get(b);
    let sharedTasks = 0;
    if (ta && tb) for (const t of ta) if (tb.has(t)) sharedTasks++;
    const avgVotesPerTask = nAb / Math.max(sharedTasks, 1);
    const pAb = 1 / (1 + Math.exp(-((theta[a] || 0) - (theta[b] || 0))));
    const close = Math.max(pAb * (1 - pAb), nAb < 4 ? 0.08 : 0.01);
    const sc = (close / (avgVotesPerTask + 1)) * ((modelVar.get(a) || 4) + (modelVar.get(b) || 4));
    rawScores.set(pk, sc);
    totScore += sc;
  }
  if (!totScore) totScore = 1;

  // 2) Task-clustered 200-resample bootstrap for 90% CIs
  const byTask = new Map();
  for (const item of wvotes) {
    const tk = item[0].task;
    let list = byTask.get(tk);
    if (!list) { list = []; byTask.set(tk, list); }
    list.push(item);
  }
  const activeTasks = [...byTask.keys()].sort();
  const drawn = new Map(models.map(m => [m, []]));
  if (activeTasks.length) {
    const rand = mulberry32(42);
    for (let d = 0; d < 200; d++) {
      const sample = [];
      for (let k = 0; k < activeTasks.length; k++) {
        const tk = activeTasks[Math.floor(rand() * activeTasks.length)];
        const arr = byTask.get(tk);
        for (let i = 0; i < arr.length; i++) sample.push(arr[i]);
      }
      const th = fitBradleyTerry(sample, models, 0.02, 40);
      for (const m of models) drawn.get(m).push(eloOf(th[m] || 0));
    }
  }

  // 3) W/L/Tie/Bad counts & head-to-head on trusted votes (w >= 0.25)
  const rec = new Map(models.map(m => [m, { won: 0, lost: 0, same: 0, bad: 0 }]));
  const h2h = new Map();
  for (const [v, w] of wvotes) {
    if (w < 0.25) continue;
    const lr = rec.get(v.left_author), rr = rec.get(v.right_author);
    if (!lr || !rr) continue;
    const pk = `${v.a}|${v.b}`;
    let h = h2h.get(pk);
    if (!h) { h = { a: v.a, b: v.b, ap: 0, bp: 0, tasks: new Set() }; h2h.set(pk, h); }
    h.tasks.add(v.task);
    if (v.choice === "tie") {
      lr.same++; rr.same++;
      h.ap += 0.5 * w; h.bp += 0.5 * w;
    } else if (v.choice === "bad") {
      lr.bad++; rr.bad++;
    } else {
      const winM = v.choice === "left" ? v.left_author : v.right_author;
      const losM = v.choice === "left" ? v.right_author : v.left_author;
      rec.get(winM).won++; rec.get(losM).lost++;
      if (winM === v.a) h.ap += w; else h.bp += w;
    }
  }

  // 4) Persist atomically in D1 batch (scoped to suite so other suites stay intact!)
  const stmts = [
    env.DB.prepare("DELETE FROM standings_v2 WHERE suite = ?").bind(suite),
    env.DB.prepare("DELETE FROM head_to_head_v2 WHERE suite = ?").bind(suite),
    env.DB.prepare("DELETE FROM published_v2 WHERE suite = ?").bind(suite),
  ];

  if (updateWeights) {
    stmts.unshift(env.DB.prepare("DELETE FROM weights_v2"));
  }
  for (const [a, b] of pairings) {
    const pk = `${a}|${b}`;
    const pair = pts.get(pk) || [0, 0];
    const wNorm = Math.max((rawScores.get(pk) || 0) / totScore, 0.005);
    const clear = (pair[0] + pair[1]) >= 8 && Math.abs((theta[a] || 0) - (theta[b] || 0)) > 1.6;
    const winner = clear ? ((theta[a] || 0) > (theta[b] || 0) ? a : b) : null;
    stmts.push(
      env.DB.prepare("INSERT OR REPLACE INTO weights_v2 (a, b, weight, winner) VALUES (?, ?, ?, ?)")
        .bind(a, b, Math.round(wNorm * 100000) / 100000, winner)
    );
  }

  const ranked = [...models].sort((a, b) => (theta[b] || 0) - (theta[a] || 0));
  for (const m of ranked) {
    const rating = Math.round(eloOf(theta[m] || 0));
    const ds = drawn.get(m).sort((x, y) => x - y);
    const lo = ds.length ? Math.min(Math.round(ds[Math.floor(0.05 * (ds.length - 1))]), rating) : rating;
    const hi = ds.length ? Math.max(Math.round(ds[Math.ceil(0.95 * (ds.length - 1))]), rating) : rating;
    const { name, maker, effort, note } = parseAuthor(m);
    const r = rec.get(m);
    stmts.push(
      env.DB.prepare(
        "INSERT INTO standings_v2 (suite, model, name, maker, effort, note, rating, low, high, won, lost, same, bad, tasks) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)"
      ).bind(suite, m, name, maker, effort, note, rating, lo, hi, r.won, r.lost, r.same, r.bad, modelTasks.get(m).size)
    );
  }

  for (const h of h2h.values()) {
    const ta = modelTasks.get(h.a), tb = modelTasks.get(h.b);
    let sharedN = 0;
    if (ta && tb) for (const t of ta) if (tb.has(t)) sharedN++;
    stmts.push(
      env.DB.prepare(
        "INSERT INTO head_to_head_v2 (suite, a, b, a_points, b_points, tasks_judged, tasks_shared) VALUES (?, ?, ?, ?, ?, ?, ?)"
      ).bind(suite, h.a, h.b, Math.round(h.ap * 100) / 100, Math.round(h.bp * 100) / 100, h.tasks.size, sharedN)
    );
  }

  const suiteVoters = new Set(suiteVotes.map(v => v.voter));
  let trustedRaters = 0, flaggedRaters = 0;
  for (const [vid, t] of trust) {
    if (suiteVoters.has(vid)) {
      if (t.label === "troll") flaggedRaters++; else trustedRaters++;
    }
    stmts.push(
      env.DB.prepare("UPDATE voters_v2 SET trust_score = ?, trust_label = ? WHERE id = ?")
        .bind(t.trust, t.label, vid)
    );
  }

  let weightedVoteSum = 0;
  for (const [, w] of wvotes) weightedVoteSum += w;
  const countableRaw = visibleSuiteVotes.filter(v => v.kind !== "sentinel" && !sentinelAuthors.has(v.left_author) && !sentinelAuthors.has(v.right_author)).length;
  const facts = {
    suite,
    updated: new Date().toISOString().slice(0, 19) + "+00:00",
    votes: String(Math.round(weightedVoteSum)),
    raw_votes: String(countableRaw),
    all_suites_votes: String(allVotes.length),
    raters: String(trustedRaters),
    flagged_raters: String(flaggedRaters),
    tasks: String(allTasks.size),
  };
  for (const [k, v] of Object.entries(facts)) {
    stmts.push(env.DB.prepare("INSERT INTO published_v2 (suite, key, value) VALUES (?, ?, ?)").bind(suite, k, v));
  }
  // Prune expired single-use questions older than 24 hours.
  stmts.push(env.DB.prepare("DELETE FROM questions_v2 WHERE issued_at < ?").bind(Date.now() - 86_400_000));

  await env.DB.batch(stmts);
}

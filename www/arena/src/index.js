// Luma Arena Worker: open public voting (no invite gate), silent anti-troll telemetry,
// sentinel/check/repeat injection, R2 byte-range clip serving, and effort-tracked leaderboard.
import votePage from "./vote.html";
import icon from "./icon.png";
import dusk from "./dusk.png";
import {
  home, methodology, openaiTrialBoard, mainPairedBoard, openaiVideoEval, publicBoard,
  OPENAI_ABLATION_MODELS, MAIN_HIDDEN_V6, CSS, CSS_VERSION,
} from "./pages.js";
import { recomputeAll } from "./recompute.js";
import { ogPng } from "./og.js";

const BASE = "/arena";
const CLIP = /^\/arena\/clip\/([0-9a-f]{20})\.mp4$/;
const NAME = /^[0-9a-f]{20}$/;
const QID = /^[0-9a-f]{32}$/;
const TOKEN = /^[A-Za-z0-9_-]{16,64}$/;
const CHOICES = ["left", "right", "tie", "bad"];
const activeSuite = env => String(env.ACTIVE_SUITE || "v4");
const evalSuites = env => new Set(String(env.EVAL_SUITES || "").split(",").map(s => s.trim().toLowerCase()).filter(Boolean));
const hiddenModels = env => new Set(String(env.HIDDEN_MODELS || "").split(",").map(s => s.trim()).filter(Boolean));
function resolveVoteSuite(env, requested) {
  const def = activeSuite(env);
  if (!requested) return def;
  const clean = String(requested).trim().toLowerCase();
  if (clean === def || evalSuites(env).has(clean)) return clean;
  return def;
}

export default {
  async fetch(request, env, ctx) {
    const url = new URL(request.url);
    const path = url.pathname.length > BASE.length + 1 ? url.pathname.replace(/\/$/, "") : url.pathname;
    const reading = request.method === "GET" || request.method === "HEAD";
    try {
      if (path === BASE || path === BASE + "/") {
        if (!reading) return text(405, "");
        if (url.searchParams.has("k")) {
          return new Response(null, { status: 302, headers: { Location: BASE + "/vote" + url.search, "Cache-Control": "no-store", "Referrer-Policy": "no-referrer" } });
        }
        return html(await home(env, mainPairedBoard(await board(env, url.searchParams.get("suite")))), "public, max-age=15, stale-while-revalidate=60");
      }
      if (path === BASE + "/vote") {
        return reading ? html(votePage, "no-cache") : text(405, "");
      }
      if (path === BASE + "/openai/vote") return reading ? html(votePage, "no-cache") : text(405, "");
      if (path === BASE + "/openai") return reading ? html(openaiVideoEval(env, await board(env, "v6")), "public, max-age=15, stale-while-revalidate=60") : text(405, "");
      if (path === BASE + "/openai-video") {
        return reading
          ? new Response(null, { status: 302, headers: { Location: BASE + "/openai", "Cache-Control": "no-store", "Referrer-Policy": "no-referrer" } })
          : text(405, "");
      }
      if (path === BASE + "/methodology") return reading ? html(methodology(await board(env, url.searchParams.get("suite")), env), "public, max-age=30, stale-while-revalidate=120") : text(405, "");
      if (path === BASE + "/site.css") {
        if (!reading) return text(405, "");
        const pinned = url.searchParams.get("v") === CSS_VERSION;
        return new Response(CSS, { headers: { "Content-Type": "text/css; charset=utf-8", "Cache-Control": pinned ? "public, max-age=31536000, immutable" : "public, max-age=300", "X-Content-Type-Options": "nosniff" } });
      }
      if (path === BASE + "/dusk.png") {
        return reading
          ? new Response(dusk, { headers: { "Content-Type": "image/png", "Cache-Control": "public, max-age=604800", "X-Content-Type-Options": "nosniff" } })
          : text(405, "");
      }
      if (path === BASE + "/icon.png") {
        return reading ? new Response(icon, { headers: { "Content-Type": "image/png", "Cache-Control": "public, max-age=86400" } }) : text(405, "");
      }
      if (path === BASE + "/og.png") {
        return reading ? new Response(await preview(env), { headers: { "Content-Type": "image/png", "Cache-Control": "public, max-age=600" } }) : text(405, "");
      }
      if (path === BASE + "/openai/og.png") {
        return reading ? new Response(await preview(env, "openai"), { headers: { "Content-Type": "image/png", "Cache-Control": "public, max-age=600" } }) : text(405, "");
      }
      if ((path === BASE + "/api/standings" || path === BASE + "/standings.json") && reading) return json(200, publicBoard(await board(env, url.searchParams.get("suite"))), "public, max-age=15, stale-while-revalidate=60");
      const clip = CLIP.exec(path);
      if (clip) return serveClip(request, env, ctx, "v2/" + clip[1] + ".mp4");
      if (path === BASE + "/api/session" && request.method === "POST") return await createSession(request, env);
      if (path.startsWith(BASE + "/api/")) return await api(request, env, ctx, path.slice(BASE.length + 5));
      return html(await home(env, await board(env), true), "no-store", 404);
    } catch (e) {
      console.error(e && e.stack || e);
      return json(500, { error: "server" });
    }
  },
  async scheduled(_event, env, ctx) {
    ctx.waitUntil(recomputeAll(env).then(() => { kept = null; cached = new Map(); }));
  },
};

const PAGE_HEADERS = {
  "Referrer-Policy": "no-referrer",
  "X-Content-Type-Options": "nosniff",
  "Content-Security-Policy": "default-src 'none'; script-src 'unsafe-inline'; style-src 'self' 'unsafe-inline' https://fonts.googleapis.com; font-src https://fonts.gstatic.com; img-src 'self' data:; media-src 'self'; connect-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'",
};

function html(body, cache, status = 200) {
  return new Response(body, { status, headers: { ...PAGE_HEADERS, "Content-Type": "text/html; charset=utf-8", "Cache-Control": cache } });
}
function json(status, body, cache = "no-store") {
  return new Response(JSON.stringify(body), { status, headers: { "Content-Type": "application/json", "Cache-Control": cache, "X-Content-Type-Options": "nosniff" } });
}
function text(status, body) {
  return new Response(body, { status, headers: { "Content-Type": "text/plain; charset=utf-8", "Cache-Control": "no-store" } });
}

async function sha256Hex(str) {
  const buf = await crypto.subtle.digest("SHA-256", new TextEncoder().encode(str));
  return [...new Uint8Array(buf)].map(b => b.toString(16).padStart(2, "0")).join("");
}

function expandIpv6(ip) {
  const clean = ip.split("%")[0];
  const parts = clean.split("::");
  if (parts.length === 1) return clean.split(":").map(h => h.padStart(4, "0"));
  if (parts.length > 2) return null;
  const left = parts[0] ? parts[0].split(":") : [];
  const right = parts[1] ? parts[1].split(":") : [];
  const missing = 8 - left.length - right.length;
  if (missing < 0) return null;
  return [...left, ...Array(missing).fill("0"), ...right].map(h => h.padStart(4, "0"));
}

function ipPrefix(ip) {
  if (!ip) return "unknown";
  if (ip.includes(".")) {
    const p = ip.split(".");
    return p.length === 4 ? `${p[0]}.${p[1]}.${p[2]}.0/24` : ip;
  }
  const full = expandIpv6(ip);
  return full ? full.slice(0, 3).join(":") + "::/48" : ip;
}

async function clientTelemetry(request, env) {
  const ip = request.headers.get("CF-Connecting-IP") || "";
  const salt = String(env.IP_SALT || "");
  const ipHash = (await sha256Hex(salt + "|ip|" + ipPrefix(ip))).slice(0, 20);
  const uaHash = (await sha256Hex(salt + "|ua|" + (request.headers.get("User-Agent") || ""))).slice(0, 16);
  const cf = request.cf || {};
  return {
    ipHash,
    uaHash,
    asn: String(cf.asn || ""),
    country: String(cf.country || request.headers.get("CF-IPCountry") || ""),
  };
}

function randomHex(nBytes) {
  const bytes = new Uint8Array(nBytes);
  crypto.getRandomValues(bytes);
  return [...bytes].map(b => b.toString(16).padStart(2, "0")).join("");
}

function isSameOriginPost(request) {
  const sfs = (request.headers.get("Sec-Fetch-Site") || "").toLowerCase();
  if (sfs && sfs !== "same-origin" && sfs !== "none") return false;
  const origin = request.headers.get("Origin");
  if (origin) {
    try {
      if (new URL(origin).origin !== new URL(request.url).origin) return false;
    } catch {
      return false;
    }
  }
  return true;
}

// --- Public anonymous session minting (no invite wall!) --------------------------------------------------------------

async function createSession(request, env) {
  if (!isSameOriginPost(request)) return json(403, { error: "forbidden" });
  const tel = await clientTelemetry(request, env);
  const hourAgo = new Date(Date.now() - 3600_000).toISOString().slice(0, 19) + "+00:00";
  const recent = await env.DB.prepare(
    "SELECT count(*) AS n FROM voters_v2 WHERE ip_hash = ? AND created > ?"
  ).bind(tel.ipHash, hourAgo).first();
  if (recent && recent.n >= Number(env.SESSIONS_PER_IP_HOUR || 20)) {
    return json(429, { error: "too many sessions" });
  }
  const token = "pub_" + randomHex(18);
  const now = new Date().toISOString().slice(0, 19) + "+00:00";
  await env.DB.prepare(
    "INSERT INTO voters_v2 (token, kind, name, ip_hash, asn, country, ua_hash, created, last_seen) VALUES (?, 'public', '', ?, ?, ?, ?, ?, ?)"
  ).bind(token, tel.ipHash, tel.asn, tel.country, tel.uaHash, now, now).run();
  return json(200, { token });
}

// The preview images are redrawn only when the published standings change.
const drawn = new Map();
async function preview(env, kind = "main") {
  const isOpenai = kind === "openai";
  const raw = await board(env, isOpenai ? "v6" : null);
  const pub = publicBoard(isOpenai ? openaiTrialBoard(raw) : mainPairedBoard(raw));
  const key = JSON.stringify([kind, pub.suite, pub.updated, pub.models.map(m => [m.model, m.rating, m.low, m.high])]);
  const prev = drawn.get(kind);
  if (prev?.key !== key) {
    const opts = isOpenai
      ? {
          title: "GPT-6.3 Astra Perception Eval",
          titleSize: 46,
          kicker: "OPENAI EVAL",
          badge: "MAX EFFORT",
          footerLeft: "Native audio & video vs. custom music tools · 32 songs",
          footerRight: "luma.show/arena/openai",
          tall: true,
        }
      : undefined;
    drawn.set(kind, { key, png: await ogPng(pub, opts) });
  }
  return drawn.get(kind).png;
}

// --- Public board cache ----------------------------------------------------------------------------------------------

let kept = new Map();
async function board(env, requested = null) {
  const votingSuite = activeSuite(env);
  const fallbackSuite = String(env.FALLBACK_SUITE || "v4");
  const minSuiteVotes = Number(env.MIN_SUITE_VOTES || 15);
  const req = requested && /^[a-z0-9_-]{1,16}$/i.test(requested) ? requested.toLowerCase() : null;
  const cacheKey = `${votingSuite}|${req || "auto"}`;
  const hit = kept && kept.get(cacheKey);
  if (hit && Date.now() - hit.at < 15_000) return hit.board;

  const out = {
    suite: votingSuite,
    votingSuite,
    minSuiteVotes,
    suites: [],
    bySuite: {},
    models: [],
    pairings: [],
    facts: {},
    featured: [],
  };
  try {
    const evalSet = evalSuites(env);
    const featuredSuite = req && evalSet.has(req) ? req : votingSuite;
    const [allPub, allModels, allPairings, featured, evalClips] = await env.DB.batch([
      env.DB.prepare("SELECT suite, key, value FROM published_v2"),
      env.DB.prepare(
        "SELECT s.suite, s.model, s.name, s.maker, s.effort, s.note, s.rating, s.low, s.high, s.won, s.lost, s.same, s.bad, s.tasks, " +
        "ms.avg_seconds, ms.avg_cost_usd, ms.avg_input_tokens, ms.avg_cache_read_tokens, ms.avg_cache_write_tokens, ms.avg_output_tokens, ms.avg_steps " +
        "FROM standings_v2 s LEFT JOIN model_stats_v2 ms ON ms.model = s.model AND ms.suite = s.suite " +
        "ORDER BY s.suite, s.rating DESC, s.model"
      ),
      env.DB.prepare("SELECT suite, a, b, a_points, b_points, tasks_judged, tasks_shared FROM head_to_head_v2"),
      env.DB.prepare(
        "SELECT f.left_clip AS left, f.right_clip AS right, l.title, l.venue, l.seconds " +
        "FROM featured_v2 f JOIN clips_v2 l ON l.name = f.left_clip AND l.uploaded = 1 AND l.suite = ? " +
        "JOIN clips_v2 r ON r.name = f.right_clip AND r.uploaded = 1 AND r.suite = ? ORDER BY f.position"
      ).bind(featuredSuite, featuredSuite),
      env.DB.prepare(
        "SELECT name, task, section, author, title, venue, seconds FROM clips_v2 WHERE uploaded = 1 AND is_sentinel = 0 AND suite = ? ORDER BY task, section, author"
      ).bind(featuredSuite),
    ]);

    const factsBySuite = new Map();
    for (const row of allPub.results) {
      let m = factsBySuite.get(row.suite);
      if (!m) { m = {}; factsBySuite.set(row.suite, m); }
      m[row.key] = row.value;
    }
    const available = [...factsBySuite.keys()].sort((a, b) => (a === votingSuite ? -1 : b === votingSuite ? 1 : b.localeCompare(a)));
    const mainSuites = available.filter(id => !evalSet.has(id));
    const votingVotes = Number((factsBySuite.get(votingSuite) || {}).votes || 0);
    let displaySuite = votingSuite;
    if (req && factsBySuite.has(req)) {
      displaySuite = req;
    } else if (votingVotes < minSuiteVotes && fallbackSuite && factsBySuite.has(fallbackSuite)) {
      displaySuite = fallbackSuite;
    }

    const modelsBySuite = new Map();
    for (const m of allModels.results) {
      const { suite: s, ...rest } = m;
      let list = modelsBySuite.get(s);
      if (!list) { list = []; modelsBySuite.set(s, list); }
      list.push(rest);
    }
    const pairingsBySuite = new Map();
    for (const p of allPairings.results) {
      const { suite: s, ...rest } = p;
      let list = pairingsBySuite.get(s);
      if (!list) { list = []; pairingsBySuite.set(s, list); }
      list.push(rest);
    }
    for (const id of available) {
      out.bySuite[id] = {
        suite: id,
        models: modelsBySuite.get(id) || [],
        pairings: pairingsBySuite.get(id) || [],
        facts: factsBySuite.get(id) || {},
      };
    }
    out.suite = displaySuite;
    out.models = modelsBySuite.get(displaySuite) || [];
    out.pairings = pairingsBySuite.get(displaySuite) || [];
    out.facts = factsBySuite.get(displaySuite) || {};
    if (featured.results.length) {
      out.featured = featured.results;
    } else if (evalClips.results.length) {
      // Build up to 4 blind preview pairs directly from uploaded clips (preferring section 1 drops of headline models).
      const bySpot = new Map();
      for (const c of evalClips.results) {
        if (featuredSuite === "v6" && req !== "v6-openai" && MAIN_HIDDEN_V6.has(c.author)) continue;
        const k = `${c.task}|${c.section}`;
        let list = bySpot.get(k);
        if (!list) { list = []; bySpot.set(k, list); }
        list.push(c);
      }
      const picks = [];
      const seenTasks = new Set();
      for (const list of bySpot.values()) {
        if (list.length >= 2 && list[0].section === 1 && !seenTasks.has(list[0].task)) {
          seenTasks.add(list[0].task);
          const flip = (picks.length % 2) === 1;
          const a = flip ? list[1] : list[0];
          const b = flip ? list[0] : list[1];
          picks.push({ left: a.name, right: b.name, title: a.title, venue: a.venue, seconds: a.seconds });
          if (picks.length >= 4) break;
        }
      }
      out.featured = picks;
    }
    out.suites = mainSuites.map(id => ({
      id,
      votes: Number((factsBySuite.get(id) || {}).votes || 0),
      voting: id === votingSuite,
    }));
  } catch (e) {
    console.error("board:", e && e.message || e);
  }
  if (!kept) kept = new Map();
  kept.set(cacheKey, { at: Date.now(), board: out });
  return out;
}

// --- R2 Byte-Range clip serving with Cloudflare Edge Cache -----------------------------------------------------------

const CLIP_VER = "6"; // bump whenever R2 clips are re-rendered to atomically bust edge & browser caches

async function serveClip(request, env, ctx, key) {
  if (request.method !== "GET" && request.method !== "HEAD") return text(405, "");
  const cache = caches.default;
  const url = new URL(request.url);
  // Canonical cache URL pinned to CLIP_VER (ignores arbitrary query params so ?x=... cannot bypass edge cache)
  const canonicalUrl = `${url.origin}${url.pathname}?v=${CLIP_VER}`;
  const cacheKey = new Request(canonicalUrl, { method: "GET" });

  // Fast path: let Cloudflare edge cache answer full or Range requests directly from POP memory/SSD!
  if (request.method === "GET") {
    const matchReq = new Request(canonicalUrl, {
      method: "GET",
      headers: request.headers.has("Range") ? { Range: request.headers.get("Range") } : {},
    });
    const hit = await cache.match(matchReq);
    if (hit) return hit;
  }

  const headers = { "Content-Type": "video/mp4", "Accept-Ranges": "bytes", "Cache-Control": "public, max-age=31536000, immutable" };
  const asked = request.headers.get("Range");

  if (request.method === "HEAD") {
    const head = await env.CLIPS.head(key);
    if (!head) return text(404, "Not found");
    if (!asked) return new Response(null, { headers: { ...headers, ETag: head.httpEtag, "Content-Length": String(head.size) } });
    const r = byteRange(asked, head.size);
    if (r === null) return new Response(null, { headers: { ...headers, ETag: head.httpEtag, "Content-Length": String(head.size) } });
    if (!r) return new Response(null, { status: 416, headers: { ...headers, "Content-Range": `bytes */${head.size}` } });
    return new Response(null, { status: 206, headers: { ...headers, ETag: head.httpEtag, "Content-Length": String(r.end - r.start + 1), "Content-Range": `bytes ${r.start}-${r.end}/${head.size}` } });
  }

  // Single R2 fetch on cache miss: warm edge cache with full immutable 200 MP4 so every subsequent Range chunk hits POP cache!
  const obj = await env.CLIPS.get(key);
  if (!obj) return text(404, "Not found");
  const buf = await obj.arrayBuffer();
  const fullHeaders = { ...headers, ETag: obj.httpEtag, "Content-Length": String(buf.byteLength) };
  if (ctx && ctx.waitUntil) {
    ctx.waitUntil(cache.put(cacheKey, new Response(buf, { status: 200, headers: fullHeaders })));
  }
  if (!asked) return new Response(buf, { status: 200, headers: fullHeaders });
  const r = byteRange(asked, buf.byteLength);
  if (r === null) return new Response(buf, { status: 200, headers: fullHeaders });
  if (!r) return new Response(null, { status: 416, headers: { ...headers, "Content-Range": `bytes */${buf.byteLength}` } });
  const slice = buf.slice(r.start, r.end + 1);
  return new Response(slice, {
    status: 206,
    headers: { ...headers, ETag: obj.httpEtag, "Content-Length": String(slice.byteLength), "Content-Range": `bytes ${r.start}-${r.end}/${buf.byteLength}` },
  });
}

function byteRange(header, size) {
  const m = /^bytes=(\d*)-(\d*)$/.exec(header.trim());
  if (!m || (!m[1] && !m[2])) return null;
  let start, end;
  if (!m[1]) {
    const n = Number(m[2]);
    if (n === 0) return false;
    start = Math.max(0, size - n);
    end = size - 1;
  } else {
    start = Number(m[1]);
    end = m[2] ? Math.min(Number(m[2]), size - 1) : size - 1;
  }
  return start <= end && start < size ? { start, end } : false;
}

// --- Voting API ------------------------------------------------------------------------------------------------------

async function api(request, env, ctx, route) {
  const voter = await who(request, env);
  if (!voter) return json(401, { error: "session" });
  const url = new URL(request.url);
  if (route === "pair" && request.method === "GET") {
    const suite = resolveVoteSuite(env, url.searchParams.get("suite"));
    const votePool = url.searchParams.get("pool") === "openai" ? "openai" : "main";
    const q = await question(env, voter, suite, votePool);
    return json(200, q || { done: true });
  }
  if (request.method !== "POST" || (route !== "vote" && route !== "undo")) return json(404, { error: "not found" });
  const body = await readBody(request);
  if (!body) return json(400, { error: "bad body" });
  return route === "vote" ? vote(request, env, ctx, voter, body) : undo(env, ctx, voter, body);
}

async function who(request, env) {
  const m = /^Bearer (\S+)$/.exec(request.headers.get("Authorization") || "");
  if (!m || !TOKEN.test(m[1])) return null;
  return env.DB.prepare("SELECT id, kind, trust_label FROM voters_v2 WHERE token = ? AND active = 1").bind(m[1]).first();
}

async function readBody(request) {
  if (!(request.headers.get("Content-Type") || "").startsWith("application/json")) return null;
  const raw = await request.text();
  if (raw.length > 1024) return null;
  try {
    const body = JSON.parse(raw);
    return body && typeof body === "object" && !Array.isArray(body) ? body : null;
  } catch {
    return null;
  }
}

async function vote(request, env, _ctx, voter, body) {
  const { qid, left, right, choice } = body;
  if (!QID.test(qid || "") || !NAME.test(left || "") || !NAME.test(right || "") || !CHOICES.includes(choice)) {
    return json(400, { error: "bad vote" });
  }
  const soundOn = body.sound_on ? 1 : 0;
  const tel = await clientTelemetry(request, env);
  const since = new Date(Date.now() - 60_000).toISOString().slice(0, 19) + "+00:00";

  const [recentVoter, recentIp] = await env.DB.batch([
    env.DB.prepare("SELECT count(*) AS n FROM votes_v2 WHERE voter = ? AND at > ?").bind(voter.id, since),
    env.DB.prepare("SELECT count(*) AS n FROM votes_v2 WHERE ip_hash = ? AND at > ?").bind(tel.ipHash, since),
  ]);
  const limit = Number(env.VOTES_PER_MINUTE || 16);
  if (recentVoter.results[0].n >= limit || recentIp.results[0].n >= limit * 3) return json(429, { error: "slow down" });

  // Atomically claim the server-issued question (single-use, voter-bound, pair-bound)
  const q = await env.DB.prepare(
    "UPDATE questions_v2 SET used = 1 WHERE qid = ? AND voter = ? AND used = 0 AND left_clip = ? AND right_clip = ? " +
    "RETURNING suite, task, section, left_clip, right_clip, left_author, right_author, kind, issued_at"
  ).bind(qid, voter.id, left, right).first();
  if (!q) return json(400, { error: "bad vote" });

  // Server-bounded watch time: client cannot inflate beyond actual elapsed time since question was issued.
  const serverElapsed = Math.max(0, Math.min(600_000, Date.now() - Number(q.issued_at || 0)));
  const rawClient = Number(body.watch_ms);
  const clientWatch = Number.isFinite(rawClient) && rawClient > 0 ? Math.min(600_000, Math.round(rawClient)) : serverElapsed;
  const watchMs = Math.min(serverElapsed, clientWatch);

  const [a, b] = [q.left_author, q.right_author].sort();
  const now = new Date().toISOString().slice(0, 19) + "+00:00";
  const row = await env.DB.prepare(
    "INSERT INTO votes_v2 (voter, suite, task, section, left_clip, right_clip, left_author, right_author, a, b, choice, kind, watch_ms, sound_on, ip_hash, at) " +
    "VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) RETURNING id"
  ).bind(voter.id, q.suite, q.task, q.section, left, right, q.left_author, q.right_author, a, b, choice, q.kind, watchMs, soundOn, tel.ipHash, now).first();
  await env.DB.prepare("UPDATE voters_v2 SET last_seen = ? WHERE id = ?").bind(now, voter.id).run();

  const votePool = body.pool === "openai" ? "openai" : "main";
  return json(200, { id: row.id, next: (await question(env, voter, q.suite, votePool)) || { done: true } });
}

async function undo(env, _ctx, voter, body) {
  if (!Number.isInteger(body.id)) return json(400, { error: "bad undo" });
  const undone = await env.DB.prepare(
    "UPDATE votes_v2 SET undone = 1 WHERE id = ? AND undone = 0 AND id = (SELECT max(id) FROM votes_v2 WHERE voter = ?) " +
    "RETURNING suite, task, section, left_clip, right_clip, left_author, right_author, kind"
  ).bind(body.id, voter.id).first();
  if (!undone) return json(200, { ok: false });

  const meta = await env.DB.prepare(
    "SELECT title, venue, seconds FROM clips_v2 WHERE name = ? LIMIT 1"
  ).bind(undone.left_clip).first();
  const qid = randomHex(16);
  await env.DB.prepare(
    "INSERT INTO questions_v2 (qid, voter, suite, task, section, left_clip, right_clip, left_author, right_author, kind, issued_at) " +
    "VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)"
  ).bind(
    qid, voter.id, undone.suite, undone.task, undone.section,
    undone.left_clip, undone.right_clip, undone.left_author, undone.right_author,
    undone.kind, Date.now()
  ).run();
  return json(200, {
    ok: true,
    reask: {
      qid,
      left: undone.left_clip,
      right: undone.right_clip,
      title: meta ? meta.title : "",
      venue: meta ? meta.venue : "",
      seconds: meta ? meta.seconds : 15,
    },
  });
}

// --- Question selection with sentinel + check + repeat anti-troll probes ---------------------------------------------

let cached = new Map();
async function pool(env, suite = activeSuite(env), votePool = "main") {
  const hidden = hiddenModels(env);
  const hiddenKey = [...hidden].sort().join(",");
  const cacheKey = `${suite}|${votePool}|${hiddenKey}`;
  const hit = cached && cached.get(cacheKey);
  if (hit && Date.now() - hit.at < 60_000) return hit;
  const [clips, weights] = await env.DB.batch([
    env.DB.prepare("SELECT name, task, section, section_label, author, title, venue, seconds, is_sentinel FROM clips_v2 WHERE uploaded = 1 AND suite = ?").bind(suite),
    env.DB.prepare("SELECT a, b, weight, winner FROM weights_v2"),
  ]);
  const spots = new Map();
  for (const c of clips.results) {
    if (!c.is_sentinel) {
      if (hidden.has(c.author)) continue;
      if (suite === "v6") {
        if (votePool === "openai" && !OPENAI_ABLATION_MODELS.has(c.author)) continue;
        if (votePool !== "openai" && MAIN_HIDDEN_V6.has(c.author)) continue;
      }
    }
    const at = c.task + "|" + c.section;
    if (!spots.has(at)) {
      spots.set(at, { task: c.task, section: c.section, title: c.title, venue: c.venue, seconds: c.seconds, by: {}, sentinel: null });
    }
    if (c.is_sentinel) {
      spots.get(at).sentinel = { author: c.author, name: c.name };
    } else {
      spots.get(at).by[c.author] = c.name;
    }
  }
  const shared = new Map();
  const sentinelSpots = [];
  for (const s of spots.values()) {
    const authors = Object.keys(s.by).sort();
    if (s.sentinel && authors.length) sentinelSpots.push(s);
    for (let i = 0; i < authors.length; i++) {
      for (let j = i + 1; j < authors.length; j++) {
        const k = authors[i] + "|" + authors[j];
        if (!shared.has(k)) shared.set(k, []);
        shared.get(k).push(s);
      }
    }
  }
  const w = new Map(weights.results.map(x => [x.a + "|" + x.b, x]));
  const entry = { at: Date.now(), suite, votePool, hiddenKey, shared, sentinelSpots, weights: w };
  if (!cached) cached = new Map();
  cached.set(cacheKey, entry);
  return entry;
}

async function question(env, voter, suite = activeSuite(env), votePool = "main") {
  const { shared, sentinelSpots, weights } = await pool(env, suite, votePool);
  if (!shared.size) return null;
  const mine = (await env.DB.prepare(
    "SELECT task, section, left_clip, right_clip, left_author, right_author, a, b, choice, kind FROM votes_v2 WHERE voter = ? AND undone = 0 AND suite = ? ORDER BY id"
  ).bind(voter.id, suite).all()).results;

  const taskVenue = new Map();
  const allTasks = new Set();
  const allVenues = new Set();
  for (const list of shared.values()) {
    for (const s of list) {
      allTasks.add(s.task);
      if (s.venue) {
        taskVenue.set(s.task, s.venue);
        allVenues.add(s.venue);
      }
    }
  }

  const judged = new Map();
  const seenSent = new Set();
  const voterTaskCount = new Map();
  const voterSpotCount = new Map();
  const lastSeenAt = new Map();
  const lastSpotSeenAt = new Map();
  const lastVenueAt = new Map();
  for (let i = 0; i < mine.length; i++) {
    const v = mine[i];
    const k = v.a + "|" + v.b;
    if (!judged.has(k)) judged.set(k, new Set());
    judged.get(k).add(v.task + "|" + v.section);
    if (v.kind === "sentinel") seenSent.add(v.task + "|" + v.section);
    voterTaskCount.set(v.task, (voterTaskCount.get(v.task) || 0) + 1);
    const sk = v.task + "|" + v.section;
    voterSpotCount.set(sk, (voterSpotCount.get(sk) || 0) + 1);
    lastSeenAt.set(v.task, i);
    lastSpotSeenAt.set(sk, i);
    const vn = taskVenue.get(v.task);
    if (vn) lastVenueAt.set(vn, i);
  }
  const cooldown = Math.min(20, Math.max(8, Math.floor(allTasks.size / 3)));
  const venueCooldown = Math.min(6, Math.max(2, Math.floor(allVenues.size / 4)));
  const isRecent = task => lastSeenAt.has(task) && (mine.length - lastSeenAt.get(task)) <= cooldown;
  const isRecentVenue = venue => Boolean(venue) && lastVenueAt.has(venue) && (mine.length - lastVenueAt.get(venue)) <= venueCooldown;
  const fresh = k => shared.get(k).filter(s => !(judged.get(k) || new Set()).has(s.task + "|" + s.section));
  const freshCool = k => fresh(k).filter(s => !isRecent(s.task));
  const freshCoolVenue = k => freshCool(k).filter(s => !isRecentVenue(s.venue));
  const freshUnseen = k => freshCool(k).filter(s => (voterTaskCount.get(s.task) || 0) === 0);
  const freshUnseenVenue = k => freshUnseen(k).filter(s => !isRecentVenue(s.venue));
  const allKeys = [...shared.keys()];
  const open = allKeys.filter(k => fresh(k).length);
  const openCool = allKeys.filter(k => freshCool(k).length);
  const openCoolVenue = allKeys.filter(k => freshCoolVenue(k).length);
  const openUnseen = allKeys.filter(k => freshUnseen(k).length);
  const openUnseenVenue = allKeys.filter(k => freshUnseenVenue(k).length);
  const recycleCool = allKeys.filter(k => shared.get(k).some(s => !isRecent(s.task)));
  const recycleCoolVenue = allKeys.filter(k => shared.get(k).some(s => !isRecent(s.task) && !isRecentVenue(s.venue)));
  const roll = Math.random();

  // Trusted or well-calibrated voters get mostly fresh pairings instead of frequent anti-troll probes.
  const established = voter.trust_label === "trusted" || mine.length >= 30;
  const sentRate = (mine.length < 8 && !established)
    ? 0.12
    : (established ? 0.015 : Number(env.SENTINEL || 0.05));
  if (sentinelSpots.length && roll < sentRate) {
    const rankSent = s => [
      isRecent(s.task) ? 1 : 0,
      isRecentVenue(s.venue) ? 1 : 0,
      seenSent.has(s.task + "|" + s.section) ? 1 : 0,
      voterTaskCount.get(s.task) || 0,
      voterSpotCount.get(s.task + "|" + s.section) || 0,
      lastSeenAt.has(s.task) ? lastSeenAt.get(s.task) : -1,
      Math.random(),
    ];
    const pickSpot = sentinelSpots
      .map(s => ({ s, r: rankSent(s) }))
      .sort((x, y) => compare(x.r, y.r))[0].s;
    const realAuthors = Object.keys(pickSpot.by);
    const real = realAuthors[Math.floor(Math.random() * realAuthors.length)];
    return askClips(env, voter, suite, pickSpot.by[real], real, pickSpot.sentinel.name, pickSpot.sentinel.author, pickSpot, "sentinel");
  }

  // 2) Flipped repeat consistency probe (same pair answered >= 12 votes ago, not recently heard, never repeated twice!)
  const repRate = established ? 0.025 : Number(env.REPEAT || 0.10);
  if (roll < sentRate + repRate && mine.length >= 12) {
    const repeatedKeys = new Set(mine.filter(v => v.kind === "repeat").map(v => `${v.task}|${v.section}|${v.a}|${v.b}`));
    const old = mine.slice(0, -12).filter(v =>
      v.kind === "normal" && (v.choice === "left" || v.choice === "right") && !isRecent(v.task) &&
      !isRecentVenue(taskVenue.get(v.task)) &&
      !repeatedKeys.has(`${v.task}|${v.section}|${v.a}|${v.b}`) &&
      (shared.get(v.a + "|" + v.b) || []).some(s => s.task === v.task && s.section === v.section)
    );
    if (old.length) {
      const v = old[Math.floor(Math.random() * old.length)];
      const spot = shared.get(v.a + "|" + v.b).find(s => s.task === v.task && s.section === v.section);
      // Flip sides explicitly!
      return askClips(env, voter, suite, v.right_clip, v.right_author, v.left_clip, v.left_author, spot, "repeat", false);
    }
  }

  // 3) Settled check pair (prefer outside song & venue cooldown so check pairs never repeat a recent song)
  const chkRate = established ? 0.04 : Number(env.CHECK || 0.10);
  const checkBase = openCoolVenue.length ? openCoolVenue : (openCool.length ? openCool : open);
  const settled = checkBase.filter(k => weights.get(k) && weights.get(k).winner);
  let k;
  let kind = "normal";
  if (roll < sentRate + repRate + chkRate && settled.length) {
    k = settled[Math.floor(Math.random() * settled.length)];
    kind = "check";
  } else {
    const known = [...weights.values()].map(x => x.weight);
    const fallback = known.length ? Math.max(...known) : 1;
    const recycling = !open.length;
    const poolKeys = openUnseenVenue.length ? openUnseenVenue
      : (openUnseen.length ? openUnseen
      : (openCoolVenue.length ? openCoolVenue
      : (openCool.length ? openCool
      : (open.length ? open
      : (recycleCoolVenue.length ? recycleCoolVenue
      : (recycleCool.length ? recycleCool : allKeys))))));
    // Temper Fisher weights so high-uncertainty pairs still get priority without hammering the same 1-2 matchups.
    const gamma = recycling ? 0.35 : 0.7;
    k = drawWeighted(poolKeys, key => {
      const raw = weights.has(key) ? weights.get(key).weight : fallback;
      return Math.pow(Math.max(raw, 1e-6), gamma);
    });
  }

  const [a, b] = k.split("|");
  const coolVenueOpts = freshCoolVenue(k);
  const coolOpts = freshCool(k);
  const freshOpts = fresh(k);
  let options = coolVenueOpts.length ? coolVenueOpts
    : (coolOpts.length ? coolOpts
    : (freshOpts.length ? freshOpts
    : shared.get(k).filter(s => !isRecent(s.task) && !isRecentVenue(s.venue))));
  if (!options.length) {
    const recCool = shared.get(k).filter(s => !isRecent(s.task));
    options = recCool.length ? recCool : shared.get(k);
  }
  const counts = (await env.DB.prepare(
    "SELECT task, section, count(*) AS n FROM votes_v2 WHERE a = ? AND b = ? AND undone = 0 AND suite = ? GROUP BY task, section"
  ).bind(a, b, suite).all()).results;
  const perSpot = new Map(counts.map(c => [c.task + "|" + c.section, c.n]));
  const perTask = new Map();
  for (const c of counts) perTask.set(c.task, (perTask.get(c.task) || 0) + c.n);
  // Rotate cleanly through least-recently-seen songs, venues, and sections (never sticking on one clip).
  const rank = s => {
    const sk = s.task + "|" + s.section;
    return [
      isRecent(s.task) ? 1 : 0,
      isRecentVenue(s.venue) ? 1 : 0,
      voterSpotCount.get(sk) || 0,
      voterTaskCount.get(s.task) || 0,
      lastSpotSeenAt.has(sk) ? lastSpotSeenAt.get(sk) : -1,
      lastSeenAt.has(s.task) ? lastSeenAt.get(s.task) : -1,
      lastVenueAt.has(s.venue) ? lastVenueAt.get(s.venue) : -1,
      perTask.get(s.task) || 0,
      perSpot.get(sk) || 0,
      Math.random(),
    ];
  };
  options = options.map(s => ({ s, r: rank(s) })).sort((x, y) => compare(x.r, y.r));
  const spot = options[0].s;
  return askClips(env, voter, suite, spot.by[a], a, spot.by[b], b, spot, kind);
}

async function askClips(env, voter, suite, clip1, author1, clip2, author2, spot, kind, shuffle = true) {
  const flip = shuffle && Math.random() >= 0.5;
  const left = flip ? clip2 : clip1;
  const right = flip ? clip1 : clip2;
  const leftAuthor = flip ? author2 : author1;
  const rightAuthor = flip ? author1 : author2;
  const qid = randomHex(16);
  await env.DB.prepare(
    "INSERT INTO questions_v2 (qid, voter, suite, task, section, left_clip, right_clip, left_author, right_author, kind, issued_at) " +
    "VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)"
  ).bind(qid, voter.id, suite, spot.task, spot.section, left, right, leftAuthor, rightAuthor, kind, Date.now()).run();
  return {
    qid,
    left,
    right,
    title: spot.title,
    venue: spot.venue,
    seconds: spot.seconds,
  };
}

function drawWeighted(keys, weight) {
  const ws = keys.map(k => Math.max(weight(k), 0));
  let x = Math.random() * ws.reduce((s, w) => s + w, 0);
  for (let i = 0; i < keys.length; i++) if ((x -= ws[i]) < 0) return keys[i];
  return keys[keys.length - 1];
}
function compare(x, y) {
  for (let i = 0; i < x.length; i++) if (x[i] !== y[i]) return x[i] < y[i] ? -1 : 1;
  return 0;
}

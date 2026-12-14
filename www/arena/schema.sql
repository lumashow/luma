-- Luma Arena v2 D1 schema (open public voting + silent anti-troll telemetry + effort-tracked leaderboard).
-- Every statement is idempotent so re-applying is safe.

CREATE TABLE IF NOT EXISTS clips_v2 (
  name TEXT PRIMARY KEY,              -- 20 hex; R2 key is "v2/<name>.mp4"
  suite TEXT NOT NULL DEFAULT 'v4',   -- arena suite / generation (e.g. "v4", "v5")
  task TEXT NOT NULL,
  section INTEGER NOT NULL,
  section_label TEXT NOT NULL DEFAULT '',
  author TEXT NOT NULL,               -- canonical key e.g. "claude-opus-5-5 · medium" (never sent to browser)
  model_id TEXT NOT NULL,             -- e.g. "claude-opus-5-5"
  effort TEXT NOT NULL DEFAULT '',    -- e.g. "medium", "high", ""
  title TEXT NOT NULL,
  venue TEXT NOT NULL,
  seconds REAL NOT NULL,
  is_sentinel INTEGER NOT NULL DEFAULT 0,
  uploaded INTEGER NOT NULL DEFAULT 0,
  UNIQUE (suite, task, section, author)
);
CREATE INDEX IF NOT EXISTS clips_v2_suite_task_sec ON clips_v2 (suite, task, section, uploaded);

-- Voters: open public anonymous tokens (minted automatically) or invited tokens.
CREATE TABLE IF NOT EXISTS voters_v2 (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  token TEXT NOT NULL UNIQUE,
  kind TEXT NOT NULL DEFAULT 'public' CHECK (kind IN ('public', 'invite')),
  name TEXT NOT NULL DEFAULT '',
  ip_hash TEXT NOT NULL DEFAULT '',
  asn TEXT NOT NULL DEFAULT '',
  country TEXT NOT NULL DEFAULT '',
  ua_hash TEXT NOT NULL DEFAULT '',
  created TEXT NOT NULL,
  last_seen TEXT NOT NULL,
  active INTEGER NOT NULL DEFAULT 1,
  trust_score REAL NOT NULL DEFAULT 0.5,
  trust_label TEXT NOT NULL DEFAULT 'new'
);
CREATE INDEX IF NOT EXISTS voters_v2_ip_created ON voters_v2 (ip_hash, created);

-- Append-only votes with watch-time & anti-troll telemetry.
CREATE TABLE IF NOT EXISTS votes_v2 (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  voter INTEGER NOT NULL REFERENCES voters_v2 (id),
  task TEXT NOT NULL,
  section INTEGER NOT NULL,
  left_clip TEXT NOT NULL,
  right_clip TEXT NOT NULL,
  left_author TEXT NOT NULL,
  right_author TEXT NOT NULL,
  a TEXT NOT NULL,                    -- sorted: a < b
  b TEXT NOT NULL,
  choice TEXT NOT NULL CHECK (choice IN ('left', 'right', 'tie', 'bad')),
  kind TEXT NOT NULL DEFAULT 'normal' CHECK (kind IN ('normal', 'check', 'repeat', 'sentinel')),
  watch_ms INTEGER NOT NULL DEFAULT 0,
  sound_on INTEGER NOT NULL DEFAULT 0,
  ip_hash TEXT NOT NULL DEFAULT '',
  at TEXT NOT NULL,
  undone INTEGER NOT NULL DEFAULT 0,
  suite TEXT NOT NULL DEFAULT 'v4'
);
CREATE INDEX IF NOT EXISTS votes_v2_by_voter ON votes_v2 (voter, id);
CREATE INDEX IF NOT EXISTS votes_v2_by_pairing ON votes_v2 (a, b, task, section);
CREATE INDEX IF NOT EXISTS votes_v2_by_ip ON votes_v2 (ip_hash, at);
CREATE INDEX IF NOT EXISTS votes_v2_by_suite ON votes_v2 (suite, undone, id);

-- Server-issued single-use voting prompts (opaque qid, server-measured watch time, no kind leak).
CREATE TABLE IF NOT EXISTS questions_v2 (
  qid TEXT PRIMARY KEY,
  voter INTEGER NOT NULL REFERENCES voters_v2 (id),
  suite TEXT NOT NULL,
  task TEXT NOT NULL,
  section INTEGER NOT NULL,
  left_clip TEXT NOT NULL,
  right_clip TEXT NOT NULL,
  left_author TEXT NOT NULL,
  right_author TEXT NOT NULL,
  kind TEXT NOT NULL CHECK (kind IN ('normal', 'check', 'repeat', 'sentinel')),
  issued_at INTEGER NOT NULL,
  used INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS questions_v2_voter ON questions_v2 (voter, issued_at);
CREATE INDEX IF NOT EXISTS questions_v2_issued ON questions_v2 (issued_at);

-- Pair sampling weights & settled check winners (written by sync.py push-weights).
CREATE TABLE IF NOT EXISTS weights_v2 (
  a TEXT NOT NULL,
  b TEXT NOT NULL,
  weight REAL NOT NULL,
  winner TEXT,
  PRIMARY KEY (a, b)
);

-- Public leaderboard standings (written per suite by recompute.js / sync.py push-standings).
-- Each (suite, model_id, effort) is its own ranked row!
CREATE TABLE IF NOT EXISTS standings_v2 (
  suite TEXT NOT NULL DEFAULT 'v5',
  model TEXT NOT NULL,                -- canonical author key e.g. "claude-opus-5-5 · medium"
  name TEXT NOT NULL,                 -- clean display name e.g. "Claude Opus 5.5"
  maker TEXT NOT NULL,                -- e.g. "Anthropic", "OpenAI", "Google", "Luma"
  effort TEXT NOT NULL DEFAULT '',    -- e.g. "medium", "high", "local"
  note TEXT NOT NULL DEFAULT '',
  rating INTEGER NOT NULL,
  low INTEGER NOT NULL,
  high INTEGER NOT NULL,
  won INTEGER NOT NULL,
  lost INTEGER NOT NULL,
  same INTEGER NOT NULL,
  bad INTEGER NOT NULL,
  tasks INTEGER NOT NULL,
  PRIMARY KEY (suite, model)
);

CREATE TABLE IF NOT EXISTS head_to_head_v2 (
  suite TEXT NOT NULL DEFAULT 'v5',
  a TEXT NOT NULL,
  b TEXT NOT NULL,
  a_points REAL NOT NULL,
  b_points REAL NOT NULL,
  tasks_judged INTEGER NOT NULL,
  tasks_shared INTEGER NOT NULL,
  PRIMARY KEY (suite, a, b)
);

CREATE TABLE IF NOT EXISTS published_v2 (
  suite TEXT NOT NULL DEFAULT 'v5',
  key TEXT NOT NULL,
  value TEXT NOT NULL,
  PRIMARY KEY (suite, key)
);

CREATE TABLE IF NOT EXISTS featured_v2 (
  position INTEGER PRIMARY KEY,
  left_clip TEXT NOT NULL,
  right_clip TEXT NOT NULL
);

-- Per-model generation timing, token usage, and estimated API cost per track (written by sync.py load-stats).
CREATE TABLE IF NOT EXISTS model_stats_v2 (
  suite TEXT NOT NULL DEFAULT 'v4',
  model TEXT NOT NULL,
  avg_seconds REAL NOT NULL DEFAULT 0,
  avg_cost_usd REAL,
  avg_input_tokens INTEGER NOT NULL DEFAULT 0,
  avg_cache_read_tokens INTEGER NOT NULL DEFAULT 0,
  avg_cache_write_tokens INTEGER NOT NULL DEFAULT 0,
  avg_output_tokens INTEGER NOT NULL DEFAULT 0,
  avg_steps REAL NOT NULL DEFAULT 0,
  runs INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY (suite, model)
);

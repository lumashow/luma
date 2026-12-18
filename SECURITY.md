# Security

Please report a vulnerability privately, not in a public issue: use
[Report a vulnerability](https://github.com/lumashow/luma/security/advisories/new)
on this repository.

Say what you found, how to reproduce it and which version or commit it
affects. You will get a reply within a week.

In scope: the app, its updater and release scripts, the sync rules and
database policies under `supabase/` and `deploy/`, and the agent's Python
runtime (`backend/src/agent_execution`).

Agent Python runs with your account permissions. It can read and change local
files, run installed programs and access the network. This also applies to
clients connected through the Luma CLI's MCP server.

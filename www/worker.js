// The widget issues short-lived invites without naming a member. Keep the
// invite out of installed builds and ask Discord for the current one.
const widget = "https://discord.com/api/guilds/1583763307439849562/widget.json";

const worker = {
  async fetch(request, env) {
    const { pathname } = new URL(request.url);
    if (pathname !== "/discord" && pathname !== "/discord/") {
      return env.ASSETS.fetch(request);
    }
    if (request.method !== "GET" && request.method !== "HEAD") {
      return new Response(null, { status: 405, headers: { Allow: "GET, HEAD" } });
    }

    const headers = { "Cache-Control": "no-store" };
    try {
      // Discord caches the public widget at the edge. Let it rotate the invite.
      const response = await fetch(widget, {
        headers: { "User-Agent": "DiscordBot (https://luma.show, 1.0)" },
        signal: AbortSignal.timeout(5000),
      });
      if (response.ok) {
        const { instant_invite: invite } = await response.json();
        if (typeof invite === "string" && /^https:\/\/(?:discord\.com\/invite|discord\.gg)\/[\w-]+$/.test(invite)) {
          return new Response(null, { status: 302, headers: { ...headers, Location: invite } });
        }
      }
    } catch {
      // An unavailable widget and one with no invite have the same recovery.
    }
    return new Response("The Luma Discord invite is unavailable. Please try again later.", {
      status: 503,
      headers,
    });
  },
};

export default worker;

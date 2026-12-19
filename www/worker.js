// The widget issues short-lived invites without naming a member. Keep the
// invite out of installed builds and ask Discord for the current one.
const widget = "https://discord.com/api/guilds/1583763307439849562/widget.json";

// A cold widget request can fail while the next one succeeds. Share one
// deadline and leave rate limits and explicit refusals alone.
async function currentInvite() {
  const signal = AbortSignal.timeout(5000);
  for (let attempt = 0; attempt < 2 && !signal.aborted; attempt++) {
    try {
      const response = await fetch(widget, {
        headers: { "User-Agent": "DiscordBot (https://luma.show, 1.0)" },
        signal,
      });
      if (response.ok) return (await response.json()).instant_invite;
      console.warn("Discord widget returned", response.status);
      response.body?.cancel();
      if (response.status < 500 || response.headers.has("Retry-After")) break;
    } catch (error) {
      console.warn("Discord widget request failed", error.name);
    }
  }
}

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
    const invite = await currentInvite();
    if (typeof invite === "string" && /^https:\/\/(?:discord\.com\/invite|discord\.gg)\/[\w-]+$/.test(invite)) {
      return new Response(null, { status: 302, headers: { ...headers, Location: invite } });
    }
    return new Response("The Luma Discord invite is unavailable. Please try again later.", {
      status: 503,
      headers,
    });
  },
};

export default worker;

// Discord's widget issues short-lived invites without naming a member.
// Request it from the visitor's browser to avoid intermittent failures on the Worker.
const widget = "https://discord.com/api/guilds/1583763307439849562/widget.json";

export async function currentInvite() {
  try {
    const response = await fetch(widget, {
      credentials: "omit",
      referrerPolicy: "no-referrer",
      signal: AbortSignal.timeout(5000),
    });
    if (!response.ok) return null;
    const { instant_invite: url } = await response.json();
    return typeof url === "string" && /^https:\/\/(?:discord\.com\/invite|discord\.gg)\/[\w-]+$/.test(url)
      ? url
      : null;
  } catch {
    return null;
  }
}

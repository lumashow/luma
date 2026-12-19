import { afterEach, expect, test } from "bun:test";
import { currentInvite } from "./public/discord-invite";

const original = globalThis.fetch;
afterEach(() => { globalThis.fetch = original; });

test("each visit uses the widget's current invite", async () => {
  for (const url of ["https://discord.com/invite/first", "https://discord.gg/next"]) {
    globalThis.fetch = async () => Response.json({ instant_invite: url });
    expect(await currentInvite()).toBe(url);
  }
});

test("an unavailable widget or invalid destination never redirects", async () => {
  for (const fetch of [
    async () => { throw new Error("offline"); },
    async () => new Response(null, { status: 429 }),
    async () => new Response("not JSON"),
    async () => Response.json({ instant_invite: null }),
    async () => Response.json({ instant_invite: "https://discord.gg.example.org/test" }),
    async () => Response.json({ instant_invite: "https://discord.com/invite/../other" }),
  ]) {
    globalThis.fetch = fetch;
    expect(await currentInvite()).toBeNull();
  }
});

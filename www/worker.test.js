import { afterEach, expect, test } from "bun:test";
import worker from "./worker";

const original = globalThis.fetch;
afterEach(() => { globalThis.fetch = original; });

function visit(path, method = "GET") {
  return worker.fetch(new Request("https://luma.show" + path, { method }), {
    ASSETS: { fetch: () => new Response("Site", { status: 404 }) },
  });
}

test("the next visit follows the current widget invite", async () => {
  for (const [path, method, link] of [
    ["/discord?invite=ignored", "GET", "https://discord.com/invite/first"],
    ["/discord/", "HEAD", "https://discord.gg/next"],
  ]) {
    globalThis.fetch = async () => Response.json({ instant_invite: link });
    const result = await visit(path, method);
    expect(result.status).toBe(302);
    expect(result.headers.get("Location")).toBe(link);
    expect(result.headers.get("Cache-Control")).toBe("no-store");
  }
});

test("an unavailable widget or invalid destination never redirects", async () => {
  for (const fetch of [
    async () => { throw new Error("offline"); },
    async () => new Response(null, { status: 429 }),
    async () => new Response("not JSON"),
    async () => Response.json({ instant_invite: null }),
    async () => Response.json({ instant_invite: "https://discord.gg.example.org/test" }),
  ]) {
    globalThis.fetch = fetch;
    const result = await visit("/discord");
    expect(result.status).toBe(503);
    expect(result.headers.has("Location")).toBe(false);
  }
});

test("only invite visits reach Discord", async () => {
  globalThis.fetch = async () => { throw new Error("unexpected fetch"); };
  expect((await visit("/discord", "POST")).status).toBe(405);
  expect(await (await visit("/discord/other")).text()).toBe("Site");
});

test("a temporary widget failure recovers on the same visit", async () => {
  for (const first of [
    () => { throw new Error("connection lost"); },
    () => new Response(null, { status: 502 }),
  ]) {
    const link = "https://discord.com/invite/current";
    const replies = [first, () => Response.json({ instant_invite: link })];
    globalThis.fetch = async () => replies.shift()();
    const result = await visit("/discord");
    expect(result.headers.get("Location")).toBe(link);
  }
});

test("a disabled widget or rate limit stops the visit", async () => {
  for (const failure of [
    new Response(null, { status: 403 }),
    new Response(null, { status: 429 }),
    new Response(null, { status: 503, headers: { "Retry-After": "60" } }),
  ]) {
    const replies = [failure, Response.json({ instant_invite: "https://discord.gg/unused" })];
    globalThis.fetch = async () => replies.shift();
    expect((await visit("/discord")).status).toBe(503);
  }
});

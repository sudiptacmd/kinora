import { env } from "cloudflare:workers";
import { describe, expect, it } from "vitest";
import { handle, MAX_TICKET_CHARS, normalizeCode, type Env, type Limiter } from "../src/index";

const TICKET = "kinora1-" + "abcdefghijklmnopqrstuvwxyz234567".repeat(4);
const TICKET2 = "kinora1-" + "zyxwvu234567".repeat(5);

// The simulated limiter is real (20 writes/min); lift it so functional tests are not throttled.
const allow: Limiter = { limit: async () => ({ success: true }) };
const open = { ...(env as unknown as Env), LOOKUP_LIMITER: allow, WRITE_LIMITER: allow } as Env;

function call(method: string, path: string, init: { body?: unknown; token?: string; e?: Env; ip?: string } = {}) {
  const headers: Record<string, string> = { "cf-connecting-ip": init.ip ?? "1.2.3.4" };
  if (init.token) headers.authorization = `Bearer ${init.token}`;
  const request = new Request(`https://r.test${path}`, {
    method,
    headers,
    body: init.body === undefined ? undefined : typeof init.body === "string" ? init.body : JSON.stringify(init.body),
  });
  return handle(request, init.e ?? open);
}

async function publish(ticket = TICKET) {
  const res = await call("POST", "/v1/rooms", { body: { ticket } });
  expect(res.status).toBe(201);
  return (await res.json()) as { code: string; token: string; expires_at: number };
}

describe("code normalization", () => {
  it("accepts case, dash and spaces", () => {
    expect(normalizeCode("abcd1234")).toBe("ABCD1234");
    expect(normalizeCode("ABCD-1234")).toBe("ABCD1234");
    expect(normalizeCode(" ab cd-12 34 ")).toBe("ABCD1234");
  });
  it("rejects bad codes", () => {
    for (const bad of ["", "ABCD123", "ABCD12345", "GHIJ1234", "ABCD-12-34-5"]) expect(normalizeCode(bad)).toBeNull();
  });
});

describe("rooms", () => {
  it("publishes, resolves with any spelling, refreshes and deletes", async () => {
    const room = await publish();
    expect(room.code).toMatch(/^[0-9A-F]{8}$/);
    expect(room.expires_at).toBeGreaterThan(Date.now() / 1000 + 12 * 3600 - 60);

    const dashed = `${room.code.slice(0, 4)}-${room.code.slice(4)}`.toLowerCase();
    for (const spelling of [room.code, room.code.toLowerCase(), dashed]) {
      const res = await call("GET", `/v1/rooms/${spelling}`);
      expect(res.status).toBe(200);
      expect(await res.json()).toEqual({ ticket: TICKET });
    }

    const put = await call("PUT", `/v1/rooms/${room.code}`, { body: { ticket: TICKET2 }, token: room.token });
    expect(put.status).toBe(200);
    expect(await (await call("GET", `/v1/rooms/${room.code}`)).json()).toEqual({ ticket: TICKET2 });

    expect((await call("DELETE", `/v1/rooms/${room.code}`, { token: room.token })).status).toBe(204);
    expect((await call("GET", `/v1/rooms/${room.code}`)).status).toBe(404);
  });

  it("stores the room with a TTL and never the raw token", async () => {
    const room = await publish();
    const list = await open.ROOMS.list({ prefix: `room:${room.code}` });
    expect(list.keys[0].expiration).toBeGreaterThan(Date.now() / 1000 + 11 * 3600);
    expect(await open.ROOMS.get(`room:${room.code}`)).not.toContain(room.token);
  });

  it("requires the right token to change or remove a room", async () => {
    const room = await publish();
    const other = await publish(TICKET2);
    expect((await call("PUT", `/v1/rooms/${room.code}`, { body: { ticket: TICKET2 } })).status).toBe(401);
    expect((await call("PUT", `/v1/rooms/${room.code}`, { body: { ticket: TICKET2 }, token: other.token })).status).toBe(403);
    expect((await call("DELETE", `/v1/rooms/${room.code}`, { token: other.token })).status).toBe(403);
    expect((await call("GET", `/v1/rooms/${room.code}`)).status).toBe(200);
    expect((await call("PUT", "/v1/rooms/00000000", { body: { ticket: TICKET }, token: room.token })).status).toBe(404);
  });

  it("rejects malformed tickets and bodies", async () => {
    for (const ticket of ["", "hello", "kinora1-ABC!", "kinora2-abc", "kinora1-" + "a".repeat(MAX_TICKET_CHARS), 5, null]) {
      expect((await call("POST", "/v1/rooms", { body: { ticket } })).status).toBe(400);
    }
    expect((await call("POST", "/v1/rooms", { body: "not json" })).status).toBe(400);
    expect((await call("POST", "/v1/rooms", { body: { ticket: TICKET, pad: "x".repeat(20_000) } })).status).toBe(413);
    expect((await call("GET", "/v1/rooms/zzzz")).status).toBe(404);
    expect((await call("GET", "/nope")).status).toBe(404);
  });

  it("issues distinct codes", async () => {
    const codes = new Set<string>();
    for (let i = 0; i < 20; i++) codes.add((await publish()).code);
    expect(codes.size).toBe(20);
  });
});

describe("rate limiting", () => {
  it("answers 429 once the limiter refuses, per IP key", async () => {
    const seen: string[] = [];
    let left = 2;
    const limiter: Limiter = {
      async limit({ key }) {
        seen.push(key);
        return { success: left-- > 0 };
      },
    };
    const e = { ...open, LOOKUP_LIMITER: limiter };
    const statuses: number[] = [];
    for (let i = 0; i < 4; i++) statuses.push((await call("GET", "/v1/rooms/AAAAAAAA", { e, ip: "9.9.9.9" })).status);
    expect(statuses).toEqual([404, 404, 429, 429]);
    expect(new Set(seen)).toEqual(new Set(["9.9.9.9"]));
  });
});

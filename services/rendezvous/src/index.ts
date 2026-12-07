// Kinora rendezvous: maps an 8-hex room code to a Watch Together ticket.
//
// A code is a convenience, not a secret: the host still approves every guest. Tickets are never logged.

export interface Limiter {
  limit(options: { key: string }): Promise<{ success: boolean }>;
}

export interface Env {
  ROOMS: KVNamespace;
  /** Per-IP limiter for GET (lookups). Optional so a missing binding degrades instead of breaking. */
  LOOKUP_LIMITER?: Limiter;
  /** Per-IP limiter for POST/PUT/DELETE. */
  WRITE_LIMITER?: Limiter;
}

export const TTL_SECONDS = 12 * 60 * 60;
/** 4096 ticket bytes encode to at most 6554 base32 characters. */
export const MAX_TICKET_CHARS = 8200;
export const MAX_BODY_BYTES = 9 * 1024;
const CODE_RETRIES = 8;
const TICKET_RE = /^kinora1-?[a-z2-7]+$/;
const CODE_RE = /^[0-9A-F]{8}$/;

interface Stored {
  ticket: string;
  /** SHA-256 (hex) of the host token. The token itself is never stored. */
  tokenHash: string;
}

const HEADERS = {
  "content-type": "application/json",
  "cache-control": "no-store",
  "x-content-type-options": "nosniff",
};

function json(status: number, body: unknown, extra: Record<string, string> = {}): Response {
  return new Response(JSON.stringify(body), { status, headers: { ...HEADERS, ...extra } });
}

const error = (status: number, message: string, extra?: Record<string, string>) =>
  json(status, { error: message }, extra);

/** Normalize `abcd-1234`, `ABCD 1234` and `abcd1234` to `ABCD1234`; null if malformed. */
export function normalizeCode(raw: string): string | null {
  const code = raw.replace(/[\s-]/g, "").toUpperCase();
  return CODE_RE.test(code) ? code : null;
}

export function normalizeTicket(raw: unknown): string | null {
  if (typeof raw !== "string") return null;
  const ticket = raw.trim().toLowerCase();
  if (ticket.length > MAX_TICKET_CHARS || !TICKET_RE.test(ticket)) return null;
  return ticket;
}

function randomCode(): string {
  const bytes = crypto.getRandomValues(new Uint8Array(4));
  return Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join("").toUpperCase();
}

function randomToken(): string {
  const bytes = crypto.getRandomValues(new Uint8Array(32));
  let text = "";
  for (const b of bytes) text += String.fromCharCode(b);
  return btoa(text).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}

async function sha256Hex(text: string): Promise<string> {
  const digest = await crypto.subtle.digest("SHA-256", new TextEncoder().encode(text));
  return Array.from(new Uint8Array(digest), (b) => b.toString(16).padStart(2, "0")).join("");
}

/** Both inputs are fixed-length hex digests, so a plain XOR fold is constant time for our use. */
function sameDigest(a: string, b: string): boolean {
  if (a.length !== b.length) return false;
  let diff = 0;
  for (let i = 0; i < a.length; i++) diff |= a.charCodeAt(i) ^ b.charCodeAt(i);
  return diff === 0;
}

async function readBody(request: Request): Promise<{ ticket?: unknown } | Response> {
  const declared = Number(request.headers.get("content-length") ?? "0");
  if (declared > MAX_BODY_BYTES) return error(413, "body too large");
  if (!request.body) return error(400, "missing body");
  const reader = request.body.getReader();
  const chunks: Uint8Array[] = [];
  let total = 0;
  for (;;) {
    const { done, value } = await reader.read();
    if (done) break;
    total += value.byteLength;
    if (total > MAX_BODY_BYTES) {
      await reader.cancel();
      return error(413, "body too large");
    }
    chunks.push(value);
  }
  const bytes = new Uint8Array(total);
  let at = 0;
  for (const chunk of chunks) {
    bytes.set(chunk, at);
    at += chunk.byteLength;
  }
  try {
    const parsed = JSON.parse(new TextDecoder().decode(bytes));
    return parsed && typeof parsed === "object" ? parsed : error(400, "invalid json");
  } catch {
    return error(400, "invalid json");
  }
}

function bearer(request: Request): string | null {
  const header = request.headers.get("authorization") ?? "";
  const match = /^Bearer ([A-Za-z0-9_-]{16,128})$/.exec(header);
  return match ? match[1] : null;
}

async function limited(limiter: Limiter | undefined, request: Request): Promise<boolean> {
  if (!limiter) return false; // fail open: wrangler.jsonc declares the bindings
  const ip = request.headers.get("cf-connecting-ip") ?? "unknown";
  try {
    return !(await limiter.limit({ key: ip })).success;
  } catch {
    return false;
  }
}

const expiresAt = () => Math.floor(Date.now() / 1000) + TTL_SECONDS;
const roomKey = (code: string) => `room:${code}`;

async function authorize(
  env: Env,
  request: Request,
  code: string,
): Promise<{ stored: Stored } | Response> {
  const raw = await env.ROOMS.get(roomKey(code));
  if (!raw) return error(404, "not found");
  const token = bearer(request);
  if (!token) return error(401, "token required", { "www-authenticate": "Bearer" });
  const stored = JSON.parse(raw) as Stored;
  if (!sameDigest(await sha256Hex(token), stored.tokenHash)) return error(403, "wrong token");
  return { stored };
}

export async function handle(request: Request, env: Env): Promise<Response> {
  const url = new URL(request.url);
  const path = url.pathname.replace(/\/+$/, "");
  const method = request.method;

  if (path === "/v1/rooms" && method === "POST") {
    if (await limited(env.WRITE_LIMITER, request)) return error(429, "slow down", { "retry-after": "60" });
    const body = await readBody(request);
    if (body instanceof Response) return body;
    const ticket = normalizeTicket(body.ticket);
    if (!ticket) return error(400, "invalid ticket");
    const token = randomToken();
    const tokenHash = await sha256Hex(token);
    for (let attempt = 0; attempt < CODE_RETRIES; attempt++) {
      const code = randomCode();
      if (await env.ROOMS.get(roomKey(code))) continue;
      await env.ROOMS.put(roomKey(code), JSON.stringify({ ticket, tokenHash } satisfies Stored), {
        expirationTtl: TTL_SECONDS,
      });
      return json(201, { code, token, expires_at: expiresAt() });
    }
    return error(503, "no free code, try again");
  }

  const match = /^\/v1\/rooms\/([^/]{1,32})$/.exec(path);
  if (!match) return error(404, "not found");
  const code = normalizeCode(decodeURIComponent(match[1]));

  if (method === "GET") {
    if (await limited(env.LOOKUP_LIMITER, request)) return error(429, "slow down", { "retry-after": "60" });
    if (!code) return error(404, "not found");
    const raw = await env.ROOMS.get(roomKey(code));
    if (!raw) return error(404, "not found");
    return json(200, { ticket: (JSON.parse(raw) as Stored).ticket });
  }

  if (method === "PUT" || method === "DELETE") {
    if (await limited(env.WRITE_LIMITER, request)) return error(429, "slow down", { "retry-after": "60" });
    if (!code) return error(404, "not found");
    if (method === "PUT") {
      const body = await readBody(request);
      if (body instanceof Response) return body;
      const ticket = normalizeTicket(body.ticket);
      if (!ticket) return error(400, "invalid ticket");
      const auth = await authorize(env, request, code);
      if (auth instanceof Response) return auth;
      await env.ROOMS.put(
        roomKey(code),
        JSON.stringify({ ticket, tokenHash: auth.stored.tokenHash } satisfies Stored),
        { expirationTtl: TTL_SECONDS },
      );
      return json(200, { expires_at: expiresAt() });
    }
    const auth = await authorize(env, request, code);
    if (auth instanceof Response) return auth;
    await env.ROOMS.delete(roomKey(code));
    return new Response(null, { status: 204, headers: HEADERS });
  }

  return error(405, "method not allowed", { allow: "GET, PUT, DELETE, POST" });
}

export default {
  fetch: (request: Request, env: Env) => handle(request, env),
} satisfies ExportedHandler<Env>;

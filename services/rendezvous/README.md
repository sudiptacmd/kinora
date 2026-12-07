# Kinora rendezvous

A tiny Cloudflare Worker that maps an 8-hex-digit room code (`ABCD-1234`) to a Watch Together
ticket (`kinora1-...`). The code is a convenience for typing. It is not a secret: the host still
approves every guest. Tickets are stored only in KV with a 12 h TTL and are never logged
(`observability` is off, the code does not call `console`).

## API

| Request | Body / header | Response |
|---|---|---|
| `POST /v1/rooms` | `{"ticket": "kinora1-..."}` | `201 {"code": "ABCD1234", "token": "...", "expires_at": <unix s>}` |
| `GET /v1/rooms/{code}` | none (`abcd1234`, `ABCD-1234` and spaces are accepted) | `200 {"ticket": "..."}` or `404` |
| `PUT /v1/rooms/{code}` | `{"ticket": "..."}`, `Authorization: Bearer <token>` | `200 {"expires_at": ...}`; refreshes ticket and TTL. `404` if expired, `401/403` bad token |
| `DELETE /v1/rooms/{code}` | `Authorization: Bearer <token>` | `204` |

Validation: ticket must match `kinora1-?[a-z2-7]+`, at most 8200 characters (the client's
`TICKET_BYTES` rule is 4096 bytes, which is at most 6554 base32 characters); request bodies are
capped at 9 KiB. Codes come from `crypto.getRandomValues`, with retries on collision. Only the
SHA-256 of the host token is stored.

## Abuse limits

Per-IP limits use the Workers **rate limiting binding** (`ratelimits` in `wrangler.jsonc`):
lookups 30/min, publish/refresh/delete 20/min. Why not KV or a Durable Object counter: KV writes
are limited to about one per second per key and are eventually consistent (a poor counter, and
each count would burn paid write quota); a Durable Object is exact but is extra infrastructure
for a service this small. The binding costs nothing, adds no storage and is fast. Its counters are
per Cloudflare location and approximate, which is fine here.

Guessing math: with R active rooms a random guess hits with probability R / 2^32. For R = 1000 and
30 guesses/min from one IP, that is about 43,000 guesses a day, a daily hit chance near 1%
per IP, and a hit only reveals a ticket for a room that still needs the host's approval. If the
service ever grows, widen the code or tighten the limit. The limiters fail open if the binding is
missing, so check that `wrangler deploy` reports both bindings.

Known caveat: KV is eventually consistent across locations (a brand new code can take up to about
60 s to be visible far from the host). The Kinora client retries a 404 a few times.

## Local development

```
npm install
npm test          # vitest in the Workers runtime (miniflare); no Cloudflare account needed
npm run typecheck
npm run dev       # wrangler dev, local KV
```

## Deploy (owner)

1. `npx wrangler login`
2. `npx wrangler kv namespace create ROOMS` and again with `--preview`; paste the ids into
   `wrangler.jsonc` (`id` and `preview_id`).
3. Pick unique `namespace_id` values for the two `ratelimits` entries if `1001`/`1002` clash with
   other Workers in your account.
4. `npx wrangler deploy`, then add a custom domain (for example `rendezvous.example.org`) in the
   dashboard or with a `routes` entry.
5. Put that URL in Kinora's config as `together_code_server` (desktop) and in
   `DEFAULT_CODE_SERVER` in `crates/kinora-together/src/code.rs` so releases use it.

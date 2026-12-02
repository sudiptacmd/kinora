# Kinora website — brief

Static marketing + docs site for Kinora, deployed to GitHub Pages at
**https://sudiptacmd.github.io/kinora/** (project site: every URL lives under `/kinora/`).

## Goals
1. Show what Kinora is and why it's good (fast, light, secure, beautiful, Watch Together), with visuals.
2. Be discoverable: excellent **SEO** (search engines), **AEO** (answer engines: featured snippets, voice,
   "People also ask") and **GEO** (generative engines: ChatGPT, Perplexity, Claude, Gemini, AI Overviews).
3. Zero runtime dependencies, fast (Lighthouse 95+ on all four categories), accessible (WCAG AA).

## Stack
- Plain hand-written static HTML + one CSS file + tiny optional vanilla JS (no framework, no build step,
  no external CDNs, no trackers, no cookies). Source in `website/`, published as-is.
- Self-host fonts: Manrope from `docs/design/comps/fonts/` (copy the woff2 needed, `font-display: swap`, preload).
- Images: copy comps from `docs/design/comps/*.png` and convert to WebP (keep a PNG fallback only for og:image).
  Use `cwebp` or Python Pillow if available; always set width/height, `loading="lazy"` below the fold,
  `fetchpriority="high"` for the hero image. Logo: `docs/design/assets/logo.svg` (uses currentColor).
- Visual identity: follow `docs/design/DESIGN.md`, `docs/design/comps/themes.css` (Midnight theme tokens) —
  dark, cinematic, few boxes/borders, gradient scrims. It must feel premium, not like a template.
- All internal links/asset paths relative or rooted at `/kinora/` — the site must work under that subpath.

## Pages (each with unique title ≤60 chars, meta description ≤155 chars, canonical, OG/Twitter tags, JSON-LD)
- `/` — hero (one-sentence definition: "Kinora is a free, open-source media player and photo viewer for Windows,
  macOS and Linux, written in Rust."), screenshots carousel/grid of layouts & themes, feature highlights,
  security (sandboxed decoder), Watch Together, comparison teaser, FAQ teaser, download CTA, GitHub star CTA.
- `/features/` — full feature list (playback, subtitles, photos, look & feel, Watch Together, security,
  keyboard shortcuts table).
- `/watch-together/` — how P2P streaming works (iroh, friend never downloads the whole file, approve/deny,
  chat, reactions), privacy notes, step-by-step HowTo.
- `/security/` — sandboxed decoder process (Landlock + seccomp on Linux; Windows/macOS policies per
  ARCHITECTURE §4), protocol whitelist, no telemetry, memory-safe Rust.
- `/download/` — platform cards (Windows/macOS/Linux) linking to
  https://github.com/sudiptacmd/kinora/releases/latest; be honest: v1.0.0 packages are being prepared, until
  then build from source (summarise `docs/BUILDING.md`, link to it on GitHub).
- `/compare/` — Kinora vs VLC vs mpv vs IINA vs MPC-HC: factual, fair table (license, platforms, language,
  sandboxed decoding, watch-together, photo viewer, subtitle search, HW decode). Only claims you can support;
  mark anything uncertain neutrally. No disparaging language.
- `/faq/` — 12–20 real questions people search ("Is Kinora free?", "Is Kinora safe?", "Does Kinora play MKV/HEVC/AV1?",
  "How is Kinora different from VLC?", "How do I watch a video together with a friend remotely?",
  "Does Kinora collect data?", "Which subtitle formats?", "Is there a mobile app?" (not yet; desktop first), …).
  Answer-first: first sentence answers directly in ≤40 words, then detail.
- `/404.html` — branded, links home.

## SEO / AEO / GEO checklist (all required)
- Semantic HTML5, one `<h1>` per page, logical heading order, descriptive alt text, `lang="en"`.
- `<link rel="canonical">` absolute URLs; `robots.txt` (allow all incl. GPTBot, ClaudeBot, PerplexityBot,
  Google-Extended, CCBot) pointing at `sitemap.xml`; `sitemap.xml` with all pages + lastmod.
- JSON-LD: `SoftwareApplication` (name, applicationCategory "MultimediaApplication", operatingSystem
  "Windows, macOS, Linux", offers price 0, license MPL-2.0 URL, softwareVersion 1.0.0, downloadUrl,
  screenshot, featureList, codeRepository via `sameAs`), `WebSite`, `Organization`/`Person` publisher
  (Sudipta Goswami; no email), `BreadcrumbList` on subpages, `FAQPage` on /faq/ (and home FAQ teaser),
  `HowTo` on /watch-together/ and /download/ (build from source).
- Open Graph + Twitter card with a 1200×630 `og-image.png` (compose one from the logo + cinema comp with Pillow).
- `favicon.svg`, `favicon.ico` (32px) and `apple-touch-icon.png` (180px), `site.webmanifest`, `theme-color`.
- **GEO**: `/llms.txt` (llmstxt.org format: H1, blockquote summary, sections with links to each page and to
  README/docs on GitHub) and `/llms-full.txt` (full plain-markdown content of every page, concatenated).
  Write crisp, quotable, fact-dense sentences with concrete numbers (e.g. cold start ~170 ms on Linux,
  formats, platforms). Consistent entity naming: always "Kinora", "open-source media player".
- Answer-first summaries ("TL;DR" box) at top of each subpage; definition sentence near top; lists and tables
  that answer engines can lift.
- Performance: inline critical CSS is optional; total home page weight < 500 KB; no render-blocking JS
  (`defer`); compressed WebP images.
- Accessibility: AA contrast, visible focus, skip link, reduced-motion respected, keyboard-usable carousel.
- `.nojekyll` file in `website/`.

## Facts source
Use only facts from `README.md`, `docs/PRD.md`, `docs/ARCHITECTURE.md`, `docs/PERF.md`, `CHANGELOG.md`,
`SECURITY.md`. Don't invent features, numbers, download counts, testimonials or ratings
(no `aggregateRating` in JSON-LD). Mobile is "later"; say so honestly.

## CI/CD
`.github/workflows/pages.yml`: on push to `main` touching `website/**` (or the workflow) + `workflow_dispatch`;
jobs: `check` (validate HTML with `html5validator` or `htmlhint`, check internal links with `lychee --offline`,
validate JSON-LD parses as JSON), then `deploy` using `actions/configure-pages`, `actions/upload-pages-artifact`
(path `website`), `actions/deploy-pages`. Permissions `pages: write`, `id-token: write`, `contents: read`;
`concurrency: pages`. Pin actions to major versions.

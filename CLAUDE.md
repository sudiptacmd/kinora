# Kinora — notes for Claude sessions

Start by reading `docs/HANDOFF.md` (current state, decisions, next steps), then `docs/PRD.md` and `docs/ARCHITECTURE.md`.
Update `docs/HANDOFF.md` (status + session log) before ending a session.

Rules:
- **Never add AI attribution** to commits, PRs or issues (no `Co-Authored-By: Claude`, no "Generated with Claude Code").
- Act as senior PM/orchestrator; delegate heavy implementation/design to Codex CLI
  (`codex exec -m gpt-6.2-sol --sandbox workspace-write -C <repo> "<brief>"`, run in background) or Sonnet subagents.
- Don't change locked product decisions (HANDOFF §3) without asking the owner.
- Windows builds use the MSVC toolchain; FFmpeg lives in git-ignored `third_party/ffmpeg` (see `docs/BUILDING.md`).
- `unsafe` only in `kinora-media` / `kinora-render` / `kinora-android` (JNI), each block with a `// SAFETY:` comment.

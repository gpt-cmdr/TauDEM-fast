@AGENTS.md

## Claude Adapter Notes

- `AGENTS.md` is the shared contract; this file only loads it.
- Shared skills live in `.claude/skills/` and are read by Codex through
  the paths listed in `AGENTS.md`. Keep rules that Codex also needs in
  `AGENTS.md` or a skill, not only here.

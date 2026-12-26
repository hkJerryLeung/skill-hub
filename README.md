# Skill Gate

Skill Gate is a desktop library for skills used by Claude Code, Antigravity, Codex and Cursor. Browse a skill's instructions and attachments, choose where it is installed, or share one source across agents.

**Opening the native app can change agent folders.** Startup and refresh both run registration repair. Use the offline checks below to try the interface without opening a real library.

## Where skills live

| Location | Default folder |
| --- | --- |
| Shared Library | `~/SharedSkills` |
| Claude Code | `~/.claude/skills` |
| Antigravity | `~/.gemini/antigravity/skills` |
| Codex | `~/.codex/skills` |
| Cursor | `~/.cursor/skills` |
| Bin | `bin` inside the app configuration folder |

A skill is a visible folder containing a regular `SKILL.md` file. Shared Library and Codex also support one level of categories. The **All** view groups registrations by source. An agent view shows installations for that agent.

- Refresh can create missing links to local shared skills, reconnect identical copies with a single external source and turn legacy external agent links into local copies. A conflicting local skill may be moved to a sibling named `<name>.skill-gate-local-backup-<number>` before its link is installed. Review those copies before removing anything.
- Registrations under Magpie's `magpie/library/skills` are managed in Magpie. You can inspect them in Skill Gate. Ordinary folders, hidden entries, offline external links and recovery folders stay outside automatic repairs.
- **Settings** shows the agent, settings and session paths. Saving a changed Shared Library reconciles its links. Review any invalid folder warning before saving. An unreadable settings file needs to be repaired or restored before retrying.
- **Move to Bin** on a linked agent removes that registration and keeps the shared source. Its removal is remembered across scans. Moving the shared source to Bin also removes its agent links. Drag a Bin entry back to an agent or shared category to restore it. **Delete Permanently** in Bin is irreversible.
- Use Shift-click or drag a selection, then drop it on an agent, category or Bin. A partial move keeps the failed items selected. Refresh if an installation changed since the last scan.

## Inspect a skill

Open a row with Enter or Space. In **Skill Flow**, scroll to pan, use Alt-scroll to zoom and press Escape to return. Attachments load near the viewport. Use **Reveal** for the original folder or a file that cannot be previewed.

| Preview | Limit |
| --- | --- |
| Instructions | 2 MiB of UTF-8 text. More than 512 sections appear together in one scrollable card. |
| Text, code and data | 512 KiB per file |
| Images and PDF | 8 MiB per file |
| File list | 2,048 files, 16,384 inspected entries and 1 MiB of relative paths |

The preview skips hidden entries, `node_modules`, `__pycache__` and nested links. A failed file listing leaves readable instructions available and vice versa.

## Install and classify

**Install via GitHub** accepts a public repository, a branch folder link or a link to its `SKILL.md`. A bare repository tries `main` then `master`. For multiple skills, paste the exact folder link or supply a unique folder or skill name. Review the source and destination before installing. The default destination is Shared Library when available.

The importer streams the repository archive. A folder link stages only that subtree but still downloads the archive. Limits are 512 MiB compressed, 2 GiB expanded and 100,000 entries. Keep the frontmatter within 128 KiB and relative links inside the selected skill. Skill Gate records the resolved source in the downloaded instruction file before installing it.

**AI Install** probes local Ollama, LM Studio and OpenAI-compatible model endpoints when opened. You can edit the endpoint and model. Asking sends your prompt to the selected provider. A recommendation requires a separate install action.

**Auto Categorization** is off by default. Enabling it sends the folder name, up to 128 visible top-level names (2,000 characters), and excerpts of `SKILL.md` (6,000 characters) and `README.md` (2,000 characters) to your chosen provider. Use a trusted endpoint. An optional API key is stored in the local settings JSON. Keep that file private. Manual assignments are skipped by automatic reclassification. A valid response below your threshold goes to Uncategorized. A failed or unrecognized response leaves an existing classification in place.

**App Update** checks GitHub Releases for the desktop application. A recorded skill source is a reference to its upstream project.

## Build and test

Use Node.js 24, npm, stable Rust and the [Tauri 2 platform prerequisites](https://v2.tauri.app/start/prerequisites/). The interface uses React 19, TypeScript and Vite.

```sh
git clone https://github.com/hkJerryLeung/skill-hub.git
cd skill-hub
npm ci
npm test
npx playwright install chromium webkit
npm run test:desktop
cargo test --locked --manifest-path src-tauri/Cargo.toml
cargo clippy --locked --manifest-path src-tauri/Cargo.toml --all-targets -- -D warnings
```

The desktop suite builds the web interface and stubs native commands in Chromium and WebKit. The Rust tests use temporary libraries. Neither test suite needs real skills or model credentials. Dependency and browser installation require downloads unless the caches are populated.

Build a local release executable without packaging, signing or launching it with `npm run tauri -- build --ci --no-bundle --no-sign -- --locked`. For interactive development use `npm run tauri -- dev` in a disposable account first. Both the development app and a packaged build use native filesystem commands.

## License

MIT

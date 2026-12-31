# QuickSpace

Disk space analyser for Windows, macOS and Linux: a fast scan (the NTFS MFT when run as administrator, a parallel walker otherwise), a treemap, and cleanup advice from an AI model. Rust workspace plus a Tauri 2 + Svelte 5 app in `apps/desktop`. Same look and habits as `C:\dev\dash`, `lingo`, `flashcards` and `prep`. What each crate does: `README.md`; why it is built this way: `docs/architecture.md`.

## Commands
- `cargo test --workspace` (needs `apps/desktop/dist/`; `npm run build` makes it). On Windows with LNK errors run it from a Visual Studio developer prompt.
- In `apps/desktop`: `npm ci`, `npm run check` (svelte-check), `npm test` (Vitest), `npm run tauri dev -- -- C:\some\folder`.
- Live checks: `cargo test -p qs-advisor --test live -- --ignored` (network, no key); `cargo test -p quickspace -- --ignored real_claude --nocapture` (uses a little of the Claude subscription).
- Icon: drawn in `apps/desktop/app-icon.svg`: `npx tauri icon app-icon.svg`, then delete everything in `src-tauri/icons/` except the five files `tauri.conf.json` lists.

## Testing without touching real data
Run test builds under another identifier: `npx tauri build --debug --no-bundle --config '{"identifier":"com.test.quickspace"}'`. The OpenRouter key's entry in the credential store is the same for both, so never save or remove a key in a test build. Never drive the GUI while Michele may be using the PC.

## Advice
- Two sources (`Source` in `advisor.rs`): OpenRouter (`crates/qs-advisor`) and the user's own Claude Code (`src-tauri/src/claude.rs`). Both answers go through `response::parse`, which holds them to the scan: a model names items by number, never by path.
- Each source has its own consent; agreeing to one is not agreeing to the other. OpenRouter requests always say `data_collection: "deny"`; nothing lifts that.
- `claude.rs`: the process part is the same as in Flashcards and Prep, plus `stop` to cancel. No tools, an empty folder, no user text in arguments. API settings in the environment are used only after the user chose so.
- "Ran out of room": a reasoning model's thinking counts against `max_tokens`. `prompt::Output` asks for low effort when the model lists it, keeps to the model's own limit, and gives one retry more room; `response::complete_part` saves what is whole of a cut-off answer. Never go back to a fixed limit.

## Conventions
- The window is built in Rust (`build_window`) behind a navigation guard and shown once its page has loaded.
- Commands that act on a file take a node id, never a path from the page.
- No single-instance guard on purpose: starting QuickSpace again as administrator, for a fast scan, has to work while one is open.
- Nothing is drawn by the system: `src/controls.css` (the same file in Dash, Lingo, Flashcards, Prep and QuickSpace; colours are `--ctl-*`) styles scrollbars, `<select>` (`base-select`; macOS keeps its own list) and number fields. No `scrollbar-width`/`scrollbar-color` in page CSS (it switches the bars off), no `<datalist>`, no `type="time"`.
- A list under a button gets `fx-drop` (`controls.css`): it unrolls, its words never move. No translate, scale or opacity on it, and nothing beside it may animate a transform meanwhile (the button's arrow turns at once), or its letters go soft. Check with photographed pixels. The release history in Settings is the bundled CHANGELOG.md.
- Look: every colour is a token in `src/app.css`, light and dark by system; only the treemap's tiles have their own (`renderer.ts`). Flat surfaces, IBM Plex Sans, ink as the main accent. Shared parts in `src/lib/ui/`: `Segments` (gliding highlight), `Picker` (instead of native lists), `Icon`. Dialogs animate in CSS, so what they show must stay until they are gone (`named` in `App.svelte`).
- Settings: one file (`advisor.json`, `Settings` in `advisor.rs`), one dialog (`SettingsDialog.svelte`, laid out as Prep's: tabs General, Treemap, AI advice and Privacy, and a search across them), opened from the header or the advice panel. Never keep a user setting in localStorage. Light or dark is the window's own theme (`set_theme`): the page only ever asks `prefers-color-scheme`. The last scanned place is written down only while "Scan the last place again" is on.
- The icon is drawn twice: `app-icon.svg` and `src/lib/ui/Mark.svelte`; change both.
- Title bar: `titlebar.rs`, the same file as in the other four apps; the page sends the colour.
- Typed paths go through `place.rs` first (`c/`, `~`, `%userprofile%`, `/c/users`, `file:///`). Back to the start screen keeps the finished scan (`kept` in `App.svelte`); while it is there, no layout may be asked for.
- Taskbar icon: Windows keeps the picture it stored for a program after an update replaced it, so the first run of a version asks it to read the new one (`taskicon.rs`, the same file in all five apps). `SHChangeNotify` or `WM_SETICON` alone did nothing; `SHUpdateImageW` did.
- Do not change the identifier `dev.quickspace.desktop`.
- Updates: `update.rs` asks GitHub for the newest public release (5 s after the start, then twice a day, switch in Settings) and lists what every missed version brought. `install_update` (Windows, macOS; `installs` in the answer) lets Tauri's updater download, check the signature, install and restart; Linux and the "Download" button open the 404canvas page. Both need the repo to stay public: a private one answers 404, and the check says so.
- "What's new": that it was seen is kept in `App.svelte` (`newsSeen`), never in the card, which is made anew each time the start screen shows.

## Releasing
Add the version's section to `CHANGELOG.md` (one line per change a user would notice; it is also the "What's new" card), set the version in `apps/desktop/package.json`, `src-tauri/tauri.conf.json` and `src-tauri/Cargo.toml`, commit with `Cargo.lock`, tag `vX.Y.Z`, push. The workflow tests, builds and leaves a draft release to publish by hand.
The build job signs with the updater key (repo secrets `TAURI_SIGNING_PRIVATE_KEY` and `_PASSWORD`, from `~/.tauri/quickspace-updater.key` and `.password`, never in the repo); the public key is `plugins.updater.pubkey` in `tauri.conf.json`. Installed apps refuse builds signed with another key, so losing it means everyone installs by hand once more. The draft holds `latest.json` (`.github/latest_json.py`), which installed apps read only once the release is published as the latest.

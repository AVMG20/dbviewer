<p align="center"><img src="build/appicon.png" width="96" alt=""></p>

<h1 align="center">DB Viewer</h1>

<p align="center">A fast, keyboard-first macOS database viewer for PostgreSQL, MySQL and SQLite.<br>Built with Rust and GPUI.</p>

<p align="center">
  <a href="https://github.com/AVMG20/dbviewer/releases/latest">Download</a> ·
  <a href="https://dbviewer.bitploy.nl">Website</a>
</p>

![DB Viewer](site/assets/table-dark-v2.webp)

## Features

- **Projects** with multiple connections, each with an optional color that tints its tabs
- **Read-only connections**, enforced in the UI, the backend and the database session
- **Staged editing**: inline edits, row inserts and deletes are only written on Save, in one transaction
- **Sidebar filter**: type to filter tables and columns of the open databases; tables expand to show their columns, Esc clears it
- **Jump anywhere** with ⌘K: tables, columns (`orders total`), connections, saved queries and recent tables
- **Filtering** with raw SQL `WHERE` / `ORDER BY` (highlighting and completion), quick find, per-column filters
- **SQL console**: editor on top, results below, with a draggable divider. Large results are paged. Schema-aware autocomplete, formatting, export (to a file or the clipboard), EXPLAIN. Every executed query is kept in a searchable history, one click (or ↑ in an empty editor) puts it back. Asks before UPDATE/DELETE without WHERE and before writes on red (production) connections, with the number of rows they match
- **Saved queries** per project, with `:name` parameters that are asked for when they run
- **AI** through [Claude Code](https://claude.com/claude-code) (`claude`), when you are logged in to it: ⌘\ writes or changes SQL in the console, a failed query can be fixed, a table filter can be written in plain language, and console tabs and queries can be named. Pick the models in Settings, or turn AI off
- **Long values**: columns use the room there is, Space shows the current cell in full below the rows (formatted JSON too) while you walk through them
- **Selection totals**: count, sum, average, min and max of the selected cells in the status bar
- **Foreign keys**: ⌘-click a value to open the referenced row; mouse back/forward to return
- **Copy as** TSV, CSV, JSON, SQL INSERT or Markdown; paste TSV/CSV from a spreadsheet
- **Connections** over TCP, Unix socket or SSH tunnel (agent, `~/.ssh/config`, default keys); paste a connection URL or Laravel `.env` to fill the form
- **Settings** (⌘,): theme, zoom, row height, page size, NULL and date display, window and pane sizes (remembered over restarts); all shortcuts under ⌘/

## Install

Download `DB-Viewer-macos-universal.zip` (Apple silicon and Intel, macOS 12 or later) from the [latest release](https://github.com/AVMG20/dbviewer/releases/latest). Windows and Linux builds exist only of the previous version, v0.3.0.

The builds are not code-signed yet. After moving the app to Applications:

```sh
xattr -dr com.apple.quarantine "/Applications/DB Viewer.app"
```

## Build from source

Requires a current stable [Rust](https://rustup.rs) and the Xcode command line tools.

```sh
cargo run                                # debug build
cargo test --workspace --lib --bins      # tests that need no database
./bundle.sh                              # target/DB Viewer.app
./bundle.sh --install                    # the same, and replaces it in /Applications
```

A debug build uses the same data as the installed app. Set `DBVIEWER_DATA_DIR` to keep them apart; [testdata](testdata/README.md) has dummy databases and app data to try things on. [DESIGN.md](DESIGN.md) describes how the code is laid out.

## Releases

Pushing a tag like `v0.5.0` runs [the build workflow](.github/workflows/build.yml), which publishes the macOS app to a GitHub release.

## License

[MIT](LICENSE)

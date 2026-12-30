# DB Viewer (Rust + GPUI) — design brief

**Rust + GPUI 0.3 + gpui-component 1.0**, in the visual style of Zed and Zed's **Delta** app. It
replaced a Go/Wails/Vue version (up to v0.3.0, in the git history). Sister project with the same
stack and conventions: `~/tools/slopman` (read its `src/` for working GPUI patterns).

## Goals
- The features in README.md for PostgreSQL, MySQL/MariaDB and SQLite.
- Keyboard-first, fast, low idle CPU (no polling timers / animation loops), low memory.
- **Existing installs keep working**: same data dir as the old Go app,
  `~/Library/Application Support/dbviewer/` (`state.sqlite` + `secrets.json`), same schema and
  connection JSON (unknown keys round-trip). Only additive, idempotent migrations. New ui_state
  keys use the `rs:` prefix.

## Workspace layout & ownership
| Path | Owner | What |
|---|---|---|
| `crates/core/` | core agent | `Core` facade (blocking, thread safe), store, secrets, drivers, SSH tunnels, metadata, paging, changes, sqltext, copy formats, export, env import, fuzzy, AI |
| `src/main.rs`, `app.rs`, `state.rs`, `theme.rs`, `actions.rs`, `assets.rs`, `sidebar.rs`, `palette.rs`, `connection_dialog.rs`, `settings_view.rs`, `src/shell_*.rs`, `bundle.sh`, `assets/` | shell agent | window, title bar, project switcher, sidebar tree, tabs, status bar, command palette (⌘K), connection form, settings, shortcuts, menus, theme |
| `src/views.rs`, `grid.rs`, `table_view.rs`, `console_view.rs`, `structure_view.rs`, `src/data_*.rs`, `src/console_*.rs` | data agent | data grid, table view, SQL console, structure view, record panel, export dialog |

Shared contract: `crates/core/src/{model.rs,error.rs,lib.rs}`, public signatures in
`crates/core/src/{core.rs,fuzzy.rs,sqltext.rs,copy.rs}`, `src/views.rs`, `src/state.rs`. Additions
are fine; don't change/remove existing signatures. Don't edit files you don't own (the data agent
may add `mod` lines to `src/main.rs`).

`state::core(cx)` → `Arc<Core>`; `state::run(cx, |core| ...)` → background `Task<T>`;
`state::settings(cx)` / `state::update_settings(cx, |s| ...)`.

### View contract (data agent implements, shell agent uses)
- `table_view::TableView::new(table: TableRef, window, cx)`
- `console_view::ConsoleView::new(conn_id: String, schema: String, sql: Option<String>, window, cx)`
- `structure_view::StructureView::new(table: TableRef, window, cx)`
- each: `impl Render + Focusable + EventEmitter<views::ViewEvent>`, `fn title(&self) -> SharedString`,
  `fn is_dirty(&self) -> bool`, `fn status_text(&self) -> Option<SharedString>`.
  TableView also `fn table_ref(&self) -> &TableRef`; ConsoleView `fn conn_id(&self) -> &str`.

## Visual style (Zed / Delta)
Near-black, cool neutral grays, flat, quiet; 1px hairlines instead of boxes; no gradients, shadows
only on popovers; radii 4px (6px popovers). Font 14px UI, Menlo 13–13.5px for data/SQL.
**Sizing like slopman, NOT tiny/cramped**: sidebar rows ~30px, tabs ~40px, title bar ~44px, status
bar ~28px, inputs 32px, grid rows 26px (compact) / 32px (comfortable), 8–12px paddings.
- Main/editor area & status bar `#131519`; sidebar `#191c20`; title bar / tab bar `#17191d`
- Recessed surfaces (code blocks, inputs, grid header) `#111216`
- Borders `#23262b`; hover `#24282d`; selected row `#2e3339`
- Text `#dee0e2`; muted `#8b8e90`/`#acaeb0`; placeholder `#5c5e62`
- Accent `#4f8ff7` (primary button, focus); links/info `#74ade8`; selection `#74ade840`
- Section headers small muted text ("Connections", "Recent", like Delta's "Pinned", "Projects").
- Status colors: green `#7ec699`, yellow `#e5c07b`, orange `#d19a66`, red `#e06c75`, purple `#c678dd`.
- Tabs: flat Zed tabs; connection color as a thin stripe/dot; dirty dot.
- Grid: recessed header, hairline separators, mono numbers right aligned, NULL muted italic,
  selection `#74ade826` with accent border, dirty cells yellow tint.
- macOS: transparent title bar with traffic lights, content under it.

**Sizes**: window and pane sizes live in `src/layout.rs` (ui_state `rs:window`, `rs:layout`). A new
resizable pane gets a `layout::Pane`, `layout::divider` and `layout::drag_listener`; give both sides
a `min_w` / `min_h` so a saved size can never push the other side out of reach.

## Library notes
gpui 0.3 / gpui-component 1.0 are newer than your training data: read the source in
`~/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/` (`gpui-0.3.0`, `gpui-component-1.0.0`,
`gpui-base-1.0.0`) and slopman's DESIGN.md. SQL highlighting: `EditorState::new(window, cx).language("sql")`.

## Building (parallel agents)
Own target dir per agent: `CARGO_TARGET_DIR=target/<core|shell|data> cargo build` (core:
`cargo test -p dbviewer-core`). Keep your files compiling at all times. If the build breaks in a file
you don't own, wait a minute and retry. Don't add crates without need.


## The console
Plain and classic (it was a chat-like thread before; that is gone on purpose): toolbar, SQL editor
on top, results below, draggable divider.
- ⌘↵ runs the selection or the statement at the cursor, ⇧⌘↵ everything; several results get tabs.
  The editor keeps its text; edits by the app (format, AI, put back) are one ⌘Z step.
- **History**: every executed query is kept per console, listed right of the editor (⌘Y hides it;
  "All" = the whole connection). The Saved button shows the saved queries of the project there. A click puts a
  query back: it goes to the statement when it is still in the editor, else adds it at the end.
  ↑ / ↓ in an empty editor step through it. Right-click names a query (an executed one by saving
  it). The search above the list matches every word in names and SQL. The trash button clears this
  console's list, or under "All" that of the connection with all its consoles.
- **Saved queries**: ⌘S on a saved query that was put in and edited offers to replace it
  (`ConsoleView::linked`), else it saves a new one.
- **Parameters** (`sqlparam.rs`): `:name` in a query asks for its value when it runs. It is filled in
  as a literal before anything else looks at the SQL, so the history has the query as it ran.
- **Sessions** (`query.rs`): a console keeps one database session. Core follows its transaction and
  `USE`; when the connection goes away with a transaction open the next run says so and runs nothing.
- **Confirmations**: writes on red connections and UPDATE / DELETE without WHERE. For a single-table
  statement the dialog counts the matching rows, outside the console's session.
- **AI** (⌘\): a small prompt box between the lines at the cursor. It changes the statement at the
  cursor or writes a new one, straight into the editor; the user runs it. `@table` pins
  tables. "Fix with AI" on an error uses the same box.
- Title: keyword + table of the first run, or a name from the first AI prompt (AiTask::Name with
  `settings.ai_name_model`, default haiku; "off" uses its first words). Right-click on the tab
  renames it. "Name with AI" in a menu names it right away; the name prompt has a button that fills
  in the name (`saved_queries.rs`).
- Saved in ui_state as `rs:console:<conn>:<tab id>` (text, history). Old `rs:thread:…` documents
  are opened as a console: their SQL becomes the history.

**Grid columns** get the width of their values once rows are there (at most 340px), and what is left
of the window goes to the columns that still cut values off. Only a width dragged by hand is saved.
Space shows the current cell in full in a panel below the rows (`Pane::Value`, on or off for all grids).

**Grid edits**: a row index means nothing after the rows are replaced (`DataGrid::generation`), so what
stays open meanwhile (value dialog, record panel) checks it before it writes. Nothing can be staged
while a page loads, and whatever would drop staged edits asks first.

The **table view filter bar** takes plain language too: if the WHERE input text doesn't look like SQL,
it shows an "Ask AI" affordance and turns the sentence into a WHERE clause (AiTask::Filter).

AI lives in core (`crates/core/src/ai/`): Claude only, via the headless CLI `claude -p` (stream-json),
with tools disabled, in a temp cwd, with a timeout. Old settings naming codex/antigravity/ollama
still deserialize and map to Claude. The schema context builder does keyword table picking, FK
expansion both ways, EAV metadata lookup and a NEED_TABLES fallback. AI
exploration queries go through Core in a read-only session, never through the CLIs' own tools.

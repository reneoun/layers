# layers

**Bring your own database: browse, query, personalise.**

A small, fast database admin UI for PostgreSQL, MySQL/MariaDB and SQLite. One Rust
binary serves a web page on your own machine: look through tables, edit rows,
run SQL, export CSV.

![A table in layers: side panel with grouped tables, SQL editor, row grid, and an action bar for three selected rows](docs/screenshots/workbench.png)

It is for:

- **People working with AI and data** who need a database UI without building
  an engine or admin panel from scratch, and want something small enough to
  read, fork and make their own.
- **Anyone who just wants to look at their data** or run a query without
  installing a heavy desktop client.

[Set up with AI](#set-up-with-ai) ·
[Set up by hand](#set-up-by-hand) ·
[Features](#features) ·
[Configuration](#configuration) ·
[Security](#security-notes) ·
[Development](#development) ·
[Roadmap](#roadmap)

## Set up with AI

Let your own coding agent (Claude Code, Cursor or any other that can run
commands) do the installation. layers itself has no AI in it; this is only a
prompt to copy:

```text
Set up layers, a local database admin web UI, on this machine.
Source and docs: https://github.com/reneoun/layers

Rules:
- Never ask me for a password in chat, and never print, log or read back one.
  I type passwords into the config file myself. After I have edited that file,
  do not open or print it.
- Keep layers on 127.0.0.1. Do not change the bind address.
- Do not write to any database and do not run SQL during setup.
- Ask me before you install Rust or system packages.

Steps:
1. Run `rustc --version`. layers needs Rust 1.94 or newer and a C compiler
   (`cc`). If something is missing or too old, tell me and propose the
   official way to install it (https://rustup.rs for Rust).
2. Run `cargo install --git https://github.com/reneoun/layers --locked`.
   It compiles for a few minutes. Check with `layers --version`; if the command
   is not found, use `~/.cargo/bin/layers`.
3. Use the config file ~/.config/layers/connections.toml. If that folder is
   inside a git repository, choose one that is not. If the file already exists,
   leave it as it is and go to step 5. Otherwise create it empty with mode 600
   in a folder with mode 700.
4. Ask me for the engine, host, port, user and database name, but not for the
   password. For a SQLite file ask for the absolute path instead (no host,
   user or password), and whether to open it read-only. Write one block per
   connection:

     [[connection]]
     name = "my-database"
     engine = "postgres"        # or "mysql", also for MariaDB
     host = "127.0.0.1"
     port = 5432                # MySQL: 3306
     user = "app"
     password = 'change-me'
     database = "app"

   SQLite needs only the file, which must already exist:

     [[connection]]
     name = "my-file"
     engine = "sqlite"
     path = "/absolute/path/to/file.db"
     read_only = true           # optional: open it so nothing can be changed

   Then, for PostgreSQL and MySQL, ask me to replace change-me in the file,
   keeping the single quotes, and wait until I say it is done.
5. Start it in the background so that it keeps running:
   `layers --config ~/.config/layers/connections.toml`
   It reads the file only at startup. Restart it after every change.
6. Check that http://127.0.0.1:7290/ answers with status 200. Then check each
   connection: http://127.0.0.1:7290/c/<name>, following redirects, must end
   with status 200. If not, show me the error text, without the config file.
7. Tell me the address to open, the command to start layers again, and how to
   stop it.
```

## Set up by hand

You need [Rust](https://rustup.rs) 1.94 or newer and a C compiler (`cc`).

1. Install. This compiles for a few minutes.

   ```sh
   cargo install --git https://github.com/reneoun/layers --locked
   ```

2. Make a private config file, outside any git repository.

   ```sh
   mkdir -p ~/.config/layers && chmod 700 ~/.config/layers
   touch ~/.config/layers/connections.toml
   chmod 600 ~/.config/layers/connections.toml
   ```

3. Open it in your editor and add a connection.

   ```toml
   [[connection]]
   name = "my-database"
   engine = "postgres"   # or "mysql", also for MariaDB
   user = "app"
   password = 'change-me'
   database = "app"
   ```

   For a SQLite file, use a path instead of host, user and password:

   ```toml
   [[connection]]
   name = "my-file"
   engine = "sqlite"
   path = "/home/me/data/app.db"
   ```

4. Start layers and open <http://127.0.0.1:7290>.

   ```sh
   layers --config ~/.config/layers/connections.toml
   ```

Only want a quick look at a server? Run `layers` without a config file and fill
in the form on the start page. SQLite files are added in the config file only.
To update, run the install command again.

## Features

### Browse

![Table list with tables grouped by name prefix, row counts, sizes and bulk actions](docs/screenshots/tables.png)

- **Side panel** with connection, database and schema pickers and a table
  filter. Ctrl+B (Cmd+B) hides it.
- **Prefix tree**: `snake_case` tables are grouped by name. Switch to a flat
  list if you prefer.
- **Starred and Recently visited**: star a table from its row in the side
  panel or next to its title. Starred tables, then the last 8 tables you
  opened, sit above the list. Both follow the table filter, fold away, and are
  kept per connection, database and schema in this browser only.
- **Table list** with row counts (estimated for large tables), sizes and bulk
  actions: analyze, vacuum or optimize, truncate, drop. Destructive ones name
  the tables and ask first.
- **Structure**: columns with key and type badges, indexes, foreign keys,
  routines, events, sequences and types (triggers for SQLite).

### Query

![SQL page with a query that joins two tables and its result below](docs/screenshots/sql.png)

- **The SQL is always visible.** A table page shows the query behind its grid.
  Sorting, filtering and paging rewrite it. Edit it and press Run or Ctrl+Enter;
  edits never run by themselves.
- **SQL page** for anything else: several statements at once, EXPLAIN, and an
  optional read-only transaction.
- **SQL library**: recent queries and saved scripts with tags and search, kept
  in your browser. Export and import as JSON.

### Edit and export

- **Select rows**, or all rows that match the filter, then edit, clone, copy,
  export or delete them from the bar at the bottom.
- **Safe edits**: only changed fields are written. Each edit or delete is
  rolled back unless exactly the expected number of rows is affected.
- **Your own SQL** gets the same actions when layers can prove that each row is
  one row of one table with its full primary key. Otherwise it offers copy and
  export and says why.
- **Grid**: sticky header, column picker, 25 to 500 rows per page or all, links
  from foreign keys to the rows they reference.
- **CSV export** of tables, selected rows and query results. Table and query
  exports stream, so large tables do not fill memory.

### SQLite files

Add a connection with `engine = "sqlite"` and the file's `path`. It works like
the other engines: browse, sort, filter, edit, run SQL, export CSV. Things that
are different:

- **One database**, called `main`. SQLite's own `sqlite_*` tables are hidden.
- **Row keys**: rows are edited and deleted by primary key. A table without
  one is addressed by its hidden `rowid`, which the grid then shows as an extra
  first column. SQLite can renumber a rowid when the file is vacuumed, so layers
  checks that exactly one row matches before it writes. `WITHOUT ROWID` tables
  always have a primary key.
- **Dynamic types**: SQLite keeps the type with each value. Values show as
  text, `NULL` as `NULL`, and a BLOB as `0x…` hex. Text typed into a column is
  stored the way SQLite's column affinity decides (`'42'` in an `INTEGER`
  column becomes the number 42). BLOB columns are not edited in the form; use
  SQL.
- **Read-only**: `read_only = true` opens the file with `mode=ro`, so every write
  fails, including from the SQL editor. The page shows a "read-only" badge.
  Without it, the SQL page's read-only box sets `PRAGMA query_only` for that run.
- **Files are not created by accident**: a `path` that does not exist is an
  error. Set `create = true` to let layers make a new empty database.
- **Table actions**: Analyze, Empty (`DELETE FROM`) and Drop. The Connect panel
  for other tools is not offered, since a file has no host or password.

### Image previews

Tables often store where a picture lives: `products/shoe-1.jpg`, `/data/img/a.png`.
Name the folders those paths point into, and layers shows them:

```toml
[[connection]]
name = "catalog"
engine = "sqlite"
path = "/home/me/catalog/catalog.db"
image_roots = ["/home/me/catalog/images"]
# show_remote_images = true   # also show https://… image URLs
```

- **Grid**: a cell whose text ends in an image extension (`.jpg`, `.jpeg`, `.png`,
  `.gif`, `.webp`, `.avif`, `.bmp`) gets a small lazy-loaded thumbnail in front of
  the text, which stays in the cell and on hover. Click it for a larger preview;
  `Esc` or a click outside closes it. Thumbnails have a fixed size, so rows do
  not jump while pictures load.
- **Row page**: the edit page shows a larger preview under the field.
- **Relative paths** are looked up under each root in turn; absolute paths work
  when they point inside a root. A file that cannot be found leaves the text
  alone and shows a blank thumbnail.
- **Remote URLs** are shown only with `show_remote_images = true`. The browser
  then fetches them from whatever host the data names (it sends no `Referer`),
  so turn it on only for data you trust. layers itself never fetches a URL.
- The thumbnail is the full file scaled down by the browser. Folders of very
  large photos make a heavy page; use a smaller page size.

Pictures come from `GET /img/<connection>?path=<cell value>`, which is read-only
and refuses anything that is not an image inside a root (see Security notes).

### Connect other tools

![Connect panel with a shell command that writes an env file and a prompt for a coding agent](docs/screenshots/connect.png)

The Connect panel gives you a shell command that asks for the password and
writes an env file, and a prompt that tells a coding agent how to use it. Both
are plain text to copy, without the password.

### Storage

![Storage page: database size split into data, indexes and TOAST, largest tables, and size growth with a dashed projection](docs/screenshots/storage.png)

The **Storage** link in the side panel and on the table list opens a page per
database. It works on PostgreSQL, MySQL and SQLite, uses read-only catalog
queries with a 5 second time limit, and prefers estimates over `COUNT(*)`.

- **Volume now**: total size, split into table data, indexes and TOAST
  (PostgreSQL) or the rest, the largest tables (click one to open it), and the
  size per schema and per database. Row counts are marked "estimated" unless
  they were counted (small SQLite files only).
- **Growth**: databases keep no size history, so layers can record it (see
  below): total size over time, the fastest growing tables (absolute and %),
  and a straight-line projection once there are at least 6 snapshots over 12
  hours. The projection is drawn dashed and labelled as one.
- **Free space**, as far as each engine can tell:
  - SQLite: file size, page size, free pages (what `VACUUM` gives back) and the
    free space of the disk holding the file.
  - PostgreSQL: space held by dead rows, estimated from `pg_stat_all_tables`.
  - MySQL: `DATA_FREE` per table.
  - The free disk space of a PostgreSQL or MySQL server is not visible over SQL
    without superuser file functions, which layers does not use, so it shows
    as unknown.
- **Database server**: version, uptime, role (primary or replica), connections,
  encoding and collation, memory settings, and the data directory when the user
  may read it. Anything the user may not read shows as "not available
  (permission)"; the page never fails because of it.
- **This machine**: OS, kernel, CPU, memory, load and disk usage of the machine
  that runs layers. That is only the database's machine when the database is
  local, and the page says so.

**Size history.** Start layers with `--history` to record a snapshot of each
saved connection's database every hour, or give an interval: `--history 6h`.
Without it, the Storage page has a "Record a snapshot now" button. Snapshots
are kept in `~/.local/share/layers/history.sqlite` (change it with
`--history-file`), created with mode 600 in a folder with mode 700. They hold
table names, sizes and estimated row counts, never row data. All samples of the
last 90 days are kept, then one a day, for up to two years. A database you
record by hand is included in the timer from then on. Connections opened from
the form get no history.

**Who sees "This machine".** Anyone who can open layers (and has the token, if
one is set) can see it. It is shown on a loopback bind only; `--host-info`
shows it on other binds and `--no-host-info` hides it always. With it hidden,
the SQLite disk space is hidden too.

### Graph

![Graph of an orders table at depth 2: related tables on both sides, with the relations of one table highlighted](docs/screenshots/graph.png)

**From one table.** The **Graph** tab puts a table in the centre with every
table it references and every table that references it. **Depth** adds more
levels, up to all of them. Click a table for its relations, for links to its
data and structure, and to expand only that table or to move the centre to it.
"+2" on a table means that two of its related tables are not in the drawing.

**A whole schema.** The **Graph** link in the side panel and on the table list
draws every table that has a relation; the rest is in a "No relations" list
below. With more than 60 related tables, the twelve best connected are drawn
and the others are collapsed into groups by the first word of their name. Click
a group to open it, or draw everything. A table graph stops at the nearest 150
tables. The page always says what it left out.

**Depth and zoom are separate.** Depth decides which tables are there. Zoom
only changes the view: wheel, drag, pinch, the buttons, or the arrow keys, `+`,
`-` and `0` while the drawing has the focus.

**Guessed links.** Many databases have no foreign key constraints. "Show
guessed links" adds dashed lines from column names: `customer_id` leads to
`customers.id` when exactly one table in the schema fits and the types match.
Guesses are off by default, are marked as guesses, and are never counted as
foreign keys.

The address holds the table, the depth and everything that is expanded, so you
can share or bookmark a graph. **Export SVG** saves the drawing, and the same
relations are below it as a plain table. The page reads the database's catalog
only, never rows. Other schemas show up as `schema.table` when a foreign key
leads there. SQLite cannot reference other files, so there is one schema.

### Light and dark

![A MySQL table in dark mode](docs/screenshots/dark.png)

Follows your system setting, and works on narrow screens.

## Configuration

Saved connections live in a TOML file with one `[[connection]]` block each. See
[`examples/layers.example.toml`](examples/layers.example.toml).

| Key | Required | Default | Meaning |
| --- | --- | --- | --- |
| `name` | yes | | Shown in the UI and used in URLs. Must be unique and not start with `~` |
| `engine` | yes | | `"postgres"`, `"mysql"` (also for MariaDB) or `"sqlite"` |
| `host` | no | `127.0.0.1` | Server address |
| `port` | no | `5432` / `3306` | Server port |
| `user` | yes | | Database user |
| `password` | no | empty | Use single quotes, so special characters stay as they are |
| `database` | no | `postgres` / none | Database to open first |
| `path` | SQLite | | Absolute path of the database file. Replaces host, port, user, password and database, which are not allowed with SQLite |
| `read_only` | no | `false` | SQLite: open the file read-only (`mode=ro`) |
| `create` | no | `false` | SQLite: create the file if it is missing. Cannot be combined with `read_only` |
| `image_roots` | no | none | List of absolute folders. Cells holding a path to an image inside one of them show a preview. Without it, local previews are off. See [Image previews](#image-previews) |
| `show_remote_images` | no | `false` | Show `http(s)` image URLs in cells as pictures. Your browser then loads them straight from the host in the URL |

layers reads the file at startup. Restart it after a change.

| Option | Environment | Default | Meaning |
| --- | --- | --- | --- |
| `--config <file>` | `LAYERS_CONFIG` | none | File with saved connections |
| `--bind <addr>` | `LAYERS_BIND` | `127.0.0.1:7290` | Address and port to listen on |
| `--token <secret>` | `LAYERS_TOKEN` | none | Ask for this token before showing any page |
| `--allow-host <name>` | | | Extra host name accepted in the `Host` header (repeatable) |
| `--history [interval]` | `LAYERS_HISTORY` | off | Record database sizes on a timer for the Storage page; `1h` when no interval is given, at least `5m` |
| `--history-file <path>` | `LAYERS_HISTORY_FILE` | `~/.local/share/layers/history.sqlite` | Where size snapshots are kept (`$XDG_DATA_HOME` is honoured) |
| `--no-host-info` | `LAYERS_NO_HOST_INFO` | | Never show this machine's OS, CPU, memory and disks |
| `--host-info` | | | Show them also when not bound to loopback |

## Security notes

layers can read and change everything the configured database users can.
Treat it like a database client with a web front end.

- It listens on **127.0.0.1 only** by default. Binding to any other address
  prints a loud warning, and a louder one when no token is set.
- **Host check**: on a loopback bind, only `localhost`, `127.0.0.1` and `::1`
  are accepted in the `Host` header. This blocks DNS-rebinding attacks from
  web pages you visit. Use `--allow-host` for other names.
- **Token gate** (optional): with `LAYERS_TOKEN` set, every page needs the token
  first. Prefer the environment variable to `--token`, since command-line
  arguments are visible to other local users. The session id changes on login.
- **CSRF**: every form that changes something carries a per-session token,
  and the session cookie is `HttpOnly` and `SameSite=Strict`.
- **SQL injection**: every write to a row sends its values as bind parameters.
  The query shown in the editor contains filter values as quoted literals,
  because it is meant to be read and edited; it runs in a read-only
  transaction. Table and column names are quoted for each engine. Sort and
  filter columns are checked against the real column list.
- **Content Security Policy**: no inline scripts or styles, no third-party
  requests, framing denied.
- **SQLite files** are opened by layers with your own user's permissions, so
  layers can read and change any file you can. The config file is the only
  place that names a file: the start page form cannot open one, so a web page
  cannot point layers at an arbitrary path. Paths must be absolute and must
  exist unless you set `create = true`. In the SQL editor, `ATTACH DATABASE`
  can open or create other files, as it can in any SQLite shell. Use
  `read_only = true` for files you only want to look at. layers still listens
  on 127.0.0.1 only.
- **Image previews** are off unless a connection sets `image_roots`. The file
  route resolves each request to its real path (`..` and symlinks followed)
  and serves it only if that path is inside a real root, is a regular file of
  at most 20 MB, and starts with the magic bytes of a JPEG, PNG, GIF, WebP,
  AVIF or BMP. The file name is not trusted: a `.jpg` that holds text, and
  SVG (which can carry script), get a 404, as does everything else that
  fails; the 404 never says why or repeats the path. Responses carry
  `Content-Type` from the sniffed type, `X-Content-Type-Options: nosniff`,
  `Content-Security-Policy: default-src 'none'` and
  `Cross-Origin-Resource-Policy: same-origin`, and need the same session and
  token as every page. The route only reads. Because a cell value is the
  path, whoever can write to the database can make layers show any image under
  a root, so do not point a root at a folder with pictures you would not
  show to yourself. `show_remote_images = true` widens the page's `img-src`
  to `http:` and `https:`.
- **Passwords** are never logged or shown. Connections opened from the form
  are kept in memory only. The server never sends a stored password to the
  browser. Keep your config file private (`chmod 600`; layers
  warns when other users can read it).
- The **SQL library** keeps the text of queries you run in the browser's local
  storage, including any values in them. Clear it on a shared computer.
  Starred and recently visited table names are kept there too.
- The **Storage** page shows this machine's OS, CPU, memory and mounted disks
  to anyone who can open layers, on a loopback bind only unless you pass
  `--host-info`. Turn it off with `--no-host-info`. Size snapshots stay in a
  local file with mode 600 and hold names and sizes, never row data.
- There is no TLS. If you expose layers beyond your machine, put it behind a
  reverse proxy with TLS and set a token.
- The SQL editor runs whatever you type. "Read-only" is a safety
  net for queries, not a sandbox: a `COMMIT` inside your script ends it.

## Development

```sh
cargo test                    # unit tests
```

The integration tests need throwaway databases. They create and drop their
own tables (prefix `layers_t`, `st_` for the Storage tests and `gr_` for the
Graph tests), so never point them at real data. The PostgreSQL Storage test
also creates a role `layers_limited` and briefly revokes `SELECT` on
`pg_stat_all_tables` from `PUBLIC` to check the permission messages. The Graph
test does the same with a role `layers_graph_limited` in a database
`layers_graph` of its own:

```sh
docker run -d --name layers-test-pg -e POSTGRES_USER=tester -e POSTGRES_PASSWORD=testpw \
  -e POSTGRES_DB=app -p 127.0.0.1:55433:5432 postgres:18-alpine
docker run -d --name layers-test-mysql -e MYSQL_ROOT_PASSWORD=rootpw -e MYSQL_DATABASE=app \
  -e MYSQL_USER=tester -e MYSQL_PASSWORD=testpw -p 127.0.0.1:53307:3306 mysql:8.4

LAYERS_TEST_PG=tester:testpw@127.0.0.1:55433/app \
LAYERS_TEST_MYSQL=tester:testpw@127.0.0.1:53307/app \
cargo test
```

The SQLite tests need no server: they create a temporary file, so plain
`cargo test` always runs them.

CI runs `cargo fmt --check`, `cargo clippy -D warnings` and all tests against
PostgreSQL 18 and MySQL 8.4.

How it works, briefly: axum serves server-rendered HTML (maud) with a little
vanilla JS. sqlx talks to the databases. Values are read back as text, so any
column type displays without per-type code (SQLite BLOBs as hex).
`src/catalog.rs` decides whether a result row can be edited: the SQL must be a
plain SELECT from one table, and the server's own column metadata must say the
same.

## Roadmap

Planned, **not built yet**:

- **Plugin system**: add pages, actions and column renderers without forking.
- **AI-assisted SQL**: describe what you want, get a query to review, using a
  model and key you bring yourself.
- **Charts and visualisation** of query results (storage charts and the relation graph are built).
- Personalisation: themes and saved layouts.
- CSV import, and export as SQL or JSON.
- Editing several rows at once.
- Moving and copying tables between databases.
- Prebuilt binaries and a Docker image.

Ideas and pull requests are welcome.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option. Unless you explicitly state otherwise, any contribution you
submit for inclusion in this work shall be dual licensed as above, without any
additional terms or conditions.

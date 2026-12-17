# layers

**Bring your own database: browse, query, personalise.**

layers is a small, fast database admin UI for PostgreSQL and MySQL/MariaDB.
It is one Rust binary that serves a web page on your machine. Point it at a
database and you can look through schemas and tables, edit rows, run SQL and
export CSV.

It is for:

- **People working with AI and data** who need a database UI, but don't want
  to build a database engine or an admin panel from scratch, and who still
  want something small enough to read, fork and make their own.
- **Anyone who just wants to look at their data** or run a SQL query without
  installing a heavy desktop client.

The code base is deliberately small (a few thousand lines, no JavaScript build
step), so changing it is realistic. A plugin system and AI-assisted SQL are on
the [roadmap](#roadmap); they are not built yet.

## Features

- **PostgreSQL and MySQL/MariaDB** through one UI (tested on PostgreSQL 18 and MySQL 8.4).
- **Saved connections** from a TOML file, plus a login form for one-off
  connections that live only in server memory for your browser session.
- **Side panel** with connection, database and schema pickers and a table
  filter. `snake_case` tables are grouped by prefix in a tree you can switch
  off. Ctrl+B (or Cmd+B) hides the panel, and layers remembers it.
- **Workbench**: a table page always shows the SQL behind its grid in an
  editor, with the rows right below. Sorting, filtering and paging rewrite that
  SQL. Change it and press Run or Ctrl+Enter to see your own result in place;
  edits never run by themselves. The SQL page uses the same layout.
- **Row grid**: scrolls in its own box with a sticky header and first column,
  one or more filter conditions, 25 to 500 rows per page or all, a column
  picker that is remembered per table, a copy button on each cell, and links
  from foreign keys to the rows they reference.
- **Row selection**: pick rows, or all rows that match the filter, and edit,
  clone, copy, export or delete them from a bar at the bottom. Results of your
  own SQL get the same actions when layers can prove that each row is one row
  of one table with its full primary key. Otherwise it offers copy and export
  and says why.
- **Edit rows** by primary key: update only the fields you changed, insert
  with DEFAULT or NULL per column. Every row edit and delete runs in a
  transaction and is rolled back unless exactly the expected number of rows is
  affected.
- **Table list** with row counts (exact for small tables, estimated for large
  ones) and sizes, and bulk actions: analyze, vacuum or optimize, truncate,
  drop. Destructive ones name the tables and ask first.
- **Structure**: columns with key and type badges, defaults, indexes and
  foreign keys. Dropdowns list routines, events, sequences and types, with SQL
  templates to create new ones.
- **SQL**: run one or more statements, see each result set, affected row counts
  and errors. EXPLAIN in one click. Optional read-only transaction.
- **SQL library**: recent queries and saved scripts with tags and search, kept
  in your browser, with JSON export and import.
- **Connect panel**: a shell command that asks for the password and writes an
  env file, and a prompt that tells an AI coding agent how to use it.
- **CSV export** of a table (with the current filter and sort), of selected
  rows or of a query result. Table and query exports stream, so large tables do
  not fill memory.
- **Light and dark** themes that follow your system setting.
- **One binary**, about 8 MB, with HTML, CSS and JS built in.

## Quick start

You need a Rust toolchain (1.94 or newer).

```sh
cargo install --git https://github.com/reneoun/layers
cp examples/layers.example.toml layers.toml   # or write your own
chmod 600 layers.toml
layers --config layers.toml
```

Open <http://127.0.0.1:7290>.

Without `--config` you can still connect with the form on the start page.

## Configuration

Saved connections live in a TOML file (see
[`examples/layers.example.toml`](examples/layers.example.toml)):

```toml
[[connection]]
name = "local-postgres"   # shown in the UI and used in URLs
engine = "postgres"       # "postgres" or "mysql" (MariaDB works too)
host = "127.0.0.1"
port = 5432               # optional; defaults to 5432 / 3306
user = "app"
password = "change-me"
database = "app"          # optional; PostgreSQL falls back to "postgres"
```

Command-line options (each also has an environment variable):

| Option | Environment | Default | Meaning |
| --- | --- | --- | --- |
| `--config <file>` | `LAYERS_CONFIG` | none | TOML file with saved connections |
| `--bind <addr>` | `LAYERS_BIND` | `127.0.0.1:7290` | Address and port to listen on |
| `--token <secret>` | `LAYERS_TOKEN` | none | Ask for this token before showing any page |
| `--allow-host <name>` | | | Extra host name accepted in the `Host` header (repeatable) |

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
- **Passwords** are never logged or shown. Connections opened from the form
  are kept in memory only. The server never sends a stored password to the
  browser. Keep your config file private (`chmod 600`; layers
  warns when other users can read it).
- The **SQL library** keeps the text of queries you run in the browser's local
  storage, including any values in them. Clear it on a shared computer.
- There is no TLS. If you expose layers beyond your machine, put it behind a
  reverse proxy with TLS and set a token.
- The SQL editor runs whatever you type. "Read-only" is a safety
  net for queries, not a sandbox: a `COMMIT` inside your script ends it.

## Roadmap

Planned, **not built yet**:

- **Plugin system**: add pages, actions and column renderers without forking.
- **AI-assisted SQL**: describe what you want, get a query to review, using a
  model and key you bring yourself.
- **Charts and visualisation** of query results.
- Personalisation: themes and saved layouts.
- CSV import, and export as SQL or JSON.
- Editing several rows at once.
- Moving and copying tables between databases.
- SQLite support.
- Prebuilt binaries and a Docker image.

Ideas and pull requests are welcome.

## Development

```sh
cargo test                    # unit tests
```

The integration tests need throwaway databases. They create and drop their
own tables (prefix `layers_t`), so never point them at real data:

```sh
docker run -d --name layers-test-pg -e POSTGRES_USER=tester -e POSTGRES_PASSWORD=testpw \
  -e POSTGRES_DB=app -p 127.0.0.1:55433:5432 postgres:18-alpine
docker run -d --name layers-test-mysql -e MYSQL_ROOT_PASSWORD=rootpw -e MYSQL_DATABASE=app \
  -e MYSQL_USER=tester -e MYSQL_PASSWORD=testpw -p 127.0.0.1:53307:3306 mysql:8.4

LAYERS_TEST_PG=tester:testpw@127.0.0.1:55433/app \
LAYERS_TEST_MYSQL=tester:testpw@127.0.0.1:53307/app \
cargo test
```

CI runs `cargo fmt --check`, `cargo clippy -D warnings` and all tests against
PostgreSQL 18 and MySQL 8.4.

How it works, briefly: axum serves server-rendered HTML (maud) with a little
vanilla JS. sqlx talks to the databases. Values are read back as text, so any
column type displays without per-type code. `src/catalog.rs` decides whether a
result row can be edited: the SQL must be a plain SELECT from one table, and the
server's own column metadata must say the same.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option. Unless you explicitly state otherwise, any contribution you
submit for inclusion in this work shall be dual licensed as above, without any
additional terms or conditions.

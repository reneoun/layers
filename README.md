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
- **Browse**: databases, schemas, tables and views with row counts (exact for
  small tables, estimated for large ones).
- **Table structure**: columns, types, nullability, defaults, identity and
  generated columns, indexes and foreign keys.
- **Row grid**: pagination, sort by any column, filter on one column or on all
  columns, NULLs shown as NULL.
- **Edit rows** by primary key: update only the fields you changed, insert
  with DEFAULT or NULL per column, delete with a confirmation. Every write runs
  in a transaction and is rolled back unless exactly the expected number of
  rows is affected.
- **SQL console**: run one or more statements, see each result set, affected
  row counts and errors. Optional read-only transaction. Ctrl+Enter runs.
- **CSV export** of a table (with the current filter and sort) or of a query
  result. Streams, so large tables do not fill memory.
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
- **SQL injection**: all row values go to the database as bind parameters.
  Table and column names are quoted for each engine. Sort and filter columns
  are checked against the real column list.
- **Content Security Policy**: no inline scripts or styles, no third-party
  requests, framing denied.
- **Passwords** are never logged or shown. Connections opened from the form
  are kept in memory only. Keep your config file private (`chmod 600`; layers
  warns when other users can read it).
- There is no TLS. If you expose layers beyond your machine, put it behind a
  reverse proxy with TLS and set a token.
- The SQL console runs whatever you type. "Read-only transaction" is a safety
  net for queries, not a sandbox: a `COMMIT` inside your script ends it.

## Roadmap

Planned, **not built yet**:

- **Plugin system**: add pages, actions and column renderers without forking.
- **AI-assisted SQL**: describe what you want, get a query to review, using a
  model and key you bring yourself.
- **Charts and visualisation** of query results.
- Personalisation: themes and saved layouts.
- Saved queries and query history.
- Follow foreign keys from a row to the rows it references.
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
vanilla JS. sqlx talks to the databases. Every value is read back as text, by
casting columns to text in prepared queries or through the text protocol in
the SQL console, so any column type displays without per-type code.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option. Unless you explicitly state otherwise, any contribution you
submit for inclusion in this work shall be dual licensed as above, without any
additional terms or conditions.

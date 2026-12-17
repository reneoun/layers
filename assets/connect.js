// Connect panel: how to reach this database from a terminal or an AI agent.
// The server never sends the password, so the command asks for it.
"use strict";

(() => {
  const { $, toast } = layers;
  const button = $("#connect-open");
  const panel = $("#connect");
  if (!button || !panel) return;

  const { engine, version, host, port, db, user, schema, name } = panel.dataset;
  const postgres = engine === "PostgreSQL";
  const key = name.replace(/[^A-Za-z0-9._-]+/g, "-").replace(/^[.-]+/, "") || "database";
  const dir = "~/.config/layers";
  const file = `${dir}/${key}.env`;

  /** Single-quote for the shell. */
  const quote = (s) => `'${s.replaceAll("'", "'\\''")}'`;
  const encode = (s) => encodeURIComponent(s).replace(/[!'()*]/g, (c) => `%${c.charCodeAt(0).toString(16).toUpperCase()}`);
  const address = host.includes(":") ? `[${host}]` : host;

  // printf writes each line as `KEY='value'`; values are data, never part of
  // the script. The loop percent-encodes the password byte by byte.
  const command = [
    "( umask 077; export LC_ALL=C",
    `printf '%s' ${quote(`Password for ${user}@${db}: `)}; IFS= read -rs pw; echo`,
    "enc=; s=$pw",
    "while [ -n \"$s\" ]; do c=${s%\"${s#?}\"}; s=${s#?}; case $c in [A-Za-z0-9._~-]) enc=$enc$c ;; *) enc=$enc$(printf '%%%02X' $(( $(printf '%d' \"'$c\") & 255 ))) ;; esac; done",
    "q() { printf \"%s='%s'\\n\" \"$1\" \"$(printf '%s' \"$2\" | sed \"s/'/'\\\\\\\\''/g\")\"; }",
    `mkdir -p ${dir} && chmod 700 ${dir} && {`,
    `q DB_CONNECTION ${postgres ? "pgsql" : "mysql"}`,
    `q DB_HOST ${quote(host)}`,
    `q DB_PORT ${port}`,
    `q DB_DATABASE ${quote(db)}`,
    `q DB_USERNAME ${quote(user)}`,
    "q DB_PASSWORD \"$pw\"",
    `q DATABASE_URL ${quote(`${postgres ? "postgresql" : "mysql"}://${encode(user)}:`)}"$enc"${quote(`@${address}:${port}/${encode(db)}`)}`,
    `} > ${file} && chmod 600 ${file} && echo "Wrote ${file}" )`,
  ].join("\n");

  const prompt = [
    "You can use a database for this task.",
    "",
    `- Database: ${db}${schema ? ` (schema ${schema})` : ""}, ${engine} ${version}, user ${user}, at ${address}:${port}.`,
    `- The connection settings are in ${file} (DB_HOST, DB_PORT, DB_DATABASE, DB_USERNAME, DB_PASSWORD, DATABASE_URL). Load them, then connect:`,
    `    set -a; source ${file}; set +a`,
    `    ${postgres ? 'psql "$DATABASE_URL"' : 'MYSQL_PWD="$DB_PASSWORD" mysql -h "$DB_HOST" -P "$DB_PORT" -u "$DB_USERNAME" "$DB_DATABASE"'}`,
    "- Never print, echo or log the password or DATABASE_URL, and never copy them into code, commits, files or chat. If the file is missing, ask me; do not guess credentials.",
    "- Run read-only queries only (SELECT, EXPLAIN, schema inspection) unless I explicitly ask for a write. Ask before any INSERT, UPDATE, DELETE or schema change.",
    `- Look at the schema before writing queries: ${postgres ? "\\dt, then \\d <table>" : "SHOW TABLES; then DESCRIBE <table>;"}.`,
    `- If you run on another machine than the database, open an SSH tunnel first: ssh -N -L ${port}:localhost:${port} <user>@<database-machine>`,
  ].join("\n");

  $("#connect-env").textContent = command;
  $("#connect-prompt").textContent = prompt;

  button.addEventListener("click", () => panel.showModal());
  panel.addEventListener("click", (ev) => { if (ev.target === panel) panel.close(); });

  // Ctrl+Shift+C hides the button and brings it back.
  document.addEventListener("keydown", (ev) => {
    if (!(ev.ctrlKey || ev.metaKey) || !ev.shiftKey || ev.key.toLowerCase() !== "c") return;
    ev.preventDefault();
    const hidden = document.documentElement.classList.toggle("connect-hidden");
    try { localStorage.setItem("layers:connect", hidden ? "hidden" : "shown"); } catch { /* not remembered */ }
    toast(hidden ? "Connect button hidden. Ctrl+Shift+C brings it back." : "Connect button shown.");
  });
})();

// SQL library: recent queries and saved scripts, kept in this browser only.
"use strict";

(() => {
  const { $, el, store, place, toast, copy, download, ask, openSql, plural } = layers;
  const button = $("#library-open");
  if (!button) return;

  const MAX_RECENT = 200;
  const FORMAT = "layers-sql-library";
  const read = (key) => { const v = store.get(key, []); return Array.isArray(v) ? v : []; };
  const write = (key, value) => {
    if (!store.set(key, value)) toast("The browser's storage is full or blocked; the library was not saved.", true);
  };
  const id = () => Date.now().toString(36) + Math.random().toString(36).slice(2, 8);
  const here = () => ({ conn: place.conn, db: place.db ?? "" });

  const prefs = store.get("library", {});
  const state = { tab: prefs.tab === "saved" ? "saved" : "recent", scope: prefs.scope === "all" ? "all" : "conn", query: "" };
  const remember = () => store.set("library", { tab: state.tab, scope: state.scope });

  function ago(time) {
    const minutes = Math.round((Date.now() - time) / 60000);
    if (minutes < 1) return "just now";
    if (minutes < 60) return `${minutes} min ago`;
    const hours = Math.round(minutes / 60);
    if (hours < 24) return `${hours} h ago`;
    const days = Math.round(hours / 24);
    return days < 7 ? `${plural(days, "day")} ago` : new Date(time).toLocaleDateString();
  }

  // ---- drawer -------------------------------------------------------------

  const action = (label, run, props = {}) => el("button", { type: "button", class: "ghost", onclick: run, ...props }, label);
  const tabs = ["recent", "saved"].map((name) => el("button", {
    type: "button", role: "tab", "data-tab": name, onclick: () => { state.tab = name; remember(); render(); },
  }));
  const search = el("input", { type: "search", placeholder: "Search SQL, names, tags", "aria-label": "Search the library" });
  const scope = el("select", { "aria-label": "Connections" },
    el("option", { value: "conn" }, "This connection"), el("option", { value: "all" }, "All connections"));
  scope.value = state.scope;
  const list = el("div", { class: "entries", role: "list" });
  const file = el("input", { type: "file", accept: ".json,application/json", hidden: true });
  const clear = action("Clear recent", async () => {
    if (!(await ask("Clear the recent queries?", { note: "Saved scripts stay.", yes: "Clear" }))) return;
    write("recent", []);
    render();
  });
  const drawer = el("aside", { id: "library", "aria-label": "SQL library", hidden: true },
    el("header", {}, el("h2", {}, "SQL library"), el("button", { type: "button", class: "icon", "aria-label": "Close", onclick: () => toggle(false) }, "×")),
    el("div", { class: "tabs", role: "tablist" }, ...tabs),
    el("div", { class: "search" }, search, scope),
    list,
    el("footer", {}, action("Export JSON", exportAll), action("Import JSON", () => file.click()), file, clear,
      el("p", { class: "muted small" }, "Stored in this browser only. Load never runs anything. Run uses the current connection.")));
  document.body.append(drawer);

  function render() {
    const inScope = (it) => state.scope === "all" || it.scope === "global" || it.conn === place.conn;
    const wanted = (it) => [it.sql, it.db, it.name, it.desc, ...(it.tags ?? [])].join(" ").toLowerCase().includes(state.query);
    for (const t of tabs) {
      const name = t.dataset.tab;
      t.textContent = `${name === "recent" ? "Recent" : "Saved"} ${read(name).filter(inScope).length}`;
      t.setAttribute("aria-selected", String(name === state.tab));
    }
    clear.hidden = state.tab !== "recent";
    const items = read(state.tab).filter((it) => inScope(it) && wanted(it));
    if (state.tab === "saved") items.sort((a, b) => b.time - a.time);
    list.replaceChildren(...items.map(entry));
    if (!items.length) {
      list.append(el("div", { class: "empty" }, state.query ? "Nothing matches."
        : state.tab === "recent" ? "Queries you run show up here." : "Use Save next to Run to keep a query here."));
    }
  }

  function entry(it) {
    const saved = state.tab === "saved";
    const where = it.scope === "global" ? "All connections" : [it.conn, it.db].filter(Boolean).join(" · ");
    const change = (fn) => { write("saved", fn(read("saved"))); render(); };
    return el("article", { role: "listitem" },
      saved ? el("strong", {}, it.name) : null,
      saved && it.desc ? el("p", {}, it.desc) : null,
      saved && it.tags?.length ? el("p", {}, ...it.tags.map((t) => el("span", { class: "badge" }, t))) : null,
      el("pre", {}, it.sql),
      el("p", { class: "muted small" },
        el("time", { datetime: new Date(it.time).toISOString(), title: new Date(it.time).toLocaleString() }, ago(it.time)), ` · ${where}`,
        saved ? null : it.error ? el("span", { class: "bad", title: it.error }, " · error") : ` · ${plural(it.rows ?? 0, "row")}`),
      el("div", { class: "actions" },
        action("Load", () => { toggle(false); openSql(it.sql); }),
        action("Run", () => { toggle(false); openSql(it.sql, true); }),
        action("Copy", () => copy(it.sql, "SQL copied")),
        ...(saved ? [
          action("Edit", () => edit(it)),
          action("Duplicate", () => change((all) => [...all, { ...it, id: id(), name: `${it.name} (copy)`, time: Date.now() }])),
          action("Delete", async () => {
            if (await ask(`Delete “${it.name}”?`, { yes: "Delete" })) change((all) => all.filter((x) => x.id !== it.id));
          }),
        ] : [action("Save", () => edit({ sql: it.sql }))])));
  }

  function toggle(open) {
    drawer.hidden = !open;
    button.setAttribute("aria-expanded", String(open));
    if (open) { render(); search.focus(); }
  }

  button.addEventListener("click", () => toggle(drawer.hidden));
  search.addEventListener("input", () => { state.query = search.value.trim().toLowerCase(); render(); });
  scope.addEventListener("change", () => { state.scope = scope.value; remember(); render(); });

  // ---- save and edit -------------------------------------------------------

  function edit(it) {
    const field = (label, node) => el("label", {}, label, node);
    const name = el("input", { required: true, maxlength: 120, placeholder: "Orders per day" });
    const desc = el("input", { maxlength: 300 });
    const tags = el("input", { maxlength: 200, placeholder: "comma, separated" });
    const sql = el("textarea", { rows: 6, spellcheck: "false", required: true });
    const where = el("select", {}, el("option", { value: "conn" }, `This connection (${place.conn})`), el("option", { value: "global" }, "All connections"));
    name.value = it.name ?? "";
    desc.value = it.desc ?? "";
    tags.value = (it.tags ?? []).join(", ");
    sql.value = it.sql;
    where.value = it.scope ?? "conn";
    const form = el("form", {}, el("h2", {}, it.id ? "Edit saved SQL" : "Save SQL"),
      field("Name", name), field("Description", desc), field("Tags", tags), field("SQL", sql), field("Available in", where),
      el("div", { class: "actions" }, el("button", { type: "submit" }, "Save"), action("Cancel", () => dialog.close())));
    const dialog = el("dialog", { "aria-label": "Save SQL", onclose: () => dialog.remove() }, form);
    form.addEventListener("submit", (ev) => {
      ev.preventDefault();
      // Editing keeps the script's own connection unless it was global before.
      const owner = it.id && it.scope !== "global" ? { conn: it.conn, db: it.db } : here();
      const entry = {
        id: it.id ?? id(), name: name.value.trim(), desc: desc.value.trim(), sql: sql.value.trim(), scope: where.value,
        tags: tags.value.split(",").map((t) => t.trim()).filter(Boolean), ...owner, time: Date.now(),
      };
      if (!entry.name || !entry.sql) { toast("A name and SQL are needed.", true); return; }
      write("saved", [...read("saved").filter((x) => x.id !== entry.id), entry]);
      dialog.close();
      state.tab = "saved";
      remember();
      render();
      toast(`Saved “${entry.name}”`);
    });
    document.body.append(dialog);
    dialog.showModal();
    name.focus();
  }

  // ---- import and export -----------------------------------------------------

  function exportAll() {
    const data = { format: FORMAT, version: 1, recent: read("recent"), saved: read("saved") };
    download(`layers-sql-library-${new Date().toISOString().slice(0, 10)}.json`, "application/json", JSON.stringify(data, null, 2));
  }

  file.addEventListener("change", async () => {
    try {
      const data = JSON.parse(await file.files[0].text());
      if (data?.format !== FORMAT || !Array.isArray(data.recent) || !Array.isArray(data.saved)) throw new Error("this is not a layers library file");
      const valid = (x, ...keys) => x && Number.isFinite(x.time) && ["id", "sql", "conn", ...keys].every((k) => typeof x[k] === "string") &&
        (x.tags === undefined || (Array.isArray(x.tags) && x.tags.every((t) => typeof t === "string")));
      // The newest version of an entry wins.
      const merge = (mine, theirs) => {
        const all = new Map(mine.map((x) => [x.id, x]));
        for (const x of theirs) if (!(all.get(x.id)?.time >= x.time)) all.set(x.id, x);
        return [...all.values()].sort((a, b) => b.time - a.time);
      };
      const saved = data.saved.filter((x) => valid(x, "name"));
      const recent = data.recent.filter((x) => valid(x));
      write("saved", merge(read("saved"), saved));
      write("recent", merge(read("recent"), recent).slice(0, MAX_RECENT));
      render();
      toast(`Imported ${saved.length} saved and ${recent.length} recent`);
    } catch (e) {
      toast(`Import failed: ${e.message}`, true);
    }
    file.value = "";
  });

  layers.library = {
    record(sql, { rows, error }) {
      const all = read("recent");
      const entry = { id: id(), sql: sql.trim(), ...here(), rows: Number(rows ?? 0), error: error?.slice(0, 300), time: Date.now() };
      const last = all[0];
      if (last && last.sql === entry.sql && last.conn === entry.conn && last.db === entry.db) all.shift();
      write("recent", [entry, ...all].slice(0, MAX_RECENT));
      if (!drawer.hidden) render();
    },
    save(sql) {
      if (sql.trim()) edit({ sql });
      else toast("The editor is empty.");
    },
    /** Close the drawer; false when it was not open. */
    close() {
      if (drawer.hidden) return false;
      toggle(false);
      button.focus();
      return true;
    },
  };
})();

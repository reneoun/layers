// layers: sidebar, workbench, row and table selection.
"use strict";

const layers = (() => {
  const root = document.documentElement;
  const $ = (sel, from = document) => from.querySelector(sel);
  const $$ = (sel, from = document) => [...from.querySelectorAll(sel)];
  const place = document.body.dataset;

  const storage = (area) => ({
    get(key, fallback = null) {
      try { return JSON.parse(area().getItem("layers:" + key)) ?? fallback; } catch { return fallback; }
    },
    set(key, value) {
      try { area().setItem("layers:" + key, JSON.stringify(value)); return true; } catch { return false; }
    },
    take(key) {
      const value = this.get(key);
      try { area().removeItem("layers:" + key); } catch { /* nothing stored */ }
      return value;
    },
  });
  const store = storage(() => localStorage);
  const tab = storage(() => sessionStorage);

  /** Make an element. Text is always set as text, never as HTML. */
  function el(name, props = {}, ...children) {
    const node = document.createElement(name);
    for (const [k, v] of Object.entries(props)) {
      if (k.startsWith("on")) node.addEventListener(k.slice(2), v);
      else if (v === true) node.setAttribute(k, "");
      else if (v !== false && v != null) node.setAttribute(k, v);
    }
    node.append(...children.filter((c) => c != null));
    return node;
  }

  const number = (n) => Number(n).toLocaleString("en");
  const plural = (n, word) => `${number(n)} ${word}${n === 1 ? "" : "s"}`;

  // ---- messages -----------------------------------------------------------

  function expire(node) {
    node.addEventListener("click", () => node.remove());
    if (!node.classList.contains("bad")) setTimeout(() => node.remove(), 4000);
  }
  function toast(text, bad = false) {
    const node = el("div", { class: bad ? "toast bad" : "toast", role: bad && "alert", title: "Click to close" }, text);
    $("#toasts").append(node);
    expire(node);
  }
  $$("#toasts .toast").forEach(expire);

  async function copy(text, what = "Copied") {
    try {
      if (navigator.clipboard) await navigator.clipboard.writeText(text);
      else {
        // Plain HTTP on another host has no clipboard API.
        const area = el("textarea", { class: "offscreen" });
        area.value = text;
        document.body.append(area);
        area.select();
        const ok = document.execCommand("copy");
        area.remove();
        if (!ok) throw new Error("refused");
      }
      toast(what);
    } catch {
      toast("The browser refused to copy.", true);
    }
  }

  function download(name, type, text) {
    const url = URL.createObjectURL(new Blob([text], { type }));
    const a = el("a", { href: url, download: name });
    document.body.append(a);
    a.click();
    a.remove();
    setTimeout(() => URL.revokeObjectURL(url), 1000);
  }

  /** Ask a yes/no question. `items` are listed below it. */
  function ask(question, { items = [], note = "This cannot be undone.", yes = "Yes", danger = true } = {}) {
    return new Promise((resolve) => {
      const dialog = el("dialog", { class: "ask", "aria-label": question },
        el("form", { method: "dialog" },
          el("h2", {}, question),
          items.length ? el("ul", {}, ...items.slice(0, 50).map((i) => el("li", {}, i)),
            items.length > 50 ? el("li", {}, `and ${number(items.length - 50)} more`) : null) : null,
          note ? el("p", {}, note) : null,
          el("div", { class: "actions" },
            el("button", { class: "ghost", value: "no", autofocus: true }, "Cancel"),
            el("button", { class: danger ? "danger" : "", value: "yes" }, yes))));
      dialog.addEventListener("close", () => {
        dialog.remove();
        resolve(dialog.returnValue === "yes");
      });
      document.body.append(dialog);
      dialog.showModal();
    });
  }

  // ---- sidebar ------------------------------------------------------------

  const narrow = matchMedia("(max-width: 800px)");
  function sidebarOpen() {
    return narrow.matches ? root.classList.contains("side-open") : !root.classList.contains("side-hidden");
  }
  function toggleSidebar(open = !sidebarOpen()) {
    if (narrow.matches) root.classList.toggle("side-open", open);
    else {
      root.classList.toggle("side-hidden", !open);
      // Plain text, because boot.js compares it as is.
      try { localStorage.setItem("layers:side", open ? "shown" : "hidden"); } catch { /* not remembered */ }
    }
    showSidebarState();
    if (open && narrow.matches) $("#side select")?.focus();
  }
  function showSidebarState() {
    $("#side-toggle").setAttribute("aria-expanded", sidebarOpen());
  }
  $("#side-toggle").addEventListener("click", () => toggleSidebar());
  $("#scrim").addEventListener("click", () => toggleSidebar(false));
  narrow.addEventListener("change", showSidebarState);
  showSidebarState();

  // ---- prefix tree -----------------------------------------------------------

  const TREE = { group: 2, sub: 3, subParent: 6 };

  /** Group snake_case names: `{item}` for a table, `{key, kids}` for a group. */
  function groupNames(names) {
    const by = (list, keyOf, min, max = Infinity) => {
      const count = new Map();
      for (const n of list) count.set(keyOf(n), (count.get(keyOf(n)) ?? 0) + 1);
      const made = new Map();
      const out = [];
      for (const n of list) {
        const key = keyOf(n);
        if (key === null || count.get(key) < min || count.get(key) >= max) { out.push(n); continue; }
        if (!made.has(key)) { made.set(key, { key, kids: [] }); out.push(made.get(key)); }
        made.get(key).kids.push(n);
      }
      return out;
    };
    const first = (n) => { const i = n.name.indexOf("_"); return i > 0 ? n.name.slice(0, i) : n.name; };
    const second = (n) => { const [a, b] = n.name.split("_"); return a && b ? `${a}_${b}` : null; };
    const top = by(names.map((name, item) => ({ name, item })), first, TREE.group);
    for (const g of top) {
      if (g.kids?.length >= TREE.subParent) g.kids = by(g.kids, second, TREE.sub, g.kids.length);
    }
    return top;
  }
  const groupsIn = (nodes) => nodes.flatMap((n) => (n.kids ? [n, ...groupsIn(n.kids)] : []));
  const itemsIn = (node) => (node.kids ? node.kids.flatMap(itemsIn) : [node.item]);

  const trees = [];
  /** Shared state of a tree: mode, open groups, filter. `draw` renders it. */
  function makeTree(where, filterBox, draw) {
    const key = ["tree", place.conn, place.db, place.schema, where].join("|");
    const tree = {
      open: new Set(store.get(key, [])),
      flat: false,
      query: "",
      nodes: [],
      isOpen: (g) => tree.query !== "" || tree.open.has(g.key) || g.kids.some((k) => holds(k, tree.current)),
      shut: new Set(),
      toggle(g) {
        const open = tree.shows(g);
        // The group of the current table opens by itself and is not remembered.
        tree.shut[open ? "add" : "delete"](g.key);
        tree.open[open ? "delete" : "add"](g.key);
        store.set(key, [...tree.open]);
        draw(tree);
      },
      shows: (g) => tree.query !== "" || (!tree.shut.has(g.key) && tree.isOpen(g)),
      all(open) {
        const groups = groupsIn(tree.nodes);
        tree.open = new Set(open ? groups.map((g) => g.key) : []);
        tree.shut = new Set(open ? [] : groups.map((g) => g.key));
        store.set(key, [...tree.open]);
        draw(tree);
      },
      render() {
        tree.flat = store.get("tree-mode") === "flat";
        const controls = $(`.treectl[data-tree="${where}"]`);
        for (const b of $$("[data-mode]", controls)) b.setAttribute("aria-pressed", (b.dataset.mode === "flat") === tree.flat);
        for (const b of $$("[data-all]", controls)) b.disabled = tree.flat;
        draw(tree);
      },
    };
    const holds = (node, item) => item !== undefined && itemsIn(node).includes(item);
    $(`.treectl[data-tree="${where}"]`).addEventListener("click", (ev) => {
      const b = ev.target.closest("button");
      if (b?.dataset.mode) {
        store.set("tree-mode", b.dataset.mode);
        trees.forEach((t) => t.render());
      } else if (b) tree.all(b.dataset.all === "1");
    });
    filterBox.addEventListener("input", () => {
      tree.query = filterBox.value.trim().toLowerCase();
      draw(tree);
    });
    trees.push(tree);
    return tree;
  }
  const matches = (tree, name) => name.toLowerCase().includes(tree.query);
  function groupCount(tree, g, names) {
    const all = itemsIn(g);
    const shown = all.filter((i) => matches(tree, names[i])).length;
    return { shown, text: tree.query ? `${shown}/${all.length}` : String(all.length) };
  }

  // The sidebar list.
  let sideItems = [];
  function readSidebar(list) {
    sideItems = $$("li[data-name]", list);
    const at = sideItems.findIndex((li) => $("[aria-current]", li));
    sideTree.current = at < 0 ? undefined : at;
    sideTree.nodes = groupNames(sideItems.map((li) => li.dataset.name));
    sideTree.render();
  }
  const sideTree = $("#side-tables") && makeTree("side", $("#side-filter"), (tree) => {
    const list = $("#side-tables");
    const names = sideItems.map((li) => li.dataset.name);
    const focused = document.activeElement?.closest?.("#side-tables [data-group]")?.dataset.group;
    const draw = (nodes, into) => {
      for (const n of nodes) {
        if (!n.kids) {
          const li = sideItems[n.item];
          li.hidden = !matches(tree, names[n.item]);
          into.append(li);
          continue;
        }
        const { shown, text } = groupCount(tree, n, names);
        if (!shown) continue;
        const open = tree.shows(n);
        const kids = el("ul", { hidden: !open });
        into.append(el("li", { class: "group" },
          el("button", { type: "button", "data-group": n.key, "aria-expanded": String(open), onclick: () => tree.toggle(n) },
            el("span", { class: "chevron", "aria-hidden": "true" }), el("span", {}, n.key, el("i", {}, "_")), el("span", { class: "count" }, text)),
          kids));
        draw(n.kids, kids);
      }
    };
    list.replaceChildren();
    draw(tree.flat ? names.map((name, item) => ({ name, item })) : tree.nodes, list);
    if (focused) $(`[data-group="${CSS.escape(focused)}"]`, list)?.focus();
    drawPins();
  });

  // ---- starred and recently visited ---------------------------------------------
  // Kept in this browser only, per connection, database and schema: the same
  // table name can exist in several schemas. The server keeps no state.

  const PINS = { starred: 500, recent: 8 };
  const pinScope = [place.conn, place.db, place.schema].join("|");
  const pinKey = (what) => [what, pinScope].join("|");
  /** A stored list of table names, cleaned up: old or broken data reads as empty. */
  function pinned(what) {
    const value = store.get(pinKey(what), []);
    if (!Array.isArray(value)) return [];
    return [...new Set(value.filter((n) => typeof n === "string" && n !== ""))].slice(0, PINS[what]);
  }
  const keepPins = (what, list) => store.set(pinKey(what), list.slice(0, PINS[what]));
  const pinOpen = (what) => store.get(["pins-open", what].join("|"), true) !== false;

  function pinSection(what, label, list, byName, extra) {
    // Tables that are gone stay stored, in case they come back, but are not shown.
    const shown = list.filter((n) => byName.has(n));
    if (!shown.length) return null;
    const visible = shown.filter((n) => matches(sideTree, n));
    if (sideTree.query && !visible.length) return null;
    const open = pinOpen(what) || sideTree.query !== "";
    const items = el("ul", { hidden: !open });
    for (const name of visible) {
      const li = byName.get(name).cloneNode(true);
      li.removeAttribute("data-name");
      li.hidden = false;
      li.dataset.pin = name;
      items.append(li);
    }
    const count = sideTree.query ? `${visible.length}/${shown.length}` : String(shown.length);
    return el("section", { class: "pins", "data-section": what, "aria-label": label },
      el("div", { class: "pins-head" },
        el("button", { type: "button", class: "pins-toggle", "aria-expanded": String(open), onclick: () => {
          store.set(["pins-open", what].join("|"), !open);
          drawPins();
        } },
          el("span", { class: "chevron", "aria-hidden": "true" }), el("span", {}, label), el("span", { class: "count" }, count)),
        extra),
      items);
  }

  function drawPins() {
    const box = $("#side-pins");
    if (!box) return;
    const starred = pinned("starred");
    const on = new Set(starred);
    for (const b of $$("[data-star]")) {
      b.setAttribute("aria-pressed", String(on.has(b.dataset.star)));
      b.title = on.has(b.dataset.star) ? "Unstar" : "Star";
    }
    // Put the focus back where it was after the sections are rebuilt.
    const active = document.activeElement;
    const was = active && box.contains(active)
      ? { section: active.closest("[data-section]")?.dataset.section, star: active.dataset.star, pin: active.closest("[data-pin]")?.dataset.pin, toggle: active.matches(".pins-toggle, .pins-clear") }
      : null;
    const byName = new Map(sideItems.map((li) => [li.dataset.name, li]));
    const clear = el("button", { type: "button", class: "pins-clear", onclick: () => {
      keepPins("recent", []);
      drawPins();
      $("#side-filter").focus();
    } }, "Clear");
    box.replaceChildren(...[
      pinSection("starred", "Starred", starred, byName),
      pinSection("recent", "Recently visited", pinned("recent"), byName, clear),
    ].filter(Boolean));
    if (!was) return;
    const section = was.section && $(`[data-section="${was.section}"]`, box);
    const target = (was.star && section && $(`[data-star="${CSS.escape(was.star)}"]`, section))
      || (was.pin && !was.star && !was.toggle && section && $(`[data-pin="${CSS.escape(was.pin)}"] a`, section))
      || (was.toggle && section && $(`.${active.className.split(" ")[0]}`, section))
      || (section && $(".pins-toggle", section))
      || (was.star && $(`#side-tables [data-star="${CSS.escape(was.star)}"]`))
      || $("#side-filter");
    target?.focus({ preventScroll: true });
  }

  document.addEventListener("click", (ev) => {
    const b = ev.target.closest?.("[data-star]");
    if (!b || !$("#side-pins")) return;
    ev.preventDefault();
    const name = b.dataset.star;
    const list = pinned("starred");
    keepPins("starred", list.includes(name) ? list.filter((n) => n !== name) : [...list, name]);
    drawPins();
  });

  if (sideTree) {
    // Opening a table page puts it first in Recently visited.
    if (place.table && $(`#side-tables li[data-name="${CSS.escape(place.table)}"]`)) {
      keepPins("recent", [place.table, ...pinned("recent").filter((n) => n !== place.table)]);
    }
    readSidebar($("#side-tables"));
    // Keep the list where it was between pages.
    const nav = $("nav.tables");
    const where = ["scroll", place.conn, place.db, place.schema].join("|");
    nav.scrollTop = tab.get(where, 0);
    $("[aria-current]", nav)?.scrollIntoView({ block: "nearest" });
    addEventListener("pagehide", () => tab.set(where, nav.scrollTop));
    $("#side-filter").addEventListener("keydown", (ev) => {
      if (ev.key !== "Enter") return;
      const first = sideItems.find((li) => !li.hidden);
      if (first) $("a", first).click();
    });
  }

  // ---- list of tables ----------------------------------------------------------

  function tableList(table) {
    const form = $("#tables-form");
    const body = table.tBodies[0];
    const rows = [...body.rows];
    const names = rows.map((r) => r.dataset.name);
    const box = (i) => $("input", rows[i]);
    let sort = { key: "name", down: false };

    const size = (n) => {
      for (const unit of ["B", "KB", "MB", "GB"]) {
        if (n < 1024) return `${unit === "B" || n >= 100 ? Math.round(n) : n.toFixed(1)} ${unit}`;
        n /= 1024;
      }
      return `${n.toFixed(1)} TB`;
    };
    const sum = (g, key) => itemsIn(g).reduce((a, i) => a + Number(rows[i].dataset[key] ?? 0), 0);
    const approx = (g) => itemsIn(g).some((i) => "approx" in rows[i].dataset && "rows" in rows[i].dataset);

    function order() {
      const value = (i) => {
        const v = rows[i].dataset[sort.key];
        return sort.key === "name" || sort.key === "kind" ? v : Number(v ?? -1);
      };
      const list = names.map((_, i) => i).sort((a, b) => {
        const [x, y] = [value(a), value(b)];
        const c = typeof x === "number" ? x - y : x < y ? -1 : x > y ? 1 : 0;
        return (sort.down ? -c : c) || a - b;
      });
      return list;
    }

    const tree = makeTree("grid", $("#grid-filter"), () => {
      const focused = document.activeElement?.closest?.("tr.group")?.dataset.group;
      const listed = order();
      const real = (n) => (n.kids ? { key: n.key, kids: n.kids.map(real) } : { name: n.name, item: listed[n.item] });
      tree.nodes = groupNames(listed.map((i) => names[i])).map(real);
      body.replaceChildren();
      const draw = (nodes, depth, visible) => {
        for (const n of nodes) {
          if (!n.kids) {
            rows[n.item].hidden = !visible || !matches(tree, names[n.item]);
            rows[n.item].dataset.depth = depth;
            body.append(rows[n.item]);
            continue;
          }
          const { shown, text } = groupCount(tree, n, names);
          const open = tree.shows(n);
          const tick = el("input", { type: "checkbox", "aria-label": `Select all tables in ${n.key}` });
          tick.addEventListener("change", () => {
            for (const i of itemsIn(n)) if (matches(tree, names[i])) box(i).checked = tick.checked;
            changed();
          });
          body.append(el("tr", { class: "group", "data-group": n.key, "data-depth": depth, hidden: !visible || !shown },
            el("td", { class: "pick" }, tick),
            el("td", { class: "name", colspan: 2 }, el("button", { type: "button", "aria-expanded": String(open), onclick: () => tree.toggle(n) },
              el("span", { class: "chevron", "aria-hidden": "true" }), el("span", {}, n.key, el("i", {}, "_")), el("span", { class: "count" }, text))),
            el("td", { class: "num muted" }, (approx(n) ? "≈ " : "") + number(sum(n, "rows"))),
            el("td", { class: "num muted" }, size(sum(n, "data"))),
            el("td", { class: "num muted" }, size(sum(n, "index")))));
          draw(n.kids, depth + 1, visible && open);
        }
      };
      draw(tree.flat ? listed.map((item) => ({ item })) : tree.nodes, 0, true);
      if (focused) $(`tr.group[data-group="${CSS.escape(focused)}"] button`, body)?.focus();
      changed();
    });

    function changed() {
      for (const tr of $$("tr.group", body)) {
        const g = groupsIn(tree.nodes).find((n) => n.key === tr.dataset.group);
        const on = itemsIn(g).filter((i) => box(i).checked).length;
        const tick = $("input", tr);
        tick.checked = on === itemsIn(g).length;
        tick.indeterminate = on > 0 && !tick.checked;
      }
      const picked = rows.filter((r) => $("input", r).checked);
      const all = $("[data-pick-all]", table);
      all.checked = picked.length === rows.length;
      all.indeterminate = picked.length > 0 && !all.checked;
      const other = picked.find((r) => r.dataset.kind !== "table");
      const actions = JSON.parse(form.dataset.actions).map(([key, label, danger]) => {
        const off = key !== "drop" && other ? `${other.dataset.name} is a ${other.dataset.kind}` : "";
        return el("button", {
          type: "button", class: danger ? "danger" : "ghost", disabled: off !== "", title: off || null,
          onclick: async () => {
            const items = picked.map((r) => r.dataset.name);
            if (danger && !(await ask(`${label} ${plural(items.length, "table")}?`, { items, yes: label }))) return;
            form.append(el("input", { type: "hidden", name: "action", value: key }),
              el("input", { type: "hidden", name: "confirmed", value: danger ? "1" : "" }));
            form.submit();
          },
        }, label);
      });
      bar(picked.length ? [el("strong", {}, `${plural(picked.length, "table")} selected`), ...actions] : null, () => {
        for (const r of rows) $("input", r).checked = false;
        changed();
      });
    }

    $("[data-pick-all]", table).addEventListener("change", (ev) => {
      rows.forEach((r, i) => { if (matches(tree, names[i])) $("input", r).checked = ev.target.checked; });
      changed();
    });
    body.addEventListener("change", (ev) => { if (ev.target.name === "table") changed(); });
    for (const th of $$("th[data-sort]", table)) {
      const b = el("button", { type: "button", class: "plain" }, th.textContent);
      b.addEventListener("click", () => {
        const key = th.dataset.sort;
        // Numbers start with the largest.
        sort = { key, down: sort.key === key ? !sort.down : key !== "name" && key !== "kind" };
        for (const other of $$("th[data-sort]", table)) other.removeAttribute("aria-sort");
        th.setAttribute("aria-sort", sort.down ? "descending" : "ascending");
        tree.render();
      });
      th.replaceChildren(b);
    }
    form.addEventListener("submit", (ev) => ev.preventDefault());
    // The browser may restore ticks after going back.
    addEventListener("pageshow", changed);
    tree.render();
  }

  // ---- floating bar ---------------------------------------------------------

  let clearSelection = null;
  function bar(content, clear) {
    const node = $("#bar");
    clearSelection = content && clear;
    document.body.classList.toggle("bar-open", Boolean(content));
    if (!content) { node.classList.remove("on"); node.hidden = true; return; }
    const focused = node.contains(document.activeElement) ? document.activeElement.textContent : null;
    node.replaceChildren(...content, el("button", { type: "button", class: "ghost", title: "Clear selection (Esc)", onclick: clear }, "Clear"));
    if (node.hidden) {
      node.hidden = false;
      node.getBoundingClientRect(); // start the slide from below
    }
    node.classList.add("on");
    if (focused) $$("button", node).find((b) => b.textContent === focused)?.focus();
  }

  // ---- editor -----------------------------------------------------------------

  const editor = $("#editor");
  const sql = $("#sql");
  let settled = sql?.defaultValue ?? ""; // the SQL that the results below belong to

  function grow() {
    if (!sql) return;
    sql.rows = Math.min(16, Math.max(3, sql.value.split("\n").length));
  }
  function setSql(text) {
    if (!sql) return false;
    sql.value = text;
    grow();
    sql.focus();
    sql.scrollIntoView({ block: "nearest" });
    return true;
  }
  /** Filters, sorting and paging replace the SQL: ask before dropping edits. */
  async function mayReplaceSql() {
    return !sql || !place.table || sql.value === settled ||
      ask("Replace the edited SQL?", { note: "Your changes in the editor were not run and will be lost.", yes: "Replace", danger: false });
  }

  async function run(explain = false) {
    if (!editor || editor.classList.contains("busy")) return;
    const text = sql.value;
    if (!text.trim()) { toast("The editor is empty."); return; }
    const body = new URLSearchParams(new FormData(editor));
    if (explain) body.set("explain", "1");
    const buttons = $$("button", editor);
    editor.classList.add("busy");
    buttons.forEach((b) => { b.disabled = true; });
    const status = $(".run", editor);
    status.setAttribute("aria-busy", "true");
    try {
      const response = await fetch(editor.action, { method: "POST", body });
      const page = new DOMParser().parseFromString(await response.text(), "text/html");
      const fresh = $("#results", page);
      if (!fresh) throw new Error($(".error", page)?.textContent ?? `The server answered ${response.status}.`);
      settled = text;
      $("#results").replaceWith(document.adoptNode(fresh));
      const reset = $("#sql-reset");
      if (reset) reset.hidden = false;
      const list = $("#side-tables", page);
      if (sideTree && list && $$("li", list).map((li) => li.dataset.name).join("\n") !== sideItems.map((li) => li.dataset.name).join("\n")) {
        readSidebar(document.adoptNode(list));
      }
      results();
      if (!explain) layers.library?.record(text, fresh.dataset);
    } catch (e) {
      $("#results").replaceChildren(el("div", { class: "error", role: "alert" },
        e instanceof TypeError ? "The layers server does not answer." : e.message));
      bar(null);
    } finally {
      editor.classList.remove("busy");
      buttons.forEach((b) => { b.disabled = false; });
      status.removeAttribute("aria-busy");
    }
  }

  if (editor) {
    grow();
    sql.addEventListener("input", grow);
    sql.addEventListener("keydown", (ev) => {
      if (ev.key === "Enter" && (ev.ctrlKey || ev.metaKey)) { ev.preventDefault(); run(); }
    });
    editor.addEventListener("submit", (ev) => {
      if (ev.submitter && "native" in ev.submitter.dataset) return;
      ev.preventDefault();
      run(ev.submitter?.name === "explain");
    });
    $("#sql-save").addEventListener("click", () => layers.library?.save(sql.value));
    $("#sql-reset")?.addEventListener("click", async (ev) => {
      ev.preventDefault();
      if (await mayReplaceSql()) location.assign(ev.target.href);
    });
  }

  /** Put SQL in an editor, here or on the SQL page. It runs only with `go`. */
  function openSql(text, go = false) {
    if (setSql(text)) {
      if (go) run();
      else toast("Loaded into the editor. Nothing ran yet.");
      return;
    }
    tab.set("load", { text, go });
    location.assign(place.sqlUrl);
  }

  // ---- results ------------------------------------------------------------------

  const columnsSheet = new CSSStyleSheet();
  document.adoptedStyleSheets = [...document.adoptedStyleSheets, columnsSheet];

  /** The text of a cell; null for NULL. */
  function cellText(td) {
    if (td.classList.contains("null")) return null;
    return td.dataset.full ?? ($("a.ref", td) ? $("a.ref", td).textContent.replace(/ ↗$/, "") : td.textContent);
  }

  function results() {
    const box = $("#results");
    if (!box) return;
    columnsSheet.replaceSync("");
    const table = $("table.data", box);
    bar(null);
    if (!table || $$("table.data", box).length > 1) {
      // Several results: rows of different tables cannot be picked together.
      $$("input[type=checkbox]", box).forEach((c) => { if (c.closest("table")) c.hidden = true; });
      return;
    }
    const names = $$("thead th[data-col]", table).map((th) => th.dataset.col);
    columnPicker(box, names);
    rowPicker(box, table, names);
  }

  function columnPicker(box, names) {
    const menu = $("details.columns", box);
    if (!menu) return;
    const key = box.dataset.base && `cols|${box.dataset.base}`;
    const key2 = key ?? (box.dataset.custom === undefined && `cols|${location.pathname.replace(/\/data$/, "")}`);
    let hidden = new Set((key2 && store.get(key2, [])) || []);
    const boxes = names.map((name) => {
      const input = el("input", { type: "checkbox" });
      input.checked = !hidden.has(name);
      input.addEventListener("change", () => { hidden[input.checked ? "delete" : "add"](name); apply(true); });
      return input;
    });
    const all = (show) => {
      hidden = new Set(show ? [] : names);
      boxes.forEach((b) => { b.checked = show; });
      apply(true);
    };
    function apply(save) {
      const at = names.map((n, i) => (hidden.has(n) ? i + 2 : 0)).filter(Boolean);
      const first = names.findIndex((n) => !hidden.has(n)) + 2;
      columnsSheet.replaceSync(
        at.map((i) => `table.data tr > :nth-child(${i}) { display: none; }`).join("\n") +
        (first > 2 ? `\ntable.data tr > :nth-child(${first}) { position: sticky; left: var(--pick); z-index: 1; }` +
          `\ntable.data thead th:nth-child(${first}) { z-index: 3; }` : ""));
      const shown = names.filter((n) => !hidden.has(n)).length;
      $("summary", menu).textContent = shown < names.length ? `Columns ${shown}/${names.length}` : "Columns";
      if (save && key2) store.set(key2, [...hidden]);
    }
    $(".pop", menu).replaceChildren(
      el("div", { class: "actions" },
        el("button", { type: "button", class: "ghost", onclick: () => all(true) }, "Show all"),
        el("button", { type: "button", class: "ghost", onclick: () => all(false) }, "Hide all")),
      ...names.map((name, i) => el("label", { class: "check" }, boxes[i], name)));
    menu.hidden = false;
    apply(false);
  }

  function csv(rows) {
    const quote = (v) => (v === null ? "" : /[",\r\n]|^$/.test(v) ? `"${v.replaceAll('"', '""')}"` : v);
    return rows.map((r) => r.map(quote).join(",")).join("\r\n") + "\r\n";
  }

  function rowPicker(box, table, names) {
    const { base, reason, total, state } = box.dataset;
    const inTable = total !== undefined;
    const body = table.tBodies[0];
    const head = $("[data-pick-all]", table);
    const ticks = () => $$("td.pick input", body);
    let everything = false;
    let last = null;

    const post = (path, fields, scripted) => {
      const data = new URLSearchParams([["_csrf", place.csrf], ...fields]);
      if (scripted) return fetch(base + path, { method: "POST", body: data, headers: { "X-Layers": "1" } });
      const form = el("form", { method: "post", action: base + path, hidden: true },
        ...[...data].map(([name, value]) => el("input", { type: "hidden", name, value })));
      document.body.append(form);
      form.submit();
      form.remove();
      return null;
    };

    function changed() {
      const all = ticks();
      const rows = all.filter((t) => t.checked).map((t) => t.closest("tr"));
      if (rows.length < all.length) everything = false;
      for (const t of all) t.closest("tr").classList.toggle("picked", t.checked);
      head.checked = rows.length > 0 && rows.length === all.length;
      head.indeterminate = rows.length > 0 && rows.length < all.length;
      if (!rows.length) { bar(null); return; }

      const count = everything ? Number(total) : rows.length;
      const keys = rows.map((r) => r.dataset.key);
      const mapped = base !== undefined && keys.every(Boolean);
      const content = [el("strong", {}, `${plural(count, "row")} selected`)];
      const add = (label, run, props = {}) => content.push(el("button", { type: "button", class: "ghost", onclick: run, ...props }, label));

      if (inTable && !everything && rows.length === all.length && Number(total) > all.length) {
        add(`Select all ${number(total)} rows`, () => { everything = true; changed(); });
      }
      if (mapped) {
        const one = rows.length === 1 && !everything;
        const edit = (clone) => {
          const q = new URLSearchParams(JSON.parse(keys[0]).map((k) => ["k", k]));
          if (state) q.set("ret", state);
          if (clone) q.set("clone", "1");
          location.assign(`${base}/edit?${q}`);
        };
        const why = one ? null : "Select a single row";
        add("Edit", () => edit(false), { disabled: !one, title: why });
        add("Clone", () => edit(true), { disabled: !one, title: why });
      }
      if (!everything) {
        add("Copy", () => {
          const tsv = (v) => (v === null ? "NULL" : /[\t\r\n"]/.test(v) ? `"${v.replaceAll('"', '""')}"` : v);
          copy([names, ...values(rows)].map((r) => r.map(tsv).join("\t")).join("\n"), `${plural(rows.length, "row")} copied`);
        });
      }
      add("Export selected", () => {
        if (everything) location.assign($("a[download]", box).href);
        else if (mapped) post("/rows/export.csv", keys.map((k) => ["row", k]));
        else if (rows.some((r) => $("[data-cut]", r))) toast("A selected value is too long for this export. Use Export CSV instead.", true);
        else download("rows.csv", "text/csv", csv([names, ...values(rows)]));
      });
      if (mapped) {
        add("Delete", async () => {
          const table = decodeURIComponent(base.split("/").pop());
          const items = everything ? [] : keys.slice(0, 20).map((k) => JSON.parse(k).join(", "));
          if (keys.length > 20 && !everything) items.push(`and ${number(keys.length - 20)} more`);
          if (!(await ask(`Delete ${plural(count, "row")} from ${table}?`, { items, yes: "Delete" }))) return;
          const fields = everything ? [["all", "1"], ["expect", total], ["ret", state ?? ""]] : keys.map((k) => ["row", k]);
          const answer = await post("/rows/delete", [...fields, ["confirmed", "1"]], true).catch(() => null);
          const text = answer ? await answer.text() : "The layers server does not answer.";
          if (!answer?.ok) { toast(answer && answer.status !== 422 ? `Not deleted: the server answered ${answer.status}. Reload the page.` : text, true); return; }
          if (inTable) { tab.set("toast", text); location.reload(); return; }
          rows.forEach((r) => r.remove());
          toast(text);
          changed();
        }, { class: "danger" });
      } else if (reason) {
        content.push(el("span", { class: "why" }, `No edit or delete: ${reason}.`));
      }
      bar(content, () => { ticks().forEach((t) => { t.checked = false; }); everything = false; changed(); });
    }
    const values = (rows) => rows.map((r) => [...r.cells].slice(1).map(cellText));

    head.addEventListener("change", () => { ticks().forEach((t) => { t.checked = head.checked; }); changed(); });
    body.addEventListener("click", (ev) => {
      if (!ev.target.matches("td.pick input")) return;
      const all = ticks();
      const at = all.indexOf(ev.target);
      if (ev.shiftKey && last !== null) {
        for (let i = Math.min(at, last); i <= Math.max(at, last); i++) if (all[i]) all[i].checked = ev.target.checked;
      }
      last = at;
      changed();
    });
    changed();
  }
  results();
  addEventListener("pageshow", (ev) => { if (ev.persisted) results(); });

  // Copy button on the cell under the pointer.
  const copyCell = el("button", { type: "button", id: "copy-cell", title: "Copy value", "aria-label": "Copy value", tabindex: "-1", hidden: true }, "⧉");
  document.body.append(copyCell);
  let cell = null;
  document.addEventListener("mouseover", (ev) => {
    if (ev.target === copyCell) return;
    cell = ev.target.closest?.("table.data tbody td:not(.pick)") ?? null;
    copyCell.hidden = !cell;
    if (!cell) return;
    const at = cell.getBoundingClientRect();
    const view = cell.closest(".scroll").getBoundingClientRect();
    copyCell.style.top = `${at.top + 2}px`;
    // On the side away from the text, so it never covers a link.
    const left = cell.classList.contains("num") ? at.left + 3 : Math.min(at.right, view.right) - copyCell.offsetWidth - 3;
    copyCell.style.left = `${left}px`;
  });
  document.addEventListener("scroll", () => { copyCell.hidden = true; }, true);
  copyCell.addEventListener("click", () => {
    const text = cellText(cell);
    copy(text ?? "", text === null ? "NULL: copied an empty value" : "cut" in cell.dataset ? "Copied the first 64 KB" : "Copied");
  });

  // ---- image previews ---------------------------------------------------------------

  // A picture that fails to load (moved file, dead link) shows a quiet placeholder.
  document.addEventListener("error", (ev) => {
    const img = ev.target;
    if (img instanceof HTMLImageElement && img.matches("img.thumb, .preview img")) img.closest("a, td")?.classList.add("broken");
  }, true);

  let viewer = null;
  function closeViewer() {
    if (!viewer) return;
    const { node, opener } = viewer;
    viewer = null;
    node.remove();
    opener?.isConnected && opener.focus?.({ preventScroll: true });
  }
  function openViewer(thumb) {
    closeViewer();
    const text = thumb.closest("td")?.title || "";
    const close = el("button", { type: "button", class: "ghost", onclick: closeViewer }, "Close");
    const picture = el("img", { src: thumb.currentSrc || thumb.src, alt: text, referrerpolicy: thumb.getAttribute("referrerpolicy") });
    const node = el("div", { id: "imgview", role: "dialog", "aria-modal": "true", "aria-label": "Image preview" },
      el("figure", {}, picture, el("figcaption", {}, el("span", { class: "mono" }, text), close)));
    // A click outside the picture closes it too.
    node.addEventListener("click", (ev) => { if (ev.target === node) closeViewer(); });
    document.body.append(node);
    viewer = { node, opener: thumb };
    close.focus({ preventScroll: true });
  }
  document.addEventListener("click", (ev) => {
    const thumb = ev.target.closest?.("img.thumb");
    if (!thumb || thumb.closest("td.broken")) return;
    ev.preventDefault();
    openViewer(thumb);
  });
  document.addEventListener("keydown", (ev) => {
    if (!viewer) return;
    if (ev.key === "Escape") { ev.preventDefault(); ev.stopPropagation(); closeViewer(); }
    else if (ev.key === "Tab") { ev.preventDefault(); $("button", viewer.node).focus(); }
  }, true);

  // ---- chart readouts ---------------------------------------------------------------
  // Charts are drawn on the server; marks with data-tip show their value on
  // hover and on keyboard focus. The value is also in a label or table view.

  let tip = null;
  function showTip(mark, x, y) {
    tip ??= document.body.appendChild(el("div", { id: "tip", role: "status" }));
    tip.textContent = mark.dataset.tip;
    tip.hidden = false;
    const box = tip.getBoundingClientRect();
    tip.style.left = `${Math.max(4, Math.min(x + 12, innerWidth - box.width - 4))}px`;
    tip.style.top = `${Math.max(4, y - box.height - 10)}px`;
    const chart = mark.closest("svg.linechart");
    if (chart && mark.dataset.x) {
      chart.classList.add("hover");
      for (const end of ["x1", "x2"]) $(".crosshair", chart).setAttribute(end, mark.dataset.x);
    }
  }
  function hideTip() {
    if (tip) tip.hidden = true;
    $$("svg.linechart.hover").forEach((c) => c.classList.remove("hover"));
  }
  document.addEventListener("pointermove", (ev) => {
    const mark = ev.target.closest?.("[data-tip]");
    if (mark) showTip(mark, ev.clientX, ev.clientY);
    else if (tip && !tip.hidden) hideTip();
  });
  document.addEventListener("focusin", (ev) => {
    const mark = ev.target.closest?.("[data-tip]");
    if (!mark) return hideTip();
    const r = mark.getBoundingClientRect();
    showTip(mark, r.left + r.width / 2, r.top);
  });
  document.addEventListener("keydown", (ev) => { if (ev.key === "Escape" && tip && !tip.hidden) hideTip(); });

  // ---- shared page behaviour --------------------------------------------------------

  const GUARDED = "#results thead a, #results .pager a, #results .filters a";
  document.addEventListener("click", async (ev) => {
    for (const menu of $$("details.menu[open]")) if (!menu.contains(ev.target)) menu.open = false;
    const link = ev.target.closest("a");
    if (!link || ev.ctrlKey || ev.metaKey || ev.shiftKey) return;
    if (link.dataset.sql !== undefined) {
      ev.preventDefault();
      openSql(link.dataset.sql);
    } else if (link.matches(GUARDED) && sql && sql.value !== settled) {
      ev.preventDefault();
      if (await mayReplaceSql()) location.assign(link.href);
    }
  });

  document.addEventListener("click", (ev) => {
    if (ev.target.closest("[data-add-filter]")) {
      const conds = $$("#results .cond");
      const copy = conds.at(-1).cloneNode(true);
      $("input", copy).value = "";
      conds.at(-1).after(copy);
      $("select", copy).focus();
    }
    const close = ev.target.closest("[data-close]");
    if (close) close.closest("dialog").close();
    const source = ev.target.closest("button[data-copy]");
    if (source) copy($(`#${source.dataset.copy}`).textContent);
  });

  document.addEventListener("change", async (ev) => {
    const select = ev.target;
    if (select.matches("select[data-nav]")) {
      const chosen = select.selectedOptions[0];
      const rows = Number(chosen.dataset.allRows ?? 0);
      const go = chosen.value && (!("pageSize" in select.dataset) || await mayReplaceSql()) &&
        (rows <= 10000 || await ask(`Show all ${number(rows)} rows?`, { note: "This can make the browser slow.", yes: "Show all", danger: false }));
      if (go) location.assign(chosen.value);
      else for (const o of select.options) o.selected = o.defaultSelected;
    }
    if (select.matches("select[data-mode-for]")) syncMode(select, true);
  });

  document.addEventListener("submit", async (ev) => {
    const form = ev.target;
    if (form.matches(".filters") && sql && sql.value !== settled) {
      ev.preventDefault();
      if (await mayReplaceSql()) form.submit();
    }
    if (form.dataset.confirm && !form.elements.confirmed) {
      ev.preventDefault();
      if (!(await ask(form.dataset.confirm, { yes: "Delete" }))) return;
      form.append(el("input", { type: "hidden", name: "confirmed", value: "1" }));
      form.submit();
    }
  });

  // Value inputs are disabled while their mode is NULL or DEFAULT.
  function syncMode(select, focus) {
    const input = document.getElementById(select.dataset.modeFor);
    input.disabled = select.value !== "value";
    if (focus && !input.disabled) input.focus();
  }
  $$("select[data-mode-for]").forEach((s) => syncMode(s, false));

  document.addEventListener("keydown", (ev) => {
    const mod = ev.ctrlKey || ev.metaKey;
    if (mod && !ev.shiftKey && !ev.altKey && ev.key.toLowerCase() === "b") {
      ev.preventDefault();
      toggleSidebar();
    }
    if (ev.key !== "Escape" || $("dialog[open]")) return;
    const menu = $("details.menu[open]");
    if (menu) { menu.open = false; $("summary", menu).focus(); }
    else if (narrow.matches && sidebarOpen()) { toggleSidebar(false); $("#side-toggle").focus(); }
    else if (layers.library?.close()) { /* closed the library */ }
    else if (clearSelection) clearSelection();
  });

  const said = tab.take("toast");
  if (said) toast(said);
  if ($("#table-list")) tableList($("#table-list"));

  // SQL handed over from another page. Runs after the library is ready.
  document.addEventListener("DOMContentLoaded", () => {
    if (!sql) return;
    const pending = tab.take("load");
    if (!pending) return;
    setSql(pending.text);
    if (pending.go) run();
    else toast("Loaded into the editor. Nothing ran yet.");
  });

  return { $, $$, el, store, place, toast, copy, download, ask, openSql, number, plural, library: null };
})();

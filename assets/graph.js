"use strict";
// The relation graph. The drawing and all its state come from the server; this
// adds pan and zoom, highlighting, the details panel and the find box.

(() => {
  const { $, $$, el } = layers;
  const box = $("#graph");
  if (!box) return;
  const svg = $("#graph-svg");
  const world = $("#graph-world");
  const panel = $("#graph-details");
  const said = $("#graph-said");
  const nodes = $$(".gnode", world);
  const edges = $$(".gedge", world);
  const size = { w: Number(svg.dataset.w), h: Number(svg.dataset.h) };
  const PAD = 16;
  // The zoom buttons stand here; a fitted drawing stays clear of them.
  const BUTTONS = 40;
  const MAX = 2.5;
  // Below this the text cannot be read, so a page does not start smaller.
  const READABLE = 0.62;
  const REMEMBER = "layers:graph-focus";

  // ---- view -----------------------------------------------------------------

  // Screen position = world position * k + (x, y).
  const view = { k: 1, x: 0, y: 0 };
  let touched = false;

  function room() {
    const r = svg.getBoundingClientRect();
    return { w: r.width || 1, h: r.height || 1, left: r.left, top: r.top };
  }
  function fitScale() {
    const r = room();
    return Math.min(1.2, (r.w - 2 * PAD) / size.w, (r.h - 2 * PAD - BUTTONS) / size.h);
  }
  const least = () => Math.min(0.2, fitScale());
  function show() {
    world.setAttribute("transform", `translate(${view.x.toFixed(2)} ${view.y.toFixed(2)}) scale(${view.k.toFixed(4)})`);
    $("#graph-scale").textContent = `${Math.round(view.k * 100)}%`;
  }
  function centreOn(x, y, k = view.k) {
    const r = room();
    view.k = k;
    view.x = r.w / 2 - x * k;
    view.y = r.h / 2 - y * k;
    show();
  }
  /** Zoom and keep the point under (px, py) in its place. */
  function zoom(factor, px, py) {
    const r = room();
    px ??= r.w / 2;
    py ??= r.h / 2;
    const k = Math.max(least(), Math.min(MAX, view.k * factor));
    view.x = px - (px - view.x) * (k / view.k);
    view.y = py - (py - view.y) * (k / view.k);
    view.k = k;
    touched = true;
    show();
  }
  function fit() {
    const k = fitScale();
    centreOn(size.w / 2, size.h / 2 + BUTTONS / 2 / k, k);
  }
  function pan(dx, dy) {
    view.x += dx;
    view.y += dy;
    touched = true;
    show();
  }

  const rect = (node) => ({
    x: Number(node.dataset.x), y: Number(node.dataset.y), w: Number(node.dataset.w), h: Number(node.dataset.h),
  });
  const middle = (node) => { const r = rect(node); return [r.x + r.w / 2, r.y + r.h / 2]; };
  const byKey = (key) => nodes.find((n) => n.dataset.key === key);

  /** Move just enough to bring a box into the visible part. */
  function reveal(node) {
    const r = room();
    const n = rect(node);
    // The details panel covers the right side, or the bottom on a narrow page.
    const side = panel.offsetWidth < r.w * 0.7;
    const free = !panel.hidden && side ? r.w - panel.offsetWidth - PAD : r.w;
    const floor = !panel.hidden && !side ? r.h - panel.offsetHeight : r.h;
    const [left, top] = [n.x * view.k + view.x, n.y * view.k + view.y];
    const [right, bottom] = [left + n.w * view.k, top + n.h * view.k];
    if (right > free - PAD) view.x -= right - free + PAD;
    if (left < PAD || n.w * view.k > free) view.x += PAD - Math.min(left, n.x * view.k + view.x);
    if (bottom > floor - PAD) view.y -= bottom - floor + PAD;
    if (n.y * view.k + view.y < PAD) view.y += PAD - (n.y * view.k + view.y);
    show();
  }

  function start() {
    const k = fitScale();
    let wanted;
    try {
      wanted = byKey(sessionStorage.getItem(REMEMBER) ?? "");
      sessionStorage.removeItem(REMEMBER);
    } catch { /* starts in the centre */ }
    const centre = wanted ?? nodes[Number(svg.dataset.start ?? -1)];
    if (k >= READABLE) fit();
    else if (centre) centreOn(...middle(centre), READABLE);
    else {
      Object.assign(view, { k: READABLE, x: PAD, y: PAD });
      show();
    }
    if (wanted) mark(wanted);
  }

  // ---- highlight ------------------------------------------------------------

  function light(on, lines) {
    world.classList.toggle("dim", Boolean(on));
    const lit = new Set(on);
    nodes.forEach((n, i) => n.classList.toggle("lit", lit.has(i)));
    const bright = new Set(lines);
    edges.forEach((e) => e.classList.toggle("lit", bright.has(e)));
  }
  function lightNode(node) {
    const i = node.dataset.box;
    const lines = edges.filter((e) => e.dataset.from === i || e.dataset.to === i);
    light([Number(i), ...lines.flatMap((e) => [Number(e.dataset.from), Number(e.dataset.to)])], lines);
  }
  function lightEdge(edge) {
    light([Number(edge.dataset.from), Number(edge.dataset.to)], [edge]);
  }
  function lightFor(target) {
    const node = target?.closest?.(".gnode");
    const edge = target?.closest?.(".gedge");
    if (node) lightNode(node);
    else if (edge && world.contains(edge)) lightEdge(edge);
    else light(null, []);
  }
  world.addEventListener("pointerover", (ev) => { if (!drag) lightFor(ev.target); });
  world.addEventListener("pointerleave", () => lightFor(world.contains(document.activeElement) ? document.activeElement : null));
  // On the svg, which takes focus anyway: Chromium gives any other shape with
  // a focus listener a tab stop of its own.
  svg.addEventListener("focusin", (ev) => {
    lightFor(ev.target);
    // The browser may scroll the box itself to show the focused shape.
    box.scrollTo(0, 0);
    const node = ev.target.closest(".gnode");
    if (node && node.matches(":focus-visible")) reveal(node);
  });
  svg.addEventListener("focusout", () => light(null, []));

  /** Point at one box: after a search, or after the page changed around it. */
  function mark(node) {
    nodes.forEach((n) => n.classList.toggle("found", n === node));
  }

  // ---- details ---------------------------------------------------------------

  let opener = null;
  function details(node) {
    const source = $(`[data-details="${node.dataset.box}"]`);
    if (!source) return false;
    opener = node;
    const close = el("button", { class: "icon", type: "button", "aria-label": "Close details" }, "×");
    close.addEventListener("click", closeDetails);
    panel.replaceChildren(close, ...[...source.childNodes].map((n) => n.cloneNode(true)));
    panel.hidden = false;
    panel.scrollTop = 0;
    mark(node);
    reveal(node);
    ($("a", panel) ?? close).focus({ preventScroll: true });
    return true;
  }
  function closeDetails() {
    panel.hidden = true;
    mark(null);
    opener?.focus({ preventScroll: true });
    opener = null;
  }
  // Keep the table in sight when the page is drawn again around it.
  box.addEventListener("click", (ev) => {
    const key = ev.target.closest("a[data-focus]")?.dataset.focus;
    if (!key || ev.ctrlKey || ev.metaKey || ev.shiftKey) return;
    try { sessionStorage.setItem(REMEMBER, key); } catch { /* not remembered */ }
  });

  // ---- mouse, touch and keys --------------------------------------------------

  svg.addEventListener("wheel", (ev) => {
    ev.preventDefault();
    const r = room();
    const px = ev.deltaMode === 1 ? ev.deltaY * 20 : ev.deltaY;
    zoom(Math.exp(-Math.max(-80, Math.min(80, px)) * 0.0035), ev.clientX - r.left, ev.clientY - r.top);
  }, { passive: false });

  const fingers = new Map();
  let drag = false;
  let moved = false;
  svg.addEventListener("pointerdown", (ev) => {
    if (ev.pointerType === "mouse" && ev.button !== 0) return;
    if (!fingers.size) { moved = false; drag = false; }
    fingers.set(ev.pointerId, { x: ev.clientX, y: ev.clientY, x0: ev.clientX, y0: ev.clientY });
  });
  svg.addEventListener("pointermove", (ev) => {
    const was = fingers.get(ev.pointerId);
    if (!was) return;
    // A small shake is still a click.
    if (!drag && fingers.size === 1 && Math.hypot(ev.clientX - was.x0, ev.clientY - was.y0) < 5) return;
    if (!drag) {
      drag = moved = true;
      box.classList.add("dragging");
      for (const id of fingers.keys()) svg.setPointerCapture(id);
    }
    const now = { ...was, x: ev.clientX, y: ev.clientY };
    if (fingers.size === 1) pan(now.x - was.x, now.y - was.y);
    else {
      const other = [...fingers].find(([id]) => id !== ev.pointerId)[1];
      const r = room();
      const mid = (p) => [(p.x + other.x) / 2 - r.left, (p.y + other.y) / 2 - r.top];
      const far = (p) => Math.max(1, Math.hypot(p.x - other.x, p.y - other.y));
      const [a, b] = [mid(was), mid(now)];
      pan(b[0] - a[0], b[1] - a[1]);
      zoom(far(now) / far(was), ...b);
    }
    fingers.set(ev.pointerId, now);
  });
  function lift(ev) {
    fingers.delete(ev.pointerId);
    if (fingers.size) return;
    drag = false;
    box.classList.remove("dragging");
  }
  svg.addEventListener("pointerup", lift);
  svg.addEventListener("pointercancel", lift);
  svg.addEventListener("dragstart", (ev) => ev.preventDefault());
  svg.addEventListener("click", (ev) => {
    if (moved && ev.detail > 0) {
      // The end of a drag, not a click.
      moved = false;
      ev.preventDefault();
      return;
    }
    const node = ev.target.closest(".gnode");
    if (!node) {
      if (!panel.hidden && !ev.target.closest(".gedge")) closeDetails();
      return;
    }
    if (ev.ctrlKey || ev.metaKey || ev.shiftKey) return;
    if (details(node)) ev.preventDefault();
  }, true);

  $(".gzoom").hidden = false;
  $(".gzoom").addEventListener("click", (ev) => {
    const how = ev.target.closest("button")?.dataset.zoom;
    if (how === "in") zoom(1.25);
    else if (how === "out") zoom(0.8);
    else if (how === "fit") fit();
  });
  svg.addEventListener("keydown", (ev) => {
    if (ev.ctrlKey || ev.metaKey || ev.altKey) return;
    const step = 60;
    const keys = {
      "+": () => zoom(1.25), "=": () => zoom(1.25), "-": () => zoom(0.8), 0: fit,
      ArrowLeft: () => pan(step, 0), ArrowRight: () => pan(-step, 0),
      ArrowUp: () => pan(0, step), ArrowDown: () => pan(0, -step),
    };
    if (!keys[ev.key]) return;
    ev.preventDefault();
    keys[ev.key]();
  });
  box.addEventListener("keydown", (ev) => {
    if (ev.key !== "Escape" || panel.hidden) return;
    ev.preventDefault();
    ev.stopPropagation();
    closeDetails();
  });

  // ---- find, and the table of relations -----------------------------------------

  function say(...parts) {
    said.replaceChildren(...parts);
    said.hidden = !parts.length;
  }
  function goTo(node) {
    say();
    box.scrollIntoView({ block: "nearest" });
    centreOn(...middle(node), Math.max(view.k, 0.9));
    node.focus({ preventScroll: true });
    mark(node);
  }
  $("#graph-find").addEventListener("submit", (ev) => {
    ev.preventDefault();
    const input = $("input[type=search]", ev.target);
    const text = input.value.trim().toLowerCase();
    if (!text) return;
    const all = $$("option", $("#graph-names"));
    const hits = all.filter((o) => o.value.toLowerCase().includes(text));
    const drawn = (o) => (byKey(o.dataset.key) ? 0 : 1);
    const start = (o) => (o.value.toLowerCase().startsWith(text) ? 0 : 1);
    const best = all.find((o) => o.value.toLowerCase() === text)
      ?? hits.sort((a, b) => drawn(a) - drawn(b) || start(a) - start(b))[0];
    if (!best) return say(`No table has “${input.value.trim()}” in its name.`);
    const node = byKey(best.dataset.key);
    if (node) return goTo(node);
    const link = el("a", { href: best.dataset.href, "data-key": best.dataset.key },
      best.dataset.group ? "Open the group" : "Open its own graph");
    link.addEventListener("click", () => {
      try { sessionStorage.setItem(REMEMBER, best.dataset.key); } catch { /* not remembered */ }
    });
    say(best.dataset.group
      ? `${best.value} is inside the collapsed group ${best.dataset.group} `
      : `${best.value} is not in this drawing. `, link);
  });

  $("#graph-relations")?.addEventListener("click", (ev) => {
    const k = ev.target.closest("button[data-link]")?.dataset.link;
    if (k === undefined) return;
    const edge = edges[Number(k)];
    const [a, b] = [edge.dataset.from, edge.dataset.to].map((i) => middle(nodes[Number(i)]));
    box.scrollIntoView({ block: "nearest" });
    centreOn((a[0] + b[0]) / 2, (a[1] + b[1]) / 2);
    edge.focus({ preventScroll: true });
  });

  svg.removeAttribute("viewBox");
  svg.setAttribute("tabindex", "0");
  svg.setAttribute("aria-label", "Relation graph. Arrow keys move it, plus and minus zoom, 0 fits it.");
  box.classList.add("live");
  start();
  // Until someone moves the picture, keep it fitted to its frame.
  new ResizeObserver(() => { if (!touched && fitScale() >= READABLE) fit(); }).observe(box);
})();

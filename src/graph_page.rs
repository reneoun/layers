//! The graph page: what the URL asks for, the drawing as SVG, and the same
//! relations as text. All state is in the URL, so back and sharing work;
//! `graph.js` only adds pan, zoom, highlighting, find and the details panel.

use crate::config::Engine;
use crate::graph::{self, Edge, Graph, Layout, Line, Node, OTHER, Size};
use crate::storage::Panel;
use crate::views::{Frame, Here, graph_path, layout as page, query_string, table_path, title};
use maud::{Html as Markup, html};
use std::collections::{BTreeMap, BTreeSet, HashMap};

// ---- what the URL asks for -------------------------------------------------

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Ask {
    pub schema: String,
    /// The centre of a table graph; `None` for the whole schema.
    pub table: Option<String>,
    /// `None` = no limit.
    pub depth: Option<usize>,
    /// Tables opened by one more level, as schema and name.
    pub expand: Vec<(String, String)>,
    /// Groups opened in a large schema.
    pub open: Vec<String>,
    /// Draw everything, however large.
    pub full: bool,
    pub guess: bool,
    pub all_columns: bool,
}

/// Two names in one value. Only the characters that matter are escaped.
fn join_key(schema: &str, name: &str) -> String {
    let part = |s: &str| s.replace('%', "%25").replace('.', "%2E");
    format!("{}.{}", part(schema), part(name))
}

fn split_key(key: &str) -> Option<(String, String)> {
    let part = |s: &str| s.replace("%2E", ".").replace("%25", "%");
    let (schema, name) = key.split_once('.')?;
    Some((part(schema), part(name)))
}

impl Ask {
    pub fn parse(q: &crate::web::Form, schema: String) -> Ask {
        Ask {
            schema,
            table: q.get("table").filter(|t| !t.is_empty()).map(str::to_string),
            depth: match q.get("depth") {
                Some("all") => None,
                d => Some(d.and_then(|d| d.parse().ok()).unwrap_or(1).clamp(1, 99)),
            },
            expand: q.all("x").iter().filter_map(|k| split_key(k)).collect(),
            open: q.all("open"),
            full: q.get("full") == Some("1"),
            guess: q.get("guess") == Some("1"),
            all_columns: q.get("cols") == Some("all"),
        }
    }

    pub fn href(&self, h: &Here) -> String {
        let mut pairs: Vec<(&str, String)> = Vec::new();
        if let Some(t) = &self.table {
            pairs.push(("table", t.clone()));
            match self.depth {
                Some(1) => {}
                Some(d) => pairs.push(("depth", d.to_string())),
                None => pairs.push(("depth", "all".into())),
            }
        }
        for (s, t) in &self.expand {
            pairs.push(("x", join_key(s, t)));
        }
        for g in &self.open {
            pairs.push(("open", g.clone()));
        }
        for (on, k, v) in [
            (self.full, "full", "1"),
            (self.guess, "guess", "1"),
            (self.all_columns, "cols", "all"),
        ] {
            if on {
                pairs.push((k, v.into()));
            }
        }
        // Outside PostgreSQL a schema is a database, and that is in the path.
        let (db, schema) = if h.cfg.engine == Engine::Postgres {
            (h.db.as_deref().unwrap_or_default(), Some(&*self.schema))
        } else {
            (&*self.schema, None)
        };
        let base = graph_path(&h.id, db, schema, None);
        let sep = match (pairs.is_empty(), schema) {
            (true, _) => "",
            (_, Some(_)) => "&",
            _ => "?",
        };
        format!("{base}{sep}{}", query_string(&pairs))
    }

    fn with(&self, change: impl FnOnce(&mut Ask)) -> Ask {
        let mut a = self.clone();
        change(&mut a);
        a
    }

    /// The graph around another table, with the same display options.
    fn centred(&self, n: &Node) -> Ask {
        Ask {
            schema: n.schema.clone(),
            table: Some(n.name.clone()),
            depth: Some(1),
            guess: self.guess,
            all_columns: self.all_columns,
            ..Ask::default()
        }
    }
}

// ---- the scene: which boxes and lines there are ----------------------------

const HEAD: f64 = 28.0;
const ROW: f64 = 17.0;
/// Longest table and column names in a box; the rest is in the details.
const NAME_MAX: usize = 34;
const TYPE_MAX: usize = 18;

struct Row {
    pk: bool,
    fk: bool,
    name: String,
    data_type: Option<String>,
}

enum What {
    Table(usize),
    Group { key: String, members: usize },
}

struct Item {
    what: What,
    size: Size,
    rows: Vec<Row>,
    /// Related tables that are not in the drawing.
    hidden: usize,
}

struct Link {
    line: Line,
    /// More than one only between groups.
    edges: Vec<usize>,
}

pub struct Scene {
    items: Vec<Item>,
    links: Vec<Link>,
    centre: Option<usize>,
    layout: Layout,
    /// Box of each drawn table.
    box_of: HashMap<usize, usize>,
    /// Group of each table that is inside a closed group.
    closed: BTreeMap<usize, String>,
    groups: usize,
    /// Tables of a schema without any relation.
    alone: Vec<usize>,
    /// Tables this view is about, drawn or not.
    total: usize,
    /// Distance of the farthest connected table.
    farthest: usize,
    drawn_depth: usize,
    connected: usize,
}

fn group_label(key: &str) -> String {
    if key == OTHER {
        "Other tables".into()
    } else {
        format!("{key}…")
    }
}

/// At most `max` characters, and none that XML forbids.
fn fit(s: &str, max: usize) -> String {
    let clean = |c: char| if c.is_control() { '\u{fffd}' } else { c };
    if s.chars().count() <= max {
        return s.chars().map(clean).collect();
    }
    let mut out: String = s.chars().take(max - 1).map(clean).collect();
    out.push('…');
    out
}

fn chars(s: &str) -> f64 {
    s.chars().count() as f64
}

fn label(n: &Node, home: &str) -> String {
    if n.schema == home {
        n.name.clone()
    } else {
        format!("{}.{}", n.schema, n.name)
    }
}

/// `table` needs no tag; everything else gets one.
fn tag(n: &Node) -> Option<&str> {
    match n.kind.as_str() {
        "table" | "" => None,
        "missing" => Some("not found"),
        k => Some(k),
    }
}

impl Scene {
    /// `None` when the asked table does not exist.
    pub fn build(g: &Graph, ask: &Ask) -> Option<Scene> {
        let mut closed = BTreeMap::new();
        let mut alone = Vec::new();
        let (mut farthest, mut drawn_depth) = (0, 0);
        let (centre, shown, total, connected) = match &ask.table {
            Some(t) => {
                let centre = g.find(&ask.schema, t)?;
                let expanded: Vec<usize> = (ask.expand.iter())
                    .filter_map(|(s, t)| g.find(s, t))
                    .collect();
                let all = g.around(centre, None, &[]);
                farthest = all.last().map_or(0, |x| x.1);
                let mut near = g.around(centre, ask.depth, &expanded);
                let total = near.len();
                if !ask.full {
                    near.truncate(graph::MAX_DRAWN);
                }
                drawn_depth = ask.depth.unwrap_or(farthest).min(farthest);
                let shown: Vec<usize> = near.into_iter().map(|x| x.0).collect();
                (Some(centre), shown, total, all.len())
            }
            None => {
                let (related, lonely) = g.schema_nodes(&ask.schema);
                alone = lonely;
                if related.len() > graph::GROUP_OVER && !ask.full {
                    closed = g.grouping(&related);
                    closed.retain(|_, k| !ask.open.contains(k));
                }
                let n = related.len();
                let shown = (related.into_iter())
                    .filter(|i| !closed.contains_key(i))
                    .collect();
                (None, shown, n, n)
            }
        };

        let shown_set: BTreeSet<usize> = shown.iter().chain(closed.keys()).copied().collect();
        // Without a centre, a relation between two other schemas is not ours.
        let ours = |e: &Edge| {
            shown_set.contains(&e.from)
                && shown_set.contains(&e.to)
                && (centre.is_some()
                    || [e.from, e.to]
                        .iter()
                        .any(|&i| g.nodes[i].schema == ask.schema))
        };
        let mut used: BTreeSet<(usize, &str)> = BTreeSet::new();
        for e in g.edges.iter().filter(|e| ours(e)) {
            for (a, b) in &e.pairs {
                used.insert((e.from, a));
                used.insert((e.to, b));
            }
        }

        let mut items = Vec::new();
        let mut box_of = HashMap::new();
        for &i in &shown {
            box_of.insert(i, items.len());
            let n = &g.nodes[i];
            let rows: Vec<Row> = (n.columns.iter())
                .filter(|c| ask.all_columns || c.pk || c.fk || used.contains(&(i, &c.name)))
                .map(|c| Row {
                    pk: c.pk,
                    fk: c.fk,
                    name: c.name.clone(),
                    data_type: ask.all_columns.then(|| fit(&c.data_type, TYPE_MAX)),
                })
                .collect();
            let hidden = g.hidden(i, &shown_set);
            // Monospace text, so the width follows from the number of characters.
            let mut w = 24.0 + chars(&fit(&label(n, &ask.schema), NAME_MAX)) * 7.85;
            w += tag(n).map_or(0.0, |t| chars(t) * 6.2 + 12.0);
            w += if hidden > 0 { 34.0 } else { 0.0 };
            for r in &rows {
                let kind = r.data_type.as_ref().map_or(0.0, |t| chars(t) * 6.7 + 14.0);
                w = w.max(58.0 + chars(&fit(&r.name, NAME_MAX)) * 7.0 + kind);
            }
            let body = if rows.is_empty() {
                0.0
            } else {
                8.0 + rows.len() as f64 * ROW
            };
            items.push(Item {
                what: What::Table(i),
                size: Size {
                    w: w.max(120.0).ceil(),
                    h: HEAD + body,
                },
                rows,
                hidden,
            });
        }
        let mut members: BTreeMap<&str, usize> = BTreeMap::new();
        for key in closed.values() {
            *members.entry(key).or_default() += 1;
        }
        let groups = members.len();
        let mut group_box: HashMap<&str, usize> = HashMap::new();
        for (key, n) in members {
            group_box.insert(key, items.len());
            let w = 28.0 + chars(&fit(&group_label(key), NAME_MAX)) * 7.85;
            items.push(Item {
                what: What::Group {
                    key: key.to_string(),
                    members: n,
                },
                size: Size {
                    w: w.max(120.0).ceil(),
                    h: 46.0,
                },
                rows: vec![],
                hidden: 0,
            });
        }

        // Relations between the same two boxes become one line once a group is
        // involved; between tables each foreign key keeps its own.
        let place = |i: usize| match closed.get(&i) {
            Some(key) => group_box.get(key.as_str()).copied(),
            None => box_of.get(&i).copied(),
        };
        let row_y = |b: usize, column: Option<&String>| {
            let at = column.and_then(|c| items[b].rows.iter().position(|r| r.name == *c));
            match (&items[b].what, at) {
                (What::Group { .. }, _) => 23.0,
                (_, Some(k)) => HEAD + 4.0 + ROW * (k as f64 + 0.5),
                _ => HEAD / 2.0,
            }
        };
        let mut links: Vec<Link> = Vec::new();
        let mut merged: HashMap<(usize, usize, bool), usize> = HashMap::new();
        for (k, e) in g.edges.iter().enumerate().filter(|(_, e)| ours(e)) {
            let (Some(from), Some(to)) = (place(e.from), place(e.to)) else {
                continue;
            };
            let grouped = closed.contains_key(&e.from) || closed.contains_key(&e.to);
            if grouped {
                if from == to {
                    continue;
                }
                if let Some(&l) = merged.get(&(from, to, e.guessed)) {
                    links[l].edges.push(k);
                    continue;
                }
                merged.insert((from, to, e.guessed), links.len());
            }
            let pair = e.pairs.first();
            links.push(Link {
                line: Line {
                    from,
                    to,
                    from_y: row_y(from, pair.map(|p| &p.0)),
                    to_y: row_y(to, pair.map(|p| &p.1)),
                    guessed: e.guessed,
                },
                edges: vec![k],
            });
        }
        let sizes: Vec<Size> = items.iter().map(|i| i.size).collect();
        let lines: Vec<Line> = links.iter().map(|l| l.line).collect();
        let centre = centre.and_then(|c| box_of.get(&c).copied());
        let layout = graph::layout(&sizes, &lines, centre);
        Some(Scene {
            items,
            links,
            centre,
            layout,
            box_of,
            closed,
            groups,
            alone,
            total,
            farthest,
            drawn_depth,
            connected,
        })
    }

    /// Where a drawing that does not fit begins: the centre, or else the table
    /// with the most lines.
    fn start(&self) -> Option<usize> {
        self.centre.or_else(|| {
            let lines = |k: usize| {
                let ends = |l: &&Link| l.line.from == k || l.line.to == k;
                self.links.iter().filter(ends).count()
            };
            (0..self.items.len())
                .filter(|&k| matches!(self.items[k].what, What::Table(_)))
                .max_by_key(|&k| (lines(k), std::cmp::Reverse(k)))
        })
    }

    /// Foreign keys and guesses that the lines stand for.
    fn counts(&self, g: &Graph) -> (usize, usize) {
        let all = || self.links.iter().flat_map(|l| &l.edges);
        let guessed = all().filter(|&&e| g.edges[e].guessed).count();
        (all().count() - guessed, guessed)
    }
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// `orders.customer_id → customers.id`
fn edge_text(g: &Graph, e: &Edge, home: &str) -> String {
    let side = |i: usize, columns: Vec<&str>| {
        let t = label(&g.nodes[i], home);
        match columns[..] {
            [c] => format!("{t}.{c}"),
            _ => format!("{t} ({})", columns.join(", ")),
        }
    };
    format!(
        "{} → {}{}",
        side(e.from, e.pairs.iter().map(|p| p.0.as_str()).collect()),
        side(e.to, e.pairs.iter().map(|p| p.1.as_str()).collect()),
        if e.guessed { " (guess)" } else { "" }
    )
}

fn item_text(g: &Graph, item: &Item, home: &str) -> String {
    match &item.what {
        What::Table(i) => label(&g.nodes[*i], home),
        What::Group { key, .. } => group_label(key),
    }
}

// ---- drawing ----------------------------------------------------------------

/// Colours and fonts for a file that stands on its own.
const FILE_STYLE: &str = "\
text{font:11.5px ui-monospace,Menlo,Consolas,monospace;fill:#1c2230}\
.gname{font-size:13px;font-weight:600}.gtag,.gtype,.gmore,.gsub{fill:#5d6779;font-size:11px}\
.gkey{font-size:9px;font-weight:700;fill:#335fe0}\
.gbox{fill:#fff;stroke:#a3abb9}.ghead{fill:#eef1f6}.gcentre .gbox{stroke:#335fe0;stroke-width:2}\
.gcentre .ghead{fill:#e8eeff}.ggroup .gbox{fill:#eef1f6}.gmissing .gbox{stroke-dasharray:3 3}\
.gline{fill:none;stroke:#5d6779;stroke-width:1.3}.ghead2,.gdot{fill:#5d6779}\
.gguess .gline{stroke:#c4561c;stroke-dasharray:6 4}.gguess .ghead2,.gguess .gdot{fill:#c4561c}\
.ghit{fill:none;stroke:none}";

const MARGIN: f64 = 16.0;

fn n(v: f64) -> String {
    format!("{}", (v * 10.0).round() / 10.0)
}

/// `h` is there for the page and missing for a file, which has no links.
fn drawing(g: &Graph, s: &Scene, ask: &Ask, h: Option<&Here>) -> Markup {
    let home = &ask.schema;
    html! {
        g.gedges {
            @for (k, (l, r)) in s.links.iter().zip(&s.layout.routes).enumerate() {
                @let ((x, y), right) = r.end();
                @let back = if right { -8.0 } else { 8.0 };
                @let start = r.0.first().map_or((0.0, 0.0), |c| c[0]);
                @let text = link_text(g, s, l, home);
                g.gedge.gguess[l.line.guessed] id=[h.map(|_| format!("gl-{k}"))]
                    data-from=[h.map(|_| l.line.from)] data-to=[h.map(|_| l.line.to)]
                    data-tip=[h.map(|_| &text)] tabindex=[h.map(|_| "-1")]
                    role=[h.map(|_| "img")] aria-label=[h.map(|_| &text)] {
                    @if h.is_none() { title { (fit(&text, 2000)) } }
                    path.ghit d=(r.d()) {}
                    path.gline d=(r.d()) {}
                    path.ghead2 d=(format!("M{} {}l{} -4.5v9z", n(x), n(y), n(back))) {}
                    circle.gdot cx=(n(start.0)) cy=(n(start.1)) r="2.5" {}
                }
            }
        }
        g.gnodes {
            @for (k, (item, r)) in s.items.iter().zip(&s.layout.boxes).enumerate() {
                @let inner = node_box(g, item, r, home);
                @let missing = matches!(item.what, What::Table(i) if g.nodes[i].missing);
                @match h {
                    None => {
                        g.gnode.gcentre[s.centre == Some(k)].ggroup[matches!(item.what, What::Group { .. })].gmissing[missing]
                            transform=(format!("translate({} {})", n(r.x), n(r.y))) { (inner) }
                    }
                    Some(h) => {
                        a.gnode.gcentre[s.centre == Some(k)].ggroup[matches!(item.what, What::Group { .. })].gmissing[missing]
                            id=(format!("gn-{k}")) data-box=(k)
                            data-key=(item_key(g, item))
                            data-x=(n(r.x)) data-y=(n(r.y)) data-w=(n(r.w)) data-h=(n(r.h))
                            href=(item_href(g, item, ask, h)) aria-label=(item_label(g, s, k, home))
                            transform=(format!("translate({} {})", n(r.x), n(r.y))) { (inner) }
                    }
                }
            }
        }
    }
}

fn item_key(g: &Graph, item: &Item) -> String {
    match &item.what {
        What::Table(i) => join_key(&g.nodes[*i].schema, &g.nodes[*i].name),
        // One dot is always there for a table, never for a group.
        What::Group { key, .. } => format!("group {}", key.replace('.', "%2E")),
    }
}

fn item_href(g: &Graph, item: &Item, ask: &Ask, h: &Here) -> String {
    match &item.what {
        What::Table(i) => ask.centred(&g.nodes[*i]).href(h),
        What::Group { key, .. } => ask.with(|a| a.open.push(key.clone())).href(h),
    }
}

fn item_label(g: &Graph, s: &Scene, k: usize, home: &str) -> String {
    let item = &s.items[k];
    match &item.what {
        What::Table(i) => {
            let node = &g.nodes[*i];
            let out = s.links.iter().filter(|l| l.line.from == k).count();
            let into = s.links.iter().filter(|l| l.line.to == k).count();
            let more = if item.hidden > 0 {
                format!(", {} not drawn", item.hidden)
            } else {
                String::new()
            };
            format!(
                "{}, {}: references {out}, referenced by {into}{more}",
                label(node, home),
                tag(node).unwrap_or("table"),
            )
        }
        What::Group { key, members } => format!(
            "Group {}, {} collapsed. Open the group",
            group_label(key),
            plural(*members, "table", "tables")
        ),
    }
}

fn link_text(g: &Graph, s: &Scene, l: &Link, home: &str) -> String {
    match l.edges[..] {
        [e] => edge_text(g, &g.edges[e], home),
        _ => format!(
            "{} {}: {} → {}",
            l.edges.len(),
            if l.line.guessed {
                "guessed links"
            } else {
                "foreign keys"
            },
            item_text(g, &s.items[l.line.from], home),
            item_text(g, &s.items[l.line.to], home),
        ),
    }
}

fn node_box(g: &Graph, item: &Item, r: &graph::Rect, home: &str) -> Markup {
    let (w, h) = (n(r.w), n(r.h));
    html! {
        rect.gbox width=(w) height=(h) rx="6" {}
        @match &item.what {
            What::Group { key, members } => {
                text.gname x="12" y="20" { (fit(&group_label(key), NAME_MAX)) }
                text.gsub x="12" y="36" { (plural(*members, "table", "tables")) }
            }
            What::Table(i) => {
                @let node = &g.nodes[*i];
                @let name = fit(&label(node, home), NAME_MAX);
                @if item.rows.is_empty() {
                    rect.ghead x="1" y="1" width=(n(r.w - 2.0)) height=(n(HEAD - 2.0)) rx="5" {}
                } @else {
                    path.ghead d=(format!("M1 {HEAD}V6a5 5 0 0 1 5-5H{}a5 5 0 0 1 5 5V{HEAD}z", n(r.w - 6.0))) {}
                }
                text.gname x="10" y="18.5" { (name) }
                @if let Some(t) = tag(node) {
                    text.gtag x=(n(18.0 + chars(&name) * 7.85)) y="18" { (t) }
                }
                @if item.hidden > 0 {
                    text.gmore x=(n(r.w - 8.0)) y="18" text-anchor="end" { "+" (item.hidden) }
                }
                @for (k, row) in item.rows.iter().enumerate() {
                    @let y = n(HEAD + 4.0 + ROW * k as f64 + 12.5);
                    @if row.pk { text.gkey x="8" y=(y) { "PK" } }
                    @if row.fk { text.gkey x="26" y=(y) { "FK" } }
                    text x="46" y=(y) { (fit(&row.name, NAME_MAX)) }
                    @if let Some(t) = &row.data_type {
                        text.gtype x=(n(r.w - 8.0)) y=(y) text-anchor="end" { (t) }
                    }
                }
            }
        }
    }
}

/// The drawing as a file: light colours, no links, no script.
pub fn svg_file(g: &Graph, s: &Scene, ask: &Ask) -> String {
    let (w, h) = (s.layout.w + 2.0 * MARGIN, s.layout.h + 2.0 * MARGIN);
    let what = ask.table.as_deref().unwrap_or(&ask.schema);
    html! {
        (Markup::from_already_escaped("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n".to_string()))
        svg xmlns="http://www.w3.org/2000/svg" width=(n(w)) height=(n(h))
            viewBox=(format!("{} {} {} {}", -MARGIN, -MARGIN, n(w), n(h))) {
            title { "Relations of " (fit(what, 200)) }
            style { (Markup::from_already_escaped(FILE_STYLE.to_string())) }
            rect x=(-MARGIN) y=(-MARGIN) width=(n(w)) height=(n(h)) fill="#ffffff" {}
            (drawing(g, s, ask, None))
        }
    }
    .into_string()
}

// ---- the page ----------------------------------------------------------------

pub struct Ready {
    pub graph: Graph,
    pub scene: Scene,
}

fn data_href(h: &Here, node: &Node) -> String {
    let db = if h.postgres() {
        h.db.as_deref().unwrap_or_default()
    } else {
        &node.schema
    };
    table_path(&h.id, db, &node.schema, &node.name)
}

pub fn graph(f: &Frame, h: &Here, ask: &Ask, p: &Panel<Ready>) -> Markup {
    page(
        f,
        html! {
            @if ask.table.is_some() { (title(h, "graph")) }
            @else {
                div.titlebar {
                    h1 { "Graph" }
                    span.muted {
                        (h.cfg.name) " · " (h.db.as_deref().unwrap_or_default())
                        @if h.postgres() { " · " (ask.schema) }
                    }
                }
            }
            @match p {
                Panel::Ready(r) => (ready(h, ask, &r.graph, &r.scene)),
                Panel::Denied => div.empty {
                    p { "This database user may not read the catalog, so the relations are unknown." }
                },
                Panel::Missing(e) => div.empty { p { "The relations could not be read." } p.muted { (e) } },
            }
        },
    )
}

fn ready(h: &Here, ask: &Ask, g: &Graph, s: &Scene) -> Markup {
    let home = &ask.schema;
    let (keys, guesses) = s.counts(g);
    let in_groups: Vec<&Edge> = (g.edges.iter())
        .filter(|e| match (s.closed.get(&e.from), s.closed.get(&e.to)) {
            (Some(a), Some(b)) => a == b,
            _ => false,
        })
        .collect();
    let inner_guesses = in_groups.iter().filter(|e| e.guessed).count();
    let inner_keys = in_groups.len() - inner_guesses;
    let nothing = s.links.is_empty() && in_groups.is_empty();
    let tables = s.box_of.len();
    let draw = !nothing && !s.items.is_empty();
    html! {
        div.toolbar.graphbar {
            @if ask.table.is_some() { (depth_control(h, ask, s)) }
            form.gfind #graph-find action=(graph_path(&h.id, h.db.as_deref().unwrap_or_default(), None, None)) {
                @if h.postgres() { input type="hidden" name="schema" value=(home); }
                input type="search" name="table" list="graph-names" placeholder="Find a table" aria-label="Find a table in the graph" autocomplete="off";
                datalist #graph-names { (names(h, ask, g, s)) }
            }
            span.spacer {}
            a.btn.ghost href=(ask.with(|a| a.all_columns = !a.all_columns).href(h)) {
                @if ask.all_columns { "Show key columns only" } @else { "Show all columns" }
            }
            a.btn.ghost href=(ask.with(|a| a.guess = !a.guess).href(h))
                title="Guesses come from column names such as customer_id; they are not foreign keys" {
                @if ask.guess { "Hide guessed links" } @else { "Show guessed links" }
            }
            @if ask.table.is_some() {
                a.btn.ghost href=(ask.with(|a| { a.table = None; a.expand.clear(); a.full = false; }).href(h)) { "Whole schema" }
            }
            @if draw {
                a.btn.ghost href=(format!("{}{}svg=1", ask.href(h), if ask.href(h).contains('?') { "&" } else { "?" })) download { "Export SVG" }
            }
        }
        p #graph-said role="status" hidden {}
        @if nothing { (no_relations(h, ask, g)) }
        @if !s.closed.is_empty() {
            p.gnote {
                (s.total) " related tables are too many to read at once. "
                (tables) " are drawn as tables, and " (s.closed.len()) " are collapsed into "
                (plural(s.groups, "group", "groups")) " by the first word of their name. Click a group to open it, or "
                a href=(ask.with(|a| { a.full = true; a.open.clear(); }).href(h)) { "draw all " (s.total) " tables" } "."
            }
        } @else if ask.full || !ask.open.is_empty() {
            p.gnote {
                "Everything is drawn. "
                a href=(ask.with(|a| { a.full = false; a.open.clear(); }).href(h)) { "Back to the short version" } "."
            }
        }
        @if ask.table.is_some() && s.total > tables {
            p.gnote {
                "Only the nearest " (tables) " of " (s.total) " tables at this depth are drawn. "
                a href=(ask.with(|a| a.full = true).href(h)) { "Draw all " (s.total) } "."
            }
        }
        @if draw {
            p.muted.small #graph-counts {
                (plural(tables, "table", "tables")) " and " (plural(keys, "foreign key", "foreign keys")) " drawn"
                @if ask.guess { ", plus " (plural(guesses, "guessed link", "guessed links")) }
                "."
                @if inner_keys > 0 { " " (plural(inner_keys, "foreign key is", "foreign keys are")) " inside collapsed groups." }
                @if inner_guesses > 0 { " " (plural(inner_guesses, "guess is", "guesses are")) " inside collapsed groups." }
                @if ask.table.is_some() && s.connected > s.total {
                    " " (plural(s.connected - s.total, "more table is", "more tables are")) " connected at a greater depth."
                }
            }
            div.graph #graph {
                svg #graph-svg role="group" aria-label="Relation graph"
                    viewBox=(format!("{} {} {} {}", -MARGIN, -MARGIN, n(s.layout.w + 2.0 * MARGIN), n(s.layout.h + 2.0 * MARGIN)))
                    data-w=(n(s.layout.w)) data-h=(n(s.layout.h)) data-start=[s.start()] {
                    g #graph-world { (drawing(g, s, ask, Some(h))) }
                }
                div.gzoom role="group" aria-label="Zoom" hidden {
                    span.muted { "Zoom" }
                    button.ghost type="button" data-zoom="out" aria-label="Zoom out" { "−" }
                    output #graph-scale { "100%" }
                    button.ghost type="button" data-zoom="in" aria-label="Zoom in" { "+" }
                    button.ghost type="button" data-zoom="fit" { "Fit" }
                }
                aside.gdetails #graph-details aria-label="Table details" hidden {}
            }
            (legend(ask, s))
            div hidden {
                @for (k, item) in s.items.iter().enumerate() {
                    @if let What::Table(i) = item.what {
                        div data-details=(k) { (details(h, ask, g, i, item.hidden)) }
                    }
                }
            }
        }
        @if ask.table.is_none() && !s.alone.is_empty() {
            details.galone #graph-alone open[!draw] {
                summary { "No relations (" (s.alone.len()) ")" }
                ul {
                    @for &i in &s.alone {
                        li { a href=(format!("{}/data", data_href(h, &g.nodes[i]))) data-key=(join_key(&g.nodes[i].schema, &g.nodes[i].name)) { (g.nodes[i].name) }
                            @if let Some(t) = tag(&g.nodes[i]) { " " span.badge { (t) } } }
                    }
                }
            }
        }
        @if !nothing { (relations(h, g, s, home)) }
    }
}

fn depth_control(h: &Here, ask: &Ask, s: &Scene) -> Markup {
    let now = s.drawn_depth.max(1);
    let most = s.farthest.max(1);
    let step = |d: Option<usize>, on: bool, text: &str, name: &str| {
        html! {
            @if on { a.btn.ghost href=(ask.with(|a| a.depth = d).href(h)) aria-label=(name) { (text) } }
            @else { span.btn.ghost.off aria-disabled="true" role="link" aria-label=(name) { (text) } }
        }
    };
    html! {
        div.gdepth role="group" aria-label="Depth: levels of related tables" {
            span.muted { "Depth" }
            (step(Some(now.saturating_sub(1).max(1)), now > 1, "−", "One level less"))
            span #graph-depth { b { (now) } " of " (most) }
            (step(Some(now + 1), now < most, "+", "One level more"))
            (step(None, now < most, "All", "All levels"))
        }
    }
}

fn names(h: &Here, ask: &Ask, g: &Graph, s: &Scene) -> Markup {
    html! {
        @for (i, node) in g.nodes.iter().enumerate() {
            @let group = s.closed.get(&i);
            @if node.schema == ask.schema || s.box_of.contains_key(&i) || group.is_some() {
                option value=(label(node, &ask.schema)) data-key=(join_key(&node.schema, &node.name))
                    data-href=[(!s.box_of.contains_key(&i)).then(|| match group {
                        Some(key) => ask.with(|a| a.open.push(key.clone())).href(h),
                        None => ask.centred(node).href(h),
                    })]
                    data-group=[group.map(|k| group_label(k))] {}
            }
        }
    }
}

fn no_relations(h: &Here, ask: &Ask, g: &Graph) -> Markup {
    let any_table = g.nodes.iter().any(|n| n.schema == ask.schema);
    html! {
        div.empty #graph-empty {
            @if let Some(t) = &ask.table {
                p { b { (t) } " has no foreign keys, and no foreign key points to it." }
            } @else if any_table {
                p { "No table here has a foreign key, so there is nothing to connect." }
            } @else {
                p { "There are no tables here." }
            }
            @if ask.guess {
                p.muted { "No column name gives a clear guess either." }
            } @else if any_table {
                p.muted { "Many applications keep their relations in code. Column names such as customer_id can still give a hint." }
                p { a.btn href=(ask.with(|a| a.guess = true).href(h)) { "Show guessed links" } }
            }
        }
    }
}

fn legend(ask: &Ask, s: &Scene) -> Markup {
    let sample = |guess: bool| {
        html! {
            svg.gsample width="34" height="12" viewBox="0 0 34 12" aria-hidden="true" {
                g.gedge.gguess[guess] {
                    circle.gdot cx="3" cy="6" r="2.5" {}
                    path.gline d="M3 6H28" {}
                    path.ghead2 d="M34 6l-8 -4.5v9z" {}
                }
            }
        }
    };
    html! {
        ul.glegend {
            li { (sample(false)) " foreign key, from the column to what it references" }
            @if ask.guess { li { (sample(true)) " guess from a column name, not a foreign key" } }
            @if ask.table.is_some() && s.links.iter().any(|l| l.line.from != l.line.to) {
                li { "Next to the centre: tables on the left point to it, and it points to tables on the right." }
            }
            @if s.items.iter().any(|i| i.hidden > 0) { li { b { "+2" } " related tables that are not drawn" } }
        }
    }
}

fn details(h: &Here, ask: &Ask, g: &Graph, i: usize, hidden: usize) -> Markup {
    let node = &g.nodes[i];
    let key = (node.schema.clone(), node.name.clone());
    let is_centre = ask.table.as_ref() == Some(&node.name) && ask.schema == node.schema;
    let expanded = ask.expand.contains(&key);
    let list = |heading: &str, edges: Vec<&Edge>| {
        html! {
            @if !edges.is_empty() {
                h3 { (heading) " (" (edges.iter().filter(|e| !e.guessed).count())
                    @if edges.iter().any(|e| e.guessed) { " + " (plural(edges.iter().filter(|e| e.guessed).count(), "guess", "guesses")) }
                    ")" }
                ul { @for e in edges { li { (edge_text(g, e, &ask.schema)) } } }
            }
        }
    };
    html! {
        h2 { (label(node, &ask.schema)) }
        p.muted.small {
            @if node.missing { "A foreign key points here, but this table does not exist or is not visible to you." }
            @else {
                (tag(node).unwrap_or("table")) " in " (node.schema) ", " (plural(node.columns.len(), "column", "columns"))
            }
        }
        @if !node.missing {
            div.actions {
                a.btn href=(format!("{}/data", data_href(h, node))) { "Data" }
                a.btn.ghost href=(data_href(h, node)) { "Structure" }
            }
        }
        div.actions {
            @if !is_centre && !node.missing {
                a.btn.ghost href=(ask.centred(node).href(h)) data-focus=(join_key(&key.0, &key.1)) {
                    @if ask.table.is_some() { "Centre here" } @else { "Graph of this table" }
                }
            }
            @if ask.table.is_some() {
                @if expanded {
                    a.btn.ghost href=(ask.with(|a| a.expand.retain(|x| *x != key)).href(h)) data-focus=(join_key(&key.0, &key.1)) { "Collapse" }
                } @else if hidden > 0 {
                    a.btn.ghost href=(ask.with(|a| a.expand.push(key.clone())).href(h)) data-focus=(join_key(&key.0, &key.1)) {
                        "Expand by one level (+" (hidden) ")"
                    }
                }
            }
        }
        (list("References", g.edges.iter().filter(|e| e.from == i).collect()))
        (list("Referenced by", g.edges.iter().filter(|e| e.to == i).collect()))
    }
}

/// The text alternative: every relation of the drawing, in a plain table.
fn relations(h: &Here, g: &Graph, s: &Scene, home: &str) -> Markup {
    let mut rows: Vec<(usize, Option<usize>)> = (s.links.iter().enumerate())
        .flat_map(|(k, l)| l.edges.iter().map(move |&e| (e, Some(k))))
        .collect();
    let drawn: BTreeSet<usize> = rows.iter().map(|r| r.0).collect();
    rows.extend(
        (0..g.edges.len())
            .filter(|e| !drawn.contains(e))
            .filter(|&e| {
                s.closed.contains_key(&g.edges[e].from) && s.closed.contains_key(&g.edges[e].to)
            })
            .map(|e| (e, None)),
    );
    rows.sort_unstable();
    let cell = |i: usize| {
        let node = &g.nodes[i];
        html! {
            @if node.missing { (label(node, home)) }
            @else { a href=(data_href(h, node)) { (label(node, home)) } }
        }
    };
    let list = |c: Vec<&str>| c.join(", ");
    html! {
        details.grelations #graph-relations open[rows.len() <= 40] {
            summary { "Relations as a table (" (rows.len()) ")" }
            div.scroll tabindex="0" role="region" aria-label="Relations as a table" {
                table.grid {
                    thead { tr {
                        th scope="col" { "Table" } th scope="col" { "Column" }
                        th scope="col" { "References" } th scope="col" { "Column" }
                        th scope="col" { "Kind" } th scope="col" { span.sr { "Show" } }
                    } }
                    tbody {
                        @for (e, link) in rows {
                            @let edge = &g.edges[e];
                            tr {
                                td { (cell(edge.from)) }
                                td.mono { (list(edge.pairs.iter().map(|p| p.0.as_str()).collect())) }
                                td { (cell(edge.to)) }
                                td.mono { (list(edge.pairs.iter().map(|p| p.1.as_str()).collect())) }
                                td { @if edge.guessed { span.badge.guess { "guess" } }
                                    @else { "foreign key" @if !edge.name.is_empty() { " " span.muted { (edge.name) } } } }
                                td { @match link {
                                    Some(k) => button.ghost.small type="button" data-link=(k)
                                        aria-label=(format!("Show {} in the graph", edge_text(g, edge, home))) { "Show" },
                                    None => span.muted.small { "in a group" },
                                } }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::{ForeignKey, GraphTable, Relations};

    fn graph_of(tables: &[&str], keys: &[(&str, &str, &str)]) -> Graph {
        let tables = tables.iter().map(|t| GraphTable {
            schema: "s".into(),
            name: t.to_string(),
            kind: "table".into(),
            columns: vec![
                ("id".into(), "integer".into(), true),
                ("note<b>".into(), "text".into(), false),
            ],
        });
        let keys = keys.iter().map(|(from, column, to)| {
            let key = ForeignKey {
                name: format!("{from}_{column}"),
                columns: vec![column.to_string()],
                ref_schema: "s".into(),
                ref_table: to.to_string(),
                ref_columns: vec!["id".into()],
            };
            ("s".to_string(), from.to_string(), key)
        });
        let rel = Relations {
            tables: tables.collect(),
            keys: keys.collect(),
        };
        Graph::build(rel, false)
    }

    fn ask(q: &str) -> Ask {
        Ask::parse(&crate::web::Form::parse(q.as_bytes()), "s".into())
    }

    #[test]
    fn names_are_escaped_in_the_file() {
        let evil = "<script>alert('\"&\")</script>\u{1}";
        let g = graph_of(&["a", evil], &[("a", "note<b>", evil)]);
        let ask = ask("table=a");
        let svg = svg_file(&g, &Scene::build(&g, &ask).unwrap(), &ask);
        assert!(!svg.contains("<script"), "{svg}");
        assert!(!svg.contains("<b>"));
        assert!(!svg.contains('\u{1}'), "XML forbids control characters");
        assert!(svg.contains("&lt;script&gt;"));
        assert!(svg.starts_with("<?xml"));
        assert!(!svg.contains("href"), "a file has no links back");
    }

    #[test]
    fn keys_survive_the_url() {
        for (s, t) in [("a", "b"), ("a.b", "c%2Ed"), ("", "x y&z"), ("%", ".")] {
            let key = join_key(s, t);
            assert_eq!(split_key(&key), Some((s.into(), t.into())), "{key}");
        }
        assert_eq!(split_key("nodot"), None);
    }

    #[test]
    fn odd_urls_fall_back() {
        assert_eq!(ask("depth=0").depth, Some(1));
        assert_eq!(ask("depth=-3").depth, Some(1));
        assert_eq!(ask("depth=wide").depth, Some(1));
        assert_eq!(ask("depth=all").depth, None);
        assert_eq!(ask("table=").table, None);
        assert!(ask("x=junk&x=s.a").expand == [("s".to_string(), "a".to_string())]);
    }

    #[test]
    fn a_missing_table_is_no_scene() {
        let g = graph_of(&["a"], &[]);
        assert!(Scene::build(&g, &ask("table=b")).is_none());
    }

    #[test]
    fn expanding_adds_one_level_of_one_table() {
        let g = graph_of(
            &["a", "b", "c", "d", "e"],
            &[
                ("a", "x", "b"),
                ("b", "x", "c"),
                ("c", "x", "d"),
                ("e", "x", "a"),
            ],
        );
        let drawn = |q: &str| {
            let s = Scene::build(&g, &ask(q)).unwrap();
            let mut names: Vec<&str> = (s.box_of.keys())
                .map(|&i| g.nodes[i].name.as_str())
                .collect();
            names.sort();
            names.concat()
        };
        assert_eq!(drawn("table=a"), "abe");
        assert_eq!(drawn("table=a&x=s.b"), "abce");
        assert_eq!(drawn("table=a&x=s.b&x=s.c"), "abcde");
        // Not shown, so there is nothing to expand yet.
        assert_eq!(drawn("table=a&x=s.c"), "abe");
        assert_eq!(drawn("table=a&depth=all"), "abcde");
        let s = Scene::build(&g, &ask("table=a")).unwrap();
        assert_eq!(s.items[s.box_of[&1]].hidden, 1, "b says that c is missing");
    }

    #[test]
    fn a_large_graph_says_what_it_leaves_out() {
        let names: Vec<String> = (0..200).map(|i| format!("item{i:03}_x")).collect();
        let mut tables: Vec<&str> = names.iter().map(String::as_str).collect();
        tables.push("hub");
        let keys: Vec<_> = names.iter().map(|n| (n.as_str(), "x", "hub")).collect();
        let g = graph_of(&tables, &keys);
        let s = Scene::build(&g, &ask("table=hub")).unwrap();
        assert_eq!((s.box_of.len(), s.total), (graph::MAX_DRAWN, 201));
        assert_eq!(s.items[0].hidden, 201 - graph::MAX_DRAWN);
        let s = Scene::build(&g, &ask("table=hub&full=1")).unwrap();
        assert_eq!(s.box_of.len(), 201);

        let s = Scene::build(&g, &ask("")).unwrap();
        assert_eq!(s.box_of.len() + s.closed.len(), 201, "every table counts");
        assert_eq!(s.box_of.len(), graph::HUBS);
        // Each foreign key is on a line, or inside a group.
        let on_lines: usize = s.links.iter().map(|l| l.edges.len()).sum();
        assert_eq!(on_lines, 200);
        let s = Scene::build(&g, &ask(&format!("open={}", OTHER.replace(' ', "+")))).unwrap();
        assert_eq!(s.box_of.len(), 201, "the group is open");
        let s = Scene::build(&g, &ask("full=1")).unwrap();
        assert!(s.closed.is_empty());
    }
}

//! The relation graph: which tables a drawing shows, and where they go.
//!
//! Nothing here talks to a database or knows about HTML. The same input always
//! gives the same picture: every step works on ordered lists.

use crate::catalog::{GraphTable, Relations};
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};

/// A table graph draws this many tables before it asks.
pub const MAX_DRAWN: usize = 150;
/// A database graph with more related tables than this starts grouped.
pub const GROUP_OVER: usize = 60;
/// Tables that a grouped graph always draws, by number of relations.
pub const HUBS: usize = 12;
/// Fewer tables than this do not make a group of their own.
const GROUP_MIN: usize = 3;
/// The group for tables whose first word is too rare. No table name has a space
/// in front, so this cannot collide with a real group.
pub const OTHER: &str = " other";

// ---- model ----------------------------------------------------------------

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Column {
    pub name: String,
    pub data_type: String,
    pub pk: bool,
    /// Part of a real foreign key.
    pub fk: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Node {
    pub schema: String,
    pub name: String,
    pub kind: String,
    pub columns: Vec<Column>,
    /// A key points here, but the catalog has no such table.
    pub missing: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Edge {
    pub from: usize,
    pub to: usize,
    pub name: String,
    /// Column and referenced column, in key order.
    pub pairs: Vec<(String, String)>,
    /// Made up from column names, not a foreign key.
    pub guessed: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Graph {
    /// Sorted by schema and name.
    pub nodes: Vec<Node>,
    pub edges: Vec<Edge>,
    /// Related nodes in both directions, sorted, without the node itself.
    near: Vec<Vec<usize>>,
}

impl Graph {
    pub fn build(rel: Relations, guess: bool) -> Graph {
        let mut nodes: Vec<Node> = rel.tables.into_iter().map(Node::from).collect();
        for (_, _, k) in &rel.keys {
            if !nodes.iter().any(|n| n.is(&k.ref_schema, &k.ref_table)) {
                nodes.push(Node {
                    schema: k.ref_schema.clone(),
                    name: k.ref_table.clone(),
                    kind: "missing".into(),
                    missing: true,
                    ..Node::default()
                });
            }
        }
        nodes.sort_by(|a, b| (&a.schema, &a.name).cmp(&(&b.schema, &b.name)));
        nodes.dedup_by(|a, b| a.schema == b.schema && a.name == b.name);
        let mut g = Graph {
            nodes,
            ..Graph::default()
        };
        let index: HashMap<(String, String), usize> = (g.nodes.iter().enumerate())
            .map(|(i, n)| ((n.schema.clone(), n.name.to_lowercase()), i))
            .collect();
        for (schema, table, k) in rel.keys {
            let at = |s: &str, t: &str| {
                // An exact name first: two names may differ only in case.
                g.find(s, t)
                    .or_else(|| index.get(&(s.to_string(), t.to_lowercase())).copied())
            };
            let (Some(from), Some(to)) = (at(&schema, &table), at(&k.ref_schema, &k.ref_table))
            else {
                continue;
            };
            for c in &mut g.nodes[from].columns {
                c.fk |= k.columns.contains(&c.name);
            }
            let mut refs = k.ref_columns.into_iter();
            g.edges.push(Edge {
                from,
                to,
                name: k.name,
                pairs: (k.columns.into_iter())
                    .map(|c| (c, refs.next().unwrap_or_default()))
                    .collect(),
                guessed: false,
            });
        }
        if guess {
            let found = g.guesses();
            g.edges.extend(found);
        }
        g.edges.sort_by(|a, b| {
            (a.from, a.guessed, &a.name, &a.pairs).cmp(&(b.from, b.guessed, &b.name, &b.pairs))
        });
        let mut near = vec![BTreeSet::new(); g.nodes.len()];
        for e in g.edges.iter().filter(|e| e.from != e.to) {
            near[e.from].insert(e.to);
            near[e.to].insert(e.from);
        }
        g.near = near.into_iter().map(|s| s.into_iter().collect()).collect();
        g
    }

    pub fn find(&self, schema: &str, name: &str) -> Option<usize> {
        self.nodes
            .binary_search_by(|n| (n.schema.as_str(), n.name.as_str()).cmp(&(schema, name)))
            .ok()
    }

    pub fn near(&self, i: usize) -> &[usize] {
        &self.near[i]
    }

    /// `customer_id` probably means `customers.id`. Only when exactly one table
    /// of the same schema has a fitting name, and its key has a fitting type.
    fn guesses(&self) -> Vec<Edge> {
        let mut by_name: HashMap<(&str, String), Vec<usize>> = HashMap::new();
        for (i, n) in self.nodes.iter().enumerate() {
            if n.kind == "table" {
                by_name
                    .entry((&n.schema, n.name.to_lowercase()))
                    .or_default()
                    .push(i);
            }
        }
        let mut out = Vec::new();
        for (from, n) in self.nodes.iter().enumerate() {
            if n.kind != "table" {
                continue;
            }
            for c in n.columns.iter().filter(|c| !c.fk) {
                let Some(stem) = id_stem(&c.name) else {
                    continue;
                };
                let hits: Vec<usize> = (plurals(&stem).into_iter())
                    .filter_map(|name| by_name.get(&(n.schema.as_str(), name)))
                    .flatten()
                    .copied()
                    .collect();
                let [to] = hits[..] else { continue };
                let mut keys = self.nodes[to].columns.iter().filter(|k| k.pk);
                let (Some(key), None) = (keys.next(), keys.next()) else {
                    continue;
                };
                let same = to == from && key.name == c.name;
                let named =
                    key.name.eq_ignore_ascii_case("id") || key.name.eq_ignore_ascii_case(&c.name);
                if !same && named && compatible(&c.data_type, &key.data_type) {
                    out.push(Edge {
                        from,
                        to,
                        name: String::new(),
                        pairs: vec![(c.name.clone(), key.name.clone())],
                        guessed: true,
                    });
                }
            }
        }
        out
    }

    /// The tables of a table graph, nearest first, with their distance.
    ///
    /// Everything within `depth` steps in either direction (`None` = no limit),
    /// then the direct relations of each expanded table that is itself shown.
    pub fn around(
        &self,
        centre: usize,
        depth: Option<usize>,
        expanded: &[usize],
    ) -> Vec<(usize, usize)> {
        let mut dist = BTreeMap::from([(centre, 0)]);
        let mut order = vec![(centre, 0)];
        let mut queue = VecDeque::from([centre]);
        while let Some(i) = queue.pop_front() {
            let d = dist[&i];
            if depth.is_some_and(|max| d >= max) && !expanded.contains(&i) {
                continue;
            }
            for &j in self.near(i) {
                if let std::collections::btree_map::Entry::Vacant(e) = dist.entry(j) {
                    e.insert(d + 1);
                    order.push((j, d + 1));
                    queue.push_back(j);
                }
            }
        }
        order
    }

    /// Number of related tables of `i` that `shown` leaves out.
    pub fn hidden(&self, i: usize, shown: &BTreeSet<usize>) -> usize {
        self.near(i).iter().filter(|j| !shown.contains(j)).count()
    }

    /// The part of the graph that belongs to `schema`: its own tables, and
    /// tables of other schemas with a direct relation to one of them.
    pub fn schema_nodes(&self, schema: &str) -> (Vec<usize>, Vec<usize>) {
        let own = |i: usize| self.nodes[i].schema == schema;
        let selfish: BTreeSet<usize> = (self.edges.iter())
            .filter(|e| e.from == e.to)
            .map(|e| e.from)
            .collect();
        let mut related = Vec::new();
        let mut alone = Vec::new();
        for i in 0..self.nodes.len() {
            if own(i) {
                if self.near(i).is_empty() && !selfish.contains(&i) {
                    alone.push(i);
                } else {
                    related.push(i);
                }
            } else if self.near(i).iter().any(|&j| own(j)) {
                related.push(i);
            }
        }
        (related, alone)
    }

    /// Give each table of a large graph a group, by the first word of its name.
    /// The best connected tables get none, so they stay visible.
    pub fn grouping(&self, nodes: &[usize]) -> BTreeMap<usize, String> {
        let mut hubs: Vec<usize> = nodes.to_vec();
        hubs.sort_by_key(|&i| (std::cmp::Reverse(self.near(i).len()), i));
        hubs.truncate(HUBS);
        let rest: Vec<usize> = (nodes.iter().copied())
            .filter(|i| !hubs.contains(i))
            .collect();
        let mut size: HashMap<String, usize> = HashMap::new();
        for &i in &rest {
            *size.entry(first_word(&self.nodes[i].name)).or_default() += 1;
        }
        rest.into_iter()
            .map(|i| {
                let word = first_word(&self.nodes[i].name);
                let known = size[&word] >= GROUP_MIN;
                (i, if known { word } else { OTHER.to_string() })
            })
            .collect()
    }
}

impl Node {
    fn is(&self, schema: &str, name: &str) -> bool {
        self.schema == schema && self.name.eq_ignore_ascii_case(name)
    }
}

impl From<GraphTable> for Node {
    fn from(t: GraphTable) -> Node {
        Node {
            schema: t.schema,
            name: t.name,
            kind: t.kind,
            missing: false,
            columns: (t.columns.into_iter())
                .map(|(name, data_type, pk)| Column {
                    name,
                    data_type,
                    pk,
                    fk: false,
                })
                .collect(),
        }
    }
}

/// `customer_id` and `customerId` give `customer`.
fn id_stem(column: &str) -> Option<String> {
    let stem = column
        .strip_suffix("_id")
        .or_else(|| column.strip_suffix("_ID"))
        .or_else(|| column.strip_suffix("Id"))?;
    (!stem.is_empty()).then(|| stem.to_lowercase())
}

/// Table names that a column called `stem`_id may mean.
fn plurals(stem: &str) -> Vec<String> {
    let mut out = vec![stem.to_string(), format!("{stem}s"), format!("{stem}es")];
    if let Some(s) = stem.strip_suffix('y') {
        out.push(format!("{s}ies"));
    }
    out
}

/// Types that can hold the same key. Sizes do not matter, kinds do.
fn compatible(a: &str, b: &str) -> bool {
    fn family(t: &str) -> String {
        let t = t.to_lowercase();
        let word = t.split(['(', ' ']).next().unwrap_or_default();
        match word {
            "int" | "integer" | "bigint" | "smallint" | "mediumint" | "tinyint" | "int2"
            | "int4" | "int8" | "serial" | "bigserial" => "whole number".into(),
            "char" | "varchar" | "character" | "text" | "tinytext" | "mediumtext" | "longtext"
            | "bpchar" | "citext" => "text".into(),
            _ => t,
        }
    }
    family(a) == family(b)
}

/// `orders`, `order_items` and `OrderNotes` all start with `order`.
fn first_word(name: &str) -> String {
    let mut word = String::new();
    let mut lower_seen = false;
    for c in name.trim_start_matches('_').chars() {
        if matches!(c, '_' | '-' | '.' | ' ') || (c.is_uppercase() && lower_seen) {
            break;
        }
        lower_seen |= c.is_lowercase();
        word.extend(c.to_lowercase());
    }
    if let Some(s) = word.strip_suffix("ies").filter(|s| s.len() > 1) {
        return format!("{s}y");
    }
    match word.strip_suffix('s') {
        Some(s) if s.len() > 2 && !s.ends_with('s') => s.to_string(),
        _ => word,
    }
}

// ---- layout ---------------------------------------------------------------

/// Space between columns of boxes; all curves stay inside it.
const GUTTER: f64 = 64.0;
/// Space between components.
const APART: f64 = 48.0;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Size {
    pub w: f64,
    pub h: f64,
}

/// A line between two boxes. The heights are measured from the top of each box.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Line {
    pub from: usize,
    pub to: usize,
    pub from_y: f64,
    pub to_y: f64,
    pub guessed: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

type Point = (f64, f64);

/// Cubic curves, end to end. The last one always arrives horizontally.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Route(pub Vec<[Point; 4]>);

impl Route {
    fn curve(a: Point, b: Point) -> [Point; 4] {
        let mid = (a.0 + b.0) / 2.0;
        [a, (mid, a.1), (mid, b.1), b]
    }

    /// The `d` attribute of an SVG path.
    pub fn d(&self) -> String {
        let n = |v: f64| format!("{}", (v * 10.0).round() / 10.0);
        let mut out = String::new();
        for (i, [a, b, c, d]) in self.0.iter().enumerate() {
            if i == 0 {
                out += &format!("M{} {}", n(a.0), n(a.1));
            }
            if a.1 == d.1 && b.1 == a.1 {
                out += &format!("H{}", n(d.0));
            } else {
                out += &format!(
                    "C{} {} {} {} {} {}",
                    n(b.0),
                    n(b.1),
                    n(c.0),
                    n(c.1),
                    n(d.0),
                    n(d.1)
                );
            }
        }
        out
    }

    /// Where the line ends, and whether it moves right when it gets there.
    pub fn end(&self) -> (Point, bool) {
        let [_, _, c, d] = self.0.last().copied().unwrap_or_default();
        (d, d.0 > c.0)
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Layout {
    pub boxes: Vec<Rect>,
    /// One for each line, in the same order.
    pub routes: Vec<Route>,
    pub w: f64,
    pub h: f64,
}

/// Place every box. Each connected part is arranged on its own, around `centre`
/// or around its best connected box, and the parts are then put on shelves.
pub fn layout(sizes: &[Size], lines: &[Line], centre: Option<usize>) -> Layout {
    let n = sizes.len();
    let mut near = vec![BTreeSet::new(); n];
    for l in lines.iter().filter(|l| l.from != l.to) {
        near[l.from].insert(l.to);
        near[l.to].insert(l.from);
    }
    let mut part_of = vec![usize::MAX; n];
    let mut parts: Vec<Vec<usize>> = Vec::new();
    for start in 0..n {
        if part_of[start] != usize::MAX {
            continue;
        }
        let mut part = vec![start];
        part_of[start] = parts.len();
        let mut k = 0;
        while k < part.len() {
            for &j in &near[part[k]] {
                if part_of[j] == usize::MAX {
                    part_of[j] = parts.len();
                    part.push(j);
                }
            }
            k += 1;
        }
        part.sort_unstable();
        parts.push(part);
    }

    let mut out = Layout {
        boxes: vec![Rect::default(); n],
        routes: vec![Route::default(); lines.len()],
        ..Layout::default()
    };
    let mut placed: Vec<Part> = (parts.iter())
        .map(|part| {
            let hub = centre.filter(|c| part.contains(c)).unwrap_or_else(|| {
                let best = |&&i: &&usize| (near[i].len(), std::cmp::Reverse(i));
                part.iter().max_by_key(best).copied().unwrap_or_default()
            });
            let mine: Vec<usize> = (0..lines.len())
                .filter(|&l| part.binary_search(&lines[l].from).is_ok())
                .collect();
            arrange(sizes, lines, &near, part, &mine, hub)
        })
        .collect();
    placed.sort_by(|a, b| b.h.total_cmp(&a.h).then(b.w.total_cmp(&a.w)));

    let area: f64 = placed.iter().map(|p| (p.w + APART) * (p.h + APART)).sum();
    let widest = placed.iter().map(|p| p.w).fold(0.0, f64::max);
    let shelf = widest.max((area * 1.8).sqrt());
    let (mut x, mut y, mut row) = (0.0, 0.0, 0.0_f64);
    for p in placed {
        if x > 0.0 && x + p.w > shelf {
            y += row + APART;
            (x, row) = (0.0, 0.0);
        }
        for (i, r) in p.boxes {
            out.boxes[i] = Rect {
                x: r.x + x,
                y: r.y + y,
                ..r
            };
        }
        for (l, r) in p.routes {
            let moved = r.0.iter().map(|c| c.map(|q| (q.0 + x, q.1 + y)));
            out.routes[l] = Route(moved.collect());
        }
        out.w = out.w.max(x + p.w);
        row = row.max(p.h);
        out.h = out.h.max(y + p.h);
        x += p.w + APART;
    }
    out
}

/// One arranged component, with its top left corner at 0, 0.
struct Part {
    boxes: Vec<(usize, Rect)>,
    routes: Vec<(usize, Route)>,
    w: f64,
    h: f64,
}

/// What stands in a column: a box, or a lane kept free for lines to pass.
struct Item {
    lane: bool,
    h: f64,
    /// Middle.
    y: f64,
    left: Vec<usize>,
    right: Vec<usize>,
}

/// Columns of boxes. Boxes that point at the hub go left of it, boxes it points
/// at go right, and each further step goes one column further out. A line that
/// skips a column gets a lane there, so it never crosses a box.
fn arrange(
    sizes: &[Size],
    lines: &[Line],
    near: &[BTreeSet<usize>],
    part: &[usize],
    mine: &[usize],
    hub: usize,
) -> Part {
    // Rank: signed distance from the hub.
    let points: BTreeSet<usize> = (mine.iter())
        .filter(|&&l| lines[l].from == hub)
        .map(|&l| lines[l].to)
        .collect();
    let mut rank: HashMap<usize, i64> = HashMap::from([(hub, 0)]);
    let mut ranks: BTreeMap<i64, Vec<usize>> = BTreeMap::from([(0, vec![hub])]);
    let mut queue = VecDeque::from([hub]);
    while let Some(i) = queue.pop_front() {
        for &j in &near[i] {
            if rank.contains_key(&j) {
                continue;
            }
            let r = match rank[&i] {
                0 if points.contains(&j) => 1,
                0 => -1,
                r => r + r.signum(),
            };
            rank.insert(j, r);
            ranks.entry(r).or_default().push(j);
            queue.push_back(j);
        }
    }

    // A rank that would be too tall takes several columns.
    let area: f64 = (part.iter())
        .map(|&i| (sizes[i].w + GUTTER) * (sizes[i].h + 24.0))
        .sum();
    let tallest = (area / 1.6).sqrt().max(620.0);
    let mut columns: Vec<Vec<usize>> = Vec::new();
    for (r, members) in &ranks {
        let mut split: Vec<Vec<usize>> = Vec::new();
        let mut h = f64::MAX;
        for &i in members {
            if h + sizes[i].h > tallest {
                split.push(Vec::new());
                h = 0.0;
            }
            h += sizes[i].h + 18.0;
            split.last_mut().expect("just pushed").push(i);
        }
        if *r < 0 {
            split.reverse();
        }
        columns.extend(split);
    }
    let mut column_of: HashMap<usize, usize> = HashMap::new();
    let mut items: Vec<Item> = Vec::new();
    let mut item_of: HashMap<usize, usize> = HashMap::new();
    let mut stacks: Vec<Vec<usize>> = Vec::new();
    let item = |lane, h| Item {
        lane,
        h,
        y: 0.0,
        left: vec![],
        right: vec![],
    };
    for (c, members) in columns.iter().enumerate() {
        let mut stack = Vec::new();
        for &i in members {
            column_of.insert(i, c);
            item_of.insert(i, items.len());
            stack.push(items.len());
            items.push(item(false, sizes[i].h));
        }
        stacks.push(stack);
    }

    // Lanes. Lines to the same box share one, so a busy table does not push
    // everything apart; guesses stay separate because they are dashed.
    let mut lanes: HashMap<(usize, bool, usize), usize> = HashMap::new();
    let mut passes: Vec<Vec<usize>> = Vec::new();
    for &l in mine {
        let line = &lines[l];
        let (a, b) = (column_of[&line.from], column_of[&line.to]);
        let between: Vec<usize> = if a < b {
            (a + 1..b).collect()
        } else {
            (b + 1..a).rev().collect()
        };
        let mut path = vec![item_of[&line.from]];
        for c in between {
            let id = *lanes.entry((line.to, line.guessed, c)).or_insert_with(|| {
                items.push(item(true, 2.0));
                stacks[c].push(items.len() - 1);
                items.len() - 1
            });
            path.push(id);
        }
        path.push(item_of[&line.to]);
        if a != b {
            for w in path.windows(2) {
                let (l, r) = if a < b { (w[0], w[1]) } else { (w[1], w[0]) };
                items[l].right.push(r);
                items[r].left.push(l);
            }
        }
        passes.push(path);
    }

    // Move everything towards what it is connected to, then settle the order.
    for stack in &stacks {
        let wish = vec![0.0; stack.len()];
        settle(&mut items, stack, &wish);
    }
    const SWEEPS: usize = 12;
    for sweep in 0..SWEEPS {
        let rightwards = sweep % 2 == 0;
        for k in 0..stacks.len() {
            let c = if rightwards { k } else { stacks.len() - 1 - k };
            let wish = |i: usize| {
                let it = &items[i];
                let both = sweep >= SWEEPS - 4;
                let mut sum = (0.0, 0);
                for (use_side, side) in [
                    (rightwards || both, &it.left),
                    (!rightwards || both, &it.right),
                ] {
                    if use_side {
                        for &j in side {
                            sum = (sum.0 + items[j].y, sum.1 + 1);
                        }
                    }
                }
                if sum.1 == 0 {
                    it.y
                } else {
                    sum.0 / f64::from(sum.1)
                }
            };
            let mut wished: Vec<(f64, usize)> = stacks[c].iter().map(|&i| (wish(i), i)).collect();
            if sweep < SWEEPS - 4 {
                wished.sort_by(|a, b| a.0.total_cmp(&b.0));
            }
            let (wish, stack): (Vec<f64>, Vec<usize>) = wished.into_iter().unzip();
            settle(&mut items, &stack, &wish);
            stacks[c] = stack;
        }
    }

    // Final coordinates.
    let mut busy = vec![0usize; columns.len() + 1];
    for &l in mine {
        let (a, b) = (column_of[&lines[l].from], column_of[&lines[l].to]);
        if a == b {
            busy[a + 1] += 1;
        }
        for gutter in &mut busy[a.min(b) + 1..=a.max(b)] {
            *gutter += 1;
        }
    }
    let mut xs: Vec<(f64, f64)> = Vec::new();
    let mut x = 0.0;
    for (c, members) in columns.iter().enumerate() {
        let w = members.iter().map(|&i| sizes[i].w).fold(0.0, f64::max);
        xs.push((x, x + w));
        x += w + GUTTER + (busy[c + 1] as f64 * 2.0).min(90.0);
    }
    let top = (items.iter())
        .map(|i| i.y - i.h / 2.0)
        .fold(f64::MAX, f64::min);
    let bottom = (items.iter())
        .map(|i| i.y + i.h / 2.0)
        .fold(f64::MIN, f64::max);
    let boxes: Vec<(usize, Rect)> = (part.iter())
        .map(|&i| {
            let (left, right) = xs[column_of[&i]];
            let it = &items[item_of[&i]];
            let rect = Rect {
                x: left,
                y: (it.y - it.h / 2.0 - top).round(),
                // One width for a column: a line leaves a box straight into the gutter.
                w: right - left,
                h: it.h,
            };
            (i, rect)
        })
        .collect();
    let rect: HashMap<usize, Rect> = boxes.iter().copied().collect();
    let mut twins: HashMap<(usize, usize, i64, i64), i32> = HashMap::new();
    let mut routes = Vec::new();
    let mut right_edge = xs.last().map_or(0.0, |x| x.1);
    for (&l, path) in mine.iter().zip(&passes) {
        let line = &lines[l];
        let (a, b) = (column_of[&line.from], column_of[&line.to]);
        let (ra, rb) = (rect[&line.from], rect[&line.to]);
        // Lines that would lie exactly on each other move apart a little.
        let twin = twins
            .entry((line.from, line.to, line.from_y as i64, line.to_y as i64))
            .or_default();
        let shift = f64::from(match *twin % 4 {
            0 => 0,
            1 => 4,
            2 => -4,
            _ => 7,
        });
        *twin += 1;
        let (y1, y2) = (ra.y + line.from_y + shift, rb.y + line.to_y);
        let route = if a == b {
            // Out into the gutter and back.
            let x = ra.x + ra.w;
            let y2 = if (y1 - y2).abs() < 6.0 { y2 + 10.0 } else { y2 };
            let out = 40.0 + shift;
            right_edge = right_edge.max(x + out);
            vec![[(x, y1), (x + out, y1), (x + out, y2), (x, y2)]]
        } else {
            let forward = a < b;
            let side = |c: usize, leaving: bool| {
                if forward == leaving { xs[c].1 } else { xs[c].0 }
            };
            let mut at = (side(a, true), y1);
            let mut c = a;
            let mut curves = Vec::new();
            for &lane in &path[1..path.len() - 1] {
                c = if forward { c + 1 } else { c - 1 };
                let y = items[lane].y - top;
                let into = (side(c, false), y);
                let out = (side(c, true), y);
                curves.push(Route::curve(at, into));
                curves.push(Route::curve(into, out));
                at = out;
            }
            curves.push(Route::curve(at, (side(b, false), y2)));
            curves
        };
        routes.push((l, Route(route)));
    }
    Part {
        boxes,
        routes,
        w: right_edge,
        h: bottom - top,
    }
}

/// Put a column's items as near to their wishes as possible, in this order and
/// without overlap: least squares, by merging blocks that would collide.
fn settle(items: &mut [Item], stack: &[usize], wish: &[f64]) {
    // `offset` is the smallest possible distance from the first item.
    let mut offset = Vec::with_capacity(stack.len());
    let mut at = 0.0;
    for (k, &i) in stack.iter().enumerate() {
        if k > 0 {
            let before = &items[stack[k - 1]];
            let gap = match (before.lane, items[i].lane) {
                (true, true) => 5.0,
                (false, false) => 18.0,
                _ => 12.0,
            };
            at += (before.h + items[i].h) / 2.0 + gap;
        }
        offset.push(at);
    }
    let mut blocks: Vec<(f64, usize)> = Vec::new();
    for k in 0..stack.len() {
        let mut block = (wish[k] - offset[k], 1);
        while let Some(&(mean, n)) = blocks.last() {
            if mean <= block.0 {
                break;
            }
            blocks.pop();
            let total = n + block.1;
            block = (
                (mean * n as f64 + block.0 * block.1 as f64) / total as f64,
                total,
            );
        }
        blocks.push(block);
    }
    let mut k = 0;
    for (mean, n) in blocks {
        for _ in 0..n {
            items[stack[k]].y = mean + offset[k];
            k += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::ForeignKey;

    type Col<'a> = (&'a str, &'a str, bool);

    fn table(name: &str, columns: &[Col]) -> GraphTable {
        let (schema, name) = name.split_once('.').unwrap_or(("s", name));
        GraphTable {
            schema: schema.into(),
            name: name.into(),
            kind: "table".into(),
            columns: (columns.iter())
                .map(|(n, t, pk)| (n.to_string(), t.to_string(), *pk))
                .collect(),
        }
    }

    fn key(from: &str, columns: &[&str], to: &str, refs: &[&str]) -> (String, String, ForeignKey) {
        let split = |t: &str| {
            let (s, t) = t.split_once('.').unwrap_or(("s", t));
            (s.to_string(), t.to_string())
        };
        let own = |c: &[&str]| c.iter().map(|c| c.to_string()).collect::<Vec<_>>();
        let (schema, table) = split(from);
        let (ref_schema, ref_table) = split(to);
        let k = ForeignKey {
            name: format!("{from}:{}", columns.join("+")),
            columns: own(columns),
            ref_schema,
            ref_table,
            ref_columns: own(refs),
        };
        (schema, table, k)
    }

    /// Tables a, b, ... with one `id` and these `x` -> `id` keys.
    fn plain(names: &[&str], keys: &[(&str, &str)]) -> Graph {
        let cols: [Col; 2] = [("id", "int", true), ("x", "int", false)];
        let rel = Relations {
            tables: names.iter().map(|n| table(n, &cols)).collect(),
            keys: (keys.iter())
                .map(|(a, b)| key(a, &["x"], b, &["id"]))
                .collect(),
        };
        Graph::build(rel, false)
    }

    fn names(g: &Graph, found: &[(usize, usize)]) -> Vec<(String, usize)> {
        let name = |&(i, d): &(usize, usize)| (g.nodes[i].name.clone(), d);
        found.iter().map(name).collect()
    }

    #[test]
    fn depth_counts_both_directions() {
        // a -> b -> c -> d, and e -> a
        let g = plain(
            &["a", "b", "c", "d", "e", "z"],
            &[("a", "b"), ("b", "c"), ("c", "d"), ("e", "a")],
        );
        let a = g.find("s", "a").unwrap();
        let at = |d| names(&g, &g.around(a, d, &[]));
        let own = |v: &[(&str, usize)]| {
            v.iter()
                .map(|(n, d)| (n.to_string(), *d))
                .collect::<Vec<_>>()
        };
        assert_eq!(at(Some(1)), own(&[("a", 0), ("b", 1), ("e", 1)]));
        assert_eq!(at(Some(2)), own(&[("a", 0), ("b", 1), ("e", 1), ("c", 2)]));
        assert_eq!(at(None).len(), 5, "z has no relations");
    }

    #[test]
    fn cycles_and_self_references_end() {
        let g = plain(
            &["a", "b", "c"],
            &[("a", "b"), ("b", "c"), ("c", "a"), ("a", "a")],
        );
        assert_eq!(g.around(0, None, &[]).len(), 3);
        assert_eq!(g.near(0), [1, 2], "not its own neighbour");
        assert_eq!(g.edges.iter().filter(|e| e.from == e.to).count(), 1);
        let only_self = plain(&["a", "b"], &[("a", "a")]);
        assert_eq!(only_self.schema_nodes("s"), (vec![0], vec![1]));
    }

    #[test]
    fn composite_and_repeated_keys_stay_apart() {
        let lines: [Col; 2] = [("order_id", "int", true), ("line", "int", true)];
        let notes: [Col; 4] = [
            ("o", "int", false),
            ("l", "int", false),
            ("o2", "int", false),
            ("l2", "int", false),
        ];
        let rel = Relations {
            tables: vec![table("notes", &notes), table("lines", &lines)],
            keys: vec![
                key("notes", &["o", "l"], "lines", &["order_id", "line"]),
                key("notes", &["o2", "l2"], "lines", &["order_id", "line"]),
            ],
        };
        let g = Graph::build(rel, true);
        assert_eq!(g.edges.len(), 2);
        assert_eq!(
            g.edges[0].pairs,
            [
                ("o".to_string(), "order_id".to_string()),
                ("l".to_string(), "line".to_string())
            ]
        );
        assert!(g.nodes[g.edges[0].from].columns.iter().all(|c| c.fk));
        assert_eq!(g.near(0), [1]);
    }

    #[test]
    fn other_schemas_and_missing_tables() {
        let c: [Col; 2] = [("id", "int", true), ("x", "int", false)];
        let rel = Relations {
            tables: vec![
                table("a", &c),
                table("other.a", &c),
                table("other.b", &c),
                table("other.c", &c),
            ],
            keys: vec![
                key("a", &["x"], "other.a", &["id"]),
                key("other.a", &["x"], "other.b", &["id"]),
                key("a", &["id"], "gone", &["id"]),
            ],
        };
        let g = Graph::build(rel, false);
        assert_ne!(g.find("s", "a"), g.find("other", "a"));
        let (related, alone) = g.schema_nodes("s");
        let shown: Vec<_> = related.iter().map(|&i| &*g.nodes[i].name).collect();
        assert_eq!(shown, ["a", "a", "gone"], "other.b is one step too far");
        assert!(alone.is_empty(), "tables of other schemas are not listed");
        assert!(g.nodes[g.find("s", "gone").unwrap()].missing);
    }

    #[test]
    fn guesses_need_one_table_and_a_fitting_type() {
        let id: Col = ("id", "bigint", true);
        let guess = |tables: Vec<GraphTable>, keys| {
            let g = Graph::build(Relations { tables, keys }, true);
            (g.edges.iter())
                .map(|e| {
                    assert!(e.guessed || !e.name.is_empty());
                    let (a, b) = (&g.nodes[e.from].name, &g.nodes[e.to].name);
                    format!("{a}.{}>{b}.{}:{}", e.pairs[0].0, e.pairs[0].1, e.guessed)
                })
                .collect::<Vec<_>>()
        };
        let orders = |c: &str, t: &str| table("orders", &[id, (c, t, false)]);
        let customers = || table("customers", &[id]);
        let found = ["orders.customer_id>customers.id:true"];
        // Sizes and signs may differ, kinds may not.
        assert_eq!(
            guess(
                vec![orders("customer_id", "int(10) unsigned"), customers()],
                vec![]
            ),
            found
        );
        assert!(guess(vec![orders("customer_id", "uuid"), customers()], vec![]).is_empty());
        assert_eq!(
            guess(vec![orders("customerId", "int"), customers()], vec![]),
            ["orders.customerId>customers.id:true"]
        );
        assert_eq!(
            guess(
                vec![orders("category_id", "int"), table("categories", &[id])],
                vec![]
            ),
            ["orders.category_id>categories.id:true"]
        );
        // Two candidates: no guess.
        let two = vec![
            orders("customer_id", "int"),
            customers(),
            table("customer", &[id]),
        ];
        assert!(guess(two, vec![]).is_empty());
        // Another schema, a composite key or a plain word do not count.
        assert!(
            guess(
                vec![orders("customer_id", "int"), table("t.customers", &[id])],
                vec![]
            )
            .is_empty()
        );
        let pair = table("customers", &[id, ("shop", "int", true)]);
        assert!(guess(vec![orders("customer_id", "int"), pair], vec![]).is_empty());
        assert!(guess(vec![orders("paid", "int"), table("pas", &[id])], vec![]).is_empty());
        // The key itself is not a guess, and a real key is never doubled.
        assert!(
            guess(
                vec![table("customers", &[("customer_id", "int", true)])],
                vec![]
            )
            .is_empty()
        );
        assert_eq!(
            guess(
                vec![orders("customer_id", "int"), customers()],
                vec![key("orders", &["customer_id"], "customers", &["id"])]
            ),
            ["orders.customer_id>customers.id:false"]
        );
    }

    #[test]
    fn first_words() {
        for (name, word) in [
            ("orders", "order"),
            ("order_items", "order"),
            ("OrderNotes", "order"),
            ("categories", "category"),
            ("category_links", "category"),
            ("address", "address"),
            ("_hidden_x", "hidden"),
            ("HTTPLog", "httplog"),
            ("is", "is"),
        ] {
            assert_eq!(first_word(name), word, "{name}");
        }
    }

    // ---- layout ----------------------------------------------------------------

    fn overlap(a: &Rect, b: &Rect) -> bool {
        a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h
    }

    /// Boxes of mixed sizes and lines from a small generator, so every run and
    /// every machine tests the same graphs.
    fn sample(n: usize, extra: usize, mut seed: u64) -> (Vec<Size>, Vec<Line>) {
        let mut next = |max: usize| {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (seed >> 33) as usize % max.max(1)
        };
        let sizes: Vec<Size> = (0..n)
            .map(|_| Size {
                w: 120.0 + next(150) as f64,
                h: 28.0 + 17.0 * next(9) as f64,
            })
            .collect();
        let mut lines = Vec::new();
        for k in 0..n + extra {
            // Low numbers are popular, as in real schemas.
            let (from, to) = (k % n, next(n).min(next(n)));
            // A tenth stays without relations.
            if from % 10 == 9 {
                continue;
            }
            lines.push(Line {
                from,
                to,
                from_y: sizes[from].h - 10.0,
                to_y: 14.0,
                guessed: next(6) == 0,
            });
        }
        (sizes, lines)
    }

    fn check(sizes: &[Size], lines: &[Line], l: &Layout) {
        for (i, a) in l.boxes.iter().enumerate() {
            assert!(a.w >= sizes[i].w && a.h == sizes[i].h);
            assert!(a.x >= -0.01 && a.y >= -0.51 && a.x + a.w <= l.w + 0.01);
            for b in &l.boxes[i + 1..] {
                assert!(!overlap(a, b), "{a:?} {b:?}");
            }
        }
        for (line, route) in lines.iter().zip(&l.routes) {
            assert!(!route.0.is_empty());
            for [a, b, c, d] in &route.0 {
                for t in 0..=24 {
                    let t = f64::from(t) / 24.0;
                    let mix = |a: f64, b: f64, c: f64, d: f64| {
                        let u = 1.0 - t;
                        u * u * u * a + 3.0 * u * u * t * b + 3.0 * u * t * t * c + t * t * t * d
                    };
                    let (x, y) = (mix(a.0, b.0, c.0, d.0), mix(a.1, b.1, c.1, d.1));
                    for r in &l.boxes {
                        let inside = x > r.x + 0.5
                            && x < r.x + r.w - 0.5
                            && y > r.y + 0.5
                            && y < r.y + r.h - 0.5;
                        assert!(!inside, "{line:?} runs through {r:?} at {x},{y}");
                    }
                }
            }
        }
    }

    #[test]
    fn no_box_overlaps_and_no_line_crosses_a_box() {
        for (n, extra, seed) in [
            (1, 1, 1),
            (2, 3, 2),
            (7, 4, 3),
            (20, 15, 4),
            (60, 40, 5),
            (60, 200, 6),
            (150, 80, 7),
        ] {
            let (sizes, lines) = sample(n, extra, seed);
            check(&sizes, &lines, &layout(&sizes, &lines, None));
            check(&sizes, &lines, &layout(&sizes, &lines, Some(n / 2)));
        }
    }

    #[test]
    fn the_same_input_gives_the_same_picture() {
        let (sizes, lines) = sample(80, 60, 11);
        let first = layout(&sizes, &lines, Some(3));
        for _ in 0..5 {
            assert_eq!(layout(&sizes, &lines, Some(3)), first);
        }
    }

    #[test]
    fn direction_decides_the_side() {
        let sizes = [Size { w: 100.0, h: 40.0 }; 3];
        let line = |from, to| Line {
            from,
            to,
            from_y: 20.0,
            to_y: 20.0,
            guessed: false,
        };
        // 1 -> 0 -> 2
        let l = layout(&sizes, &[line(1, 0), line(0, 2)], Some(0));
        assert!(l.boxes[1].x < l.boxes[0].x && l.boxes[0].x < l.boxes[2].x);
        assert!(l.routes[0].end().1, "arrives from the left");
    }

    #[test]
    fn nothing_is_an_empty_layout() {
        let l = layout(&[], &[], None);
        assert_eq!((l.w, l.h), (0.0, 0.0));
    }
}

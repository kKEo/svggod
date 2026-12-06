//! Mermaid as a source. A flowchart, a sequence diagram or a state diagram written in
//! Mermaid is translated to the native spec, which is then checked and drawn like any
//! other. What Mermaid can say and the spec cannot (colours, frames, activations) is
//! left out, and every such thing is listed, so nothing is dropped silently.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value, json};

use crate::envelope::AppError;

/// The most nodes, groups or edges one source may give. `A & B --> C & D` multiplies,
/// so a short text can ask for a great many edges.
const MAX_ITEMS: usize = 5000;

/// Mermaid diagram types that are recognised but not translated.
const OTHERS: &[&str] = &[
    "classDiagram", "classDiagram-v2", "erDiagram", "gantt", "pie", "journey", "gitGraph", "mindmap", "timeline", "quadrantChart", "requirementDiagram", "C4Context", "C4Container", "C4Component", "C4Dynamic", "C4Deployment", "sankey-beta", "xychart-beta", "block-beta",
    "packet-beta", "kanban", "architecture-beta", "zenuml",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Flavor {
    Flow,
    Sequence,
    State,
}

/// Something in the source that the drawing does not show.
#[derive(Clone, Debug)]
pub struct Loss {
    /// The first line it is on, from 1.
    pub line: usize,
    pub what: String,
}

pub struct Translation {
    /// The native spec, as `spec::parse` reads it.
    pub doc: Value,
    pub left_out: Vec<Loss>,
}

struct Head {
    flavor: Result<Flavor, String>,
    /// What follows the keyword on its line, such as `LR`.
    rest: String,
    /// Index of the first line after the header.
    body: usize,
    title: Option<String>,
}

/// The header of a Mermaid source: the first line that is not blank, a comment or
/// front matter, when it opens with a Mermaid diagram keyword.
fn head(text: &str) -> Option<Head> {
    let mut title = None;
    let mut front = false;
    let mut lines = text.lines().enumerate();
    while let Some((i, line)) = lines.next() {
        let t = line.trim();
        if t.is_empty() || t.starts_with("%%") {
            continue;
        }
        if t == "---" && !front {
            // Front matter; a native YAML spec may open with the same marker, and then
            // no second marker follows.
            front = true;
            let mut closed = false;
            for (_, l) in lines.by_ref() {
                let l = l.trim();
                if l == "---" {
                    closed = true;
                    break;
                }
                if let Some(v) = l.strip_prefix("title:") {
                    title = Some(clean(v));
                }
            }
            if !closed {
                return None;
            }
            continue;
        }
        let word = t.split_whitespace().next()?;
        let word = word.trim_end_matches(';');
        let flavor = match word {
            "flowchart" | "graph" | "flowchart-elk" => Ok(Flavor::Flow),
            "sequenceDiagram" => Ok(Flavor::Sequence),
            "stateDiagram" | "stateDiagram-v2" => Ok(Flavor::State),
            w if OTHERS.contains(&w) => Err(w.to_string()),
            _ => return None,
        };
        return Some(Head { flavor, rest: t[word.len()..].trim().trim_matches(';').trim().to_string(), body: i + 1, title });
    }
    None
}

/// Whether the text is Mermaid, by its header line.
pub fn is_mermaid(text: &str) -> bool {
    head(text).is_some()
}

fn named_mermaid(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".mmd") || lower.ends_with(".mermaid")
}

/// Whether a source is to be read as Mermaid: by its header, or by its file name.
pub fn is_source(text: &str, name: &str) -> bool {
    is_mermaid(text) || named_mermaid(name)
}

fn bad(name: &str, line: usize, message: String) -> AppError {
    AppError::input("invalid-mermaid", format!("{name} line {line}: {message}")).path(name)
}

/// Text as a label: quotes and Markdown ticks off, line breaks and runs of space to one space.
fn clean(text: &str) -> String {
    let mut t = text.trim();
    for q in ["\"", "`", "\""] {
        if t.len() >= 2 * q.len() && t.starts_with(q) && t.ends_with(q) {
            t = t[q.len()..t.len() - q.len()].trim();
        }
    }
    let mut s = t.to_string();
    for br in ["<br/>", "<br />", "<br>", "<BR/>", "<BR>", "\\n"] {
        s = s.replace(br, " ");
    }
    let s: String = s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

struct N {
    raw: String,
    /// What the id is made from; the raw id, except for the start and end markers.
    base: String,
    label: Option<String>,
    kind: Option<&'static str>,
    parent: Option<usize>,
    line: usize,
}

struct G {
    raw: String,
    label: Option<String>,
    parent: Option<usize>,
}

struct E {
    from: String,
    to: String,
    label: Option<String>,
    style: &'static str,
    arrow: &'static str,
    line: usize,
}

/// A frame round messages, by their place among the edges.
struct F {
    kind: &'static str,
    label: Option<String>,
    first: Option<usize>,
    last: usize,
    /// Each later section: its label, and the message it starts at once one has come.
    sections: Vec<(Option<String>, Option<usize>)>,
    line: usize,
}

struct Build<'a> {
    name: &'a str,
    losses: Vec<Loss>,
    seen: BTreeSet<String>,
    nodes: Vec<N>,
    node_at: BTreeMap<String, usize>,
    groups: Vec<G>,
    group_at: BTreeMap<String, usize>,
    edges: Vec<E>,
    frames: Vec<F>,
    /// Target (a raw id), text, side, line.
    notes: Vec<(String, String, &'static str, usize)>,
    title: Option<String>,
    description: Option<String>,
    down: bool,
}

impl<'a> Build<'a> {
    fn new(name: &'a str) -> Self {
        Build { name, losses: Vec::new(), seen: BTreeSet::new(), nodes: Vec::new(), node_at: BTreeMap::new(), groups: Vec::new(), group_at: BTreeMap::new(), edges: Vec::new(), frames: Vec::new(), notes: Vec::new(), title: None, description: None, down: false }
    }

    /// Note a kind of thing left out, once, at the first line that has it.
    fn lose(&mut self, line: usize, what: &str) {
        if self.seen.insert(what.to_string()) {
            self.losses.push(Loss { line, what: what.to_string() });
        }
    }

    fn full(&self, line: usize) -> AppError {
        AppError::input("diagram-too-large", format!("{} line {line}: the diagram has more than {MAX_ITEMS} nodes, groups or edges.", self.name)).path(self.name)
    }

    /// Mention a node: it is made when new, and takes a label or kind given now.
    fn node(&mut self, raw: &str, label: Option<String>, kind: Option<&'static str>, parent: Option<usize>, line: usize) -> Result<(), AppError> {
        let i = match self.node_at.get(raw) {
            Some(i) => *i,
            None => {
                if self.nodes.len() >= MAX_ITEMS {
                    return Err(self.full(line));
                }
                self.nodes.push(N { raw: raw.to_string(), base: raw.to_string(), label: None, kind: None, parent, line });
                self.node_at.insert(raw.to_string(), self.nodes.len() - 1);
                self.nodes.len() - 1
            }
        };
        // A node belongs to the first subgraph that mentions it, wherever it was first seen.
        if self.nodes[i].parent.is_none() {
            self.nodes[i].parent = parent;
        }
        if let Some(l) = label.filter(|l| !l.is_empty()) {
            self.nodes[i].label = Some(l);
        }
        if kind.is_some() {
            self.nodes[i].kind = kind;
        }
        Ok(())
    }

    fn group(&mut self, raw: &str, label: Option<String>, parent: Option<usize>, line: usize) -> Result<usize, AppError> {
        if let Some(i) = self.group_at.get(raw) {
            return Ok(*i);
        }
        if self.groups.len() >= MAX_ITEMS {
            return Err(self.full(line));
        }
        self.groups.push(G { raw: raw.to_string(), label: label.filter(|l| !l.is_empty()), parent });
        self.group_at.insert(raw.to_string(), self.groups.len() - 1);
        Ok(self.groups.len() - 1)
    }

    fn edge(&mut self, from: &str, to: &str, label: Option<String>, style: &'static str, arrow: &'static str, line: usize) -> Result<(), AppError> {
        if self.edges.len() >= MAX_ITEMS {
            return Err(self.full(line));
        }
        self.edges.push(E { from: from.to_string(), to: to.to_string(), label: label.filter(|l| !l.is_empty()), style, arrow, line });
        Ok(())
    }

    /// The statements every diagram type shares. True when the line was one of them.
    fn common(&mut self, t: &str) -> bool {
        if let Some(v) = t.strip_prefix("accTitle") {
            self.title = Some(clean(v.trim_start().trim_start_matches(':')));
            return true;
        }
        if let Some(v) = t.strip_prefix("accDescr") {
            let v = clean(v.trim_start().trim_start_matches(':').trim_matches(['{', '}']));
            if !v.is_empty() {
                self.description = Some(v);
            }
            return true;
        }
        false
    }

    /// Cut text to the length the spec allows, and say so.
    fn clip(&mut self, text: &str, max: usize, line: usize, what: &str) -> String {
        if text.chars().count() <= max {
            return text.to_string();
        }
        self.lose(line, &format!("{what} longer than {max} characters are cut short"));
        let mut s: String = text.chars().take(max - 1).collect();
        s.push('…');
        s
    }

    /// The native spec for what was read.
    fn finish(mut self, diagram: &str, fallback: &str) -> Translation {
        // An edge may name a subgraph; the node made for that name stands for the group.
        let mut gone = vec![false; self.nodes.len()];
        for (i, n) in self.nodes.iter().enumerate() {
            if let Some(g) = self.group_at.get(&n.raw) {
                gone[i] = true;
                if self.groups[*g].label.is_none() {
                    self.groups[*g].label = n.label.clone();
                }
            }
        }
        // A group needs members. One with none is drawn as a box. Children come after
        // their parents, so going backwards settles the inner groups first.
        let mut count = vec![0usize; self.groups.len()];
        for (i, n) in self.nodes.iter().enumerate() {
            if let (false, Some(p)) = (gone[i], n.parent) {
                count[p] += 1;
            }
        }
        let mut alive = vec![true; self.groups.len()];
        for g in (0..self.groups.len()).rev() {
            if count[g] == 0 {
                alive[g] = false;
                let grp = &self.groups[g];
                self.nodes.push(N { raw: grp.raw.clone(), base: grp.raw.clone(), label: grp.label.clone(), kind: None, parent: grp.parent, line: 0 });
                gone.push(false);
            }
            if let Some(p) = self.groups[g].parent {
                count[p] += 1;
            }
        }

        // Ids: lowercase letters, digits and hyphens. Two names that come to the same id
        // are told apart by a number.
        let mut ids: BTreeMap<String, String> = BTreeMap::new();
        let mut taken: BTreeMap<String, usize> = BTreeMap::new();
        let claim = |base: String, taken: &mut BTreeMap<String, usize>| -> String {
            let mut id = base.clone();
            loop {
                let n = taken.entry(id.clone()).or_insert(0);
                *n += 1;
                if *n == 1 {
                    return id;
                }
                let next = *n;
                id = format!("{base}-{next}");
                // The counter of the base moves on, so each try is a new name.
                if id.len() > 63 {
                    id = format!("n-{}", taken.len());
                }
            }
        };
        for (i, n) in self.nodes.iter().enumerate() {
            if !gone[i] {
                ids.insert(n.raw.clone(), claim(slug(&n.base), &mut taken));
            }
        }
        for (g, grp) in self.groups.iter().enumerate() {
            if alive[g] {
                ids.insert(grp.raw.clone(), claim(slug(&grp.raw), &mut taken));
            }
        }

        let mut root = Map::new();
        root.insert("version".into(), json!(1));
        root.insert("diagram".into(), json!(diagram));
        let title = self.title.clone().filter(|t| !t.is_empty()).unwrap_or_else(|| fallback.to_string());
        root.insert("title".into(), json!(self.clip(&title, 120, 1, "titles")));
        if let Some(d) = self.description.clone().filter(|d| !d.is_empty()) {
            root.insert("description".into(), json!(self.clip(&d, 500, 1, "descriptions")));
        }
        if self.down && diagram != "sequence" {
            root.insert("direction".into(), json!("down"));
        }

        let mut nodes = Vec::new();
        for i in 0..self.nodes.len() {
            if gone[i] {
                continue;
            }
            let (raw, label, kind, line) = (self.nodes[i].raw.clone(), self.nodes[i].label.clone(), self.nodes[i].kind, self.nodes[i].line);
            let mut m = Map::new();
            m.insert("id".into(), json!(ids[&raw]));
            if !matches!(kind, Some("start" | "end")) {
                let label = label.unwrap_or_else(|| clean(&self.nodes[i].base));
                let label = if label.is_empty() { ids[&raw].clone() } else { label };
                m.insert("label".into(), json!(self.clip(&label, 80, line, "node labels")));
            }
            if let Some(k) = kind {
                m.insert("kind".into(), json!(k));
            }
            nodes.push(Value::Object(m));
        }
        root.insert("nodes".into(), Value::Array(nodes));

        let mut groups = Vec::new();
        for g in 0..self.groups.len() {
            if !alive[g] {
                continue;
            }
            let mut members: Vec<Value> = self.nodes.iter().enumerate().filter(|(i, n)| !gone[*i] && n.parent == Some(g)).map(|(_, n)| json!(ids[&n.raw])).collect();
            members.extend(self.groups.iter().enumerate().filter(|(c, grp)| alive[*c] && grp.parent == Some(g)).map(|(_, grp)| json!(ids[&grp.raw])));
            let mut m = Map::new();
            m.insert("id".into(), json!(ids[&self.groups[g].raw]));
            if let Some(l) = self.groups[g].label.clone() {
                m.insert("label".into(), json!(self.clip(&l, 60, 1, "group labels")));
            }
            m.insert("members".into(), Value::Array(members));
            groups.push(Value::Object(m));
        }
        if !groups.is_empty() {
            root.insert("groups".into(), Value::Array(groups));
        }

        // An edge is named after its ends; a second one between the same two takes a number.
        let mut edges = Vec::new();
        let mut edge_ids: Vec<String> = Vec::new();
        for i in 0..self.edges.len() {
            let (from, to) = (ids[&self.edges[i].from].clone(), ids[&self.edges[i].to].clone());
            let (style, arrow, line) = (self.edges[i].style, self.edges[i].arrow, self.edges[i].line);
            let label = self.edges[i].label.clone().map(|l| self.clip(&l, 40, line, "edge labels"));
            let plain = format!("{from}--{to}");
            let id = claim(plain.clone(), &mut taken);
            edge_ids.push(id.clone());
            let short = match (style, arrow) {
                ("sync", "end") => Some("->"),
                ("async", "end") => Some("-->"),
                ("sync", "both") => Some("<->"),
                ("async", "both") => Some("<-->"),
                ("sync", "none") => Some("--"),
                _ => None,
            };
            match short {
                Some(a) if id == plain => edges.push(json!(match &label {
                    Some(l) => format!("{from} {a} {to}: {l}"),
                    None => format!("{from} {a} {to}"),
                })),
                _ => {
                    let mut m = Map::new();
                    if id != plain {
                        m.insert("id".into(), json!(id));
                    }
                    m.insert("from".into(), json!(from));
                    m.insert("to".into(), json!(to));
                    if let Some(l) = label {
                        m.insert("label".into(), json!(l));
                    }
                    if style != "sync" {
                        m.insert("style".into(), json!(style));
                    }
                    if arrow != "end" {
                        m.insert("arrow".into(), json!(arrow));
                    }
                    edges.push(Value::Object(m));
                }
            }
        }
        if !edges.is_empty() {
            root.insert("edges".into(), Value::Array(edges));
        }

        let mut frames = Vec::new();
        for f in std::mem::take(&mut self.frames) {
            let Some(first) = f.first else {
                self.lose(f.line, "frames with no messages in them");
                continue;
            };
            let mut m = Map::new();
            if f.kind != "plain" {
                m.insert("kind".into(), json!(f.kind));
            }
            if let Some(l) = f.label.filter(|l| !l.is_empty()) {
                m.insert("label".into(), json!(self.clip(&l, 60, f.line, "frame labels")));
            }
            m.insert("first".into(), json!(edge_ids[first]));
            m.insert("last".into(), json!(edge_ids[f.last]));
            let mut sections = Vec::new();
            let mut after = first;
            for (label, at) in f.sections {
                // A branch with no messages has nothing to stand over.
                let Some(at) = at.filter(|at| *at > after) else {
                    self.lose(f.line, "branches of a frame with no messages in them");
                    continue;
                };
                after = at;
                let mut s = Map::new();
                s.insert("first".into(), json!(edge_ids[at]));
                if let Some(l) = label.filter(|l| !l.is_empty()) {
                    s.insert("label".into(), json!(self.clip(&l, 60, f.line, "frame labels")));
                }
                sections.push(Value::Object(s));
            }
            if !sections.is_empty() {
                m.insert("sections".into(), Value::Array(sections));
            }
            frames.push(Value::Object(m));
        }
        if !frames.is_empty() {
            root.insert("frames".into(), Value::Array(frames));
        }

        let mut notes = Vec::new();
        for (target, text, side, line) in std::mem::take(&mut self.notes) {
            let Some(id) = ids.get(&target) else { continue };
            let mut m = Map::new();
            m.insert("attach".into(), json!(id));
            m.insert("text".into(), json!(self.clip(&text, 120, line, "notes")));
            if side != "right" {
                m.insert("side".into(), json!(side));
            }
            notes.push(Value::Object(m));
        }
        if !notes.is_empty() {
            root.insert("notes".into(), Value::Array(notes));
        }
        self.losses.sort_by_key(|l| l.line);
        Translation { doc: Value::Object(root), left_out: self.losses }
    }
}

/// A native id from any name: lowercase, with everything else a hyphen.
fn slug(raw: &str) -> String {
    let mut s = String::new();
    for c in raw.chars().flat_map(|c| c.to_lowercase()) {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            s.push(c);
        } else if !s.ends_with('-') {
            s.push('-');
        }
        if s.len() >= 40 {
            break;
        }
    }
    let s = s.trim_matches('-');
    match s.chars().next() {
        Some(c) if c.is_ascii_lowercase() => s.to_string(),
        Some(_) => format!("n-{s}"),
        None => "n".to_string(),
    }
}

/// A title from the file name, for a source that does not give one.
fn title_from(name: &str, flavor: Flavor) -> String {
    let stem = std::path::Path::new(name).file_stem().and_then(|s| s.to_str()).unwrap_or("");
    let words = stem.replace(['-', '_'], " ");
    let words = words.trim();
    if named_mermaid(name) && words.chars().any(|c| c.is_alphanumeric()) {
        let mut cs = words.chars();
        let first = cs.next().unwrap();
        return first.to_uppercase().chain(cs).collect();
    }
    match flavor {
        Flavor::Flow => "Flowchart",
        Flavor::Sequence => "Sequence diagram",
        Flavor::State => "State diagram",
    }
    .to_string()
}

/// Translate Mermaid text to the native spec.
pub fn translate(text: &str, name: &str) -> Result<Translation, AppError> {
    let supported = "This build reads Mermaid flowcharts (flowchart, graph), sequenceDiagram and stateDiagram.";
    let Some(h) = head(text) else {
        return Err(AppError::input("invalid-mermaid", format!("{name} does not open with a Mermaid diagram type.")).path(name).suggest(Some(supported.into())));
    };
    let flavor = match h.flavor {
        Ok(f) => f,
        Err(word) => return Err(AppError::input("unsupported-mermaid", format!("{name} is a Mermaid '{word}' diagram, which is not translated.")).path(name).suggest(Some(supported.into()))),
    };
    let mut b = Build::new(name);
    b.title = h.title.clone();
    let lines: Vec<(usize, &str)> = text.lines().enumerate().skip(h.body).map(|(i, l)| (i + 1, l.trim())).filter(|(_, l)| !l.is_empty() && !l.starts_with("%%")).collect();
    let diagram = match flavor {
        Flavor::Flow => {
            flow(&mut b, &h.rest, h.body, &lines)?;
            "flow"
        }
        Flavor::Sequence => {
            sequence(&mut b, &lines)?;
            "sequence"
        }
        Flavor::State => {
            state(&mut b, &lines)?;
            "state"
        }
    };
    if b.nodes.is_empty() && b.groups.is_empty() {
        return Err(AppError::input("invalid-mermaid", format!("{name} has no nodes.")).path(name));
    }
    Ok(b.finish(diagram, &title_from(name, flavor)))
}

// ---- flowcharts

struct Scan {
    c: Vec<char>,
    i: usize,
}

impl Scan {
    fn peek(&self) -> Option<char> {
        self.c.get(self.i).copied()
    }
    fn ahead(&self, n: usize) -> Option<char> {
        self.c.get(self.i + n).copied()
    }
    fn at(&self, s: &str) -> bool {
        s.chars().enumerate().all(|(k, ch)| self.ahead(k) == Some(ch))
    }
    fn ws(&mut self) {
        while self.peek().is_some_and(char::is_whitespace) {
            self.i += 1;
        }
    }
    fn done(&self) -> bool {
        self.i >= self.c.len()
    }
    /// Where `s` next starts, at or after the cursor.
    fn find(&self, s: &str) -> Option<usize> {
        let pat: Vec<char> = s.chars().collect();
        (self.i..self.c.len().saturating_sub(pat.len() - 1)).find(|k| self.c[*k..*k + pat.len()] == pat[..])
    }
    fn take(&mut self, to: usize) -> String {
        let s: String = self.c[self.i..to].iter().collect();
        self.i = to;
        s
    }
}

/// Node shapes: what opens one, what may close it, and the kind it stands for.
const SHAPES: &[(&str, &[&str], Option<&str>)] = &[
    ("(((", &[")))"], None),
    ("([", &["])"], None),
    ("[[", &["]]"], None),
    ("[(", &[")]"], Some("datastore")),
    ("((", &["))"], None),
    ("{{", &["}}"], None),
    ("[/", &["/]", "\\]"], None),
    ("[\\", &["\\]", "/]"], None),
    (">", &["]"], None),
    ("[", &["]"], None),
    ("(", &[")"], None),
    ("{", &["}"], Some("decision")),
];

fn direction(b: &mut Build, word: &str, line: usize) {
    match word {
        "LR" => b.down = false,
        "TB" | "TD" => b.down = true,
        "RL" => {
            b.down = false;
            b.lose(line, "right-to-left and bottom-to-top directions are drawn left to right and top down");
        }
        "BT" => {
            b.down = true;
            b.lose(line, "right-to-left and bottom-to-top directions are drawn left to right and top down");
        }
        _ => {}
    }
}

/// Split a line at semicolons that are not inside quotes.
fn statements(line: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let (mut start, mut quoted) = (0, false);
    for (i, c) in line.char_indices() {
        match c {
            '"' => quoted = !quoted,
            ';' if !quoted => {
                out.push(&line[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(&line[start..]);
    out
}

fn flow(b: &mut Build, rest: &str, header: usize, lines: &[(usize, &str)]) -> Result<(), AppError> {
    b.down = true;
    direction(b, rest, header);
    let mut open: Vec<usize> = Vec::new();
    let mut unnamed = 0;
    for (line, text) in lines {
        for stmt in statements(text) {
            let t = stmt.trim();
            if t.is_empty() || b.common(t) {
                continue;
            }
            let word = t.split_whitespace().next().unwrap_or("");
            match word {
                "subgraph" => {
                    let rest = t["subgraph".len()..].trim();
                    let (raw, label) = if rest.is_empty() {
                        unnamed += 1;
                        (format!("subgraph-{unnamed}"), None)
                    } else if let (true, Some(at)) = (rest.ends_with(']'), rest.find('[')) {
                        let label = clean(&rest[at + 1..rest.len() - 1]);
                        let id = rest[..at].trim();
                        (if id.is_empty() { label.clone() } else { id.to_string() }, Some(label))
                    } else {
                        (clean(rest), Some(clean(rest)))
                    };
                    let g = b.group(&raw, label, open.last().copied(), *line)?;
                    open.push(g);
                }
                "end" if t == "end" => {
                    open.pop();
                }
                "direction" => match open.is_empty() {
                    true => direction(b, t["direction".len()..].trim(), *line),
                    false => b.lose(*line, "a direction of its own inside a subgraph"),
                },
                "style" | "classDef" | "class" | "linkStyle" => b.lose(*line, "colours and styles (style, classDef, class, linkStyle); the theme decides them"),
                "click" => b.lose(*line, "click actions"),
                _ => chain(b, t, open.last().copied(), *line)?,
            }
        }
    }
    Ok(())
}

/// One statement of nodes and links: `A --> B & C -- text --> D`.
fn chain(b: &mut Build, text: &str, parent: Option<usize>, line: usize) -> Result<(), AppError> {
    let mut s = Scan { c: text.chars().collect(), i: 0 };
    let mut left = node_list(b, &mut s, parent, line, text)?;
    loop {
        s.ws();
        if s.done() {
            return Ok(());
        }
        let l = link(b, &mut s, line, text)?;
        s.ws();
        let right = node_list(b, &mut s, parent, line, text)?;
        if l.drawn {
            for f in &left {
                for t in &right {
                    b.edge(f, t, l.label.clone(), l.style, l.arrow, line)?;
                }
            }
        }
        left = right;
    }
}

fn node_list(b: &mut Build, s: &mut Scan, parent: Option<usize>, line: usize, text: &str) -> Result<Vec<String>, AppError> {
    let mut out = vec![flow_node(b, s, parent, line, text)?];
    loop {
        s.ws();
        if s.peek() != Some('&') {
            return Ok(out);
        }
        s.i += 1;
        s.ws();
        out.push(flow_node(b, s, parent, line, text)?);
    }
}

fn flow_node(b: &mut Build, s: &mut Scan, parent: Option<usize>, line: usize, text: &str) -> Result<String, AppError> {
    let start = s.i;
    while let Some(c) = s.peek() {
        let inner = (c == '-' || c == '.') && s.i > start && s.ahead(1).is_some_and(|n| n.is_alphanumeric() || n == '_');
        if !(c.is_alphanumeric() || c == '_' || inner) {
            break;
        }
        s.i += 1;
    }
    if s.i == start {
        return Err(bad(b.name, line, format!("a node id is expected at column {} of '{text}'.", start + 1)));
    }
    let raw: String = s.c[start..s.i].iter().collect();
    let (mut label, mut kind) = (None, None);
    if s.at("@{") {
        let Some(end) = s.find("}") else { return Err(bad(b.name, line, format!("the shape of '{raw}' is not closed in '{text}'."))) };
        let inside = s.take(end);
        s.i += 1;
        label = inside.split_once("label:").map(|(_, v)| clean(v.split(',').next().unwrap_or("")));
        b.lose(line, "shapes given as @{ shape: ... } are drawn as boxes");
    } else if let Some((open, closers, k)) = SHAPES.iter().find(|(open, _, _)| s.at(open)) {
        s.i += open.chars().count();
        s.ws();
        let unclosed = || bad(b.name, line, format!("the shape of '{raw}' is not closed in '{text}'."));
        if s.peek() == Some('"') {
            s.i += 1;
            let end = s.find("\"").ok_or_else(unclosed)?;
            label = Some(clean(&s.take(end)));
            s.i += 1;
            s.ws();
            let close = closers.iter().find(|c| s.at(c)).ok_or_else(unclosed)?;
            s.i += close.chars().count();
        } else {
            let (end, close) = closers.iter().filter_map(|c| s.find(c).map(|at| (at, c))).min_by_key(|(at, _)| *at).ok_or_else(unclosed)?;
            label = Some(clean(&s.take(end)));
            s.i += close.chars().count();
        }
        kind = *k;
    }
    if s.at(":::") {
        s.i += 3;
        while s.peek().is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '-') {
            s.i += 1;
        }
        b.lose(line, "colours and styles (style, classDef, class, linkStyle); the theme decides them");
    }
    b.node(&raw, label, kind, parent, line)?;
    Ok(raw)
}

struct Link {
    label: Option<String>,
    style: &'static str,
    arrow: &'static str,
    drawn: bool,
}

/// The line of a link at the cursor, such as `--`, `-.-` or `==`, and whether a head ends it.
fn stroke(s: &mut Scan) -> (String, bool, bool) {
    let start = s.i;
    while s.peek().is_some_and(|c| "-=.~".contains(c)) {
        s.i += 1;
    }
    let body: String = s.c[start..s.i].iter().collect();
    match s.peek() {
        Some('>') if !body.is_empty() => {
            s.i += 1;
            (body, true, false)
        }
        // A circle or a cross ends a link only when the next node does not run on from it.
        Some('o' | 'x') if !body.is_empty() && s.ahead(1).is_none_or(|n| n.is_whitespace() || n == '|') => {
            s.i += 1;
            (body, true, true)
        }
        _ => (body, false, false),
    }
}

fn link(b: &mut Build, s: &mut Scan, line: usize, text: &str) -> Result<Link, AppError> {
    let wrong = |b: &Build, at: usize| bad(b.name, line, format!("an arrow such as --> is expected at column {} of '{text}'.", at + 1));
    let start = s.i;
    let lead = s.peek() == Some('<');
    if lead {
        s.i += 1;
    }
    let (mut body, mut head, mut odd) = stroke(s);
    let mut label = None;
    let whole = |body: &str, head: bool| head || body.contains('~') || (body.chars().count() >= 3 && body.ends_with(['-', '=']));
    if !whole(&body, head) {
        // `A -- text --> B`: the words sit between the two halves of the arrow.
        let closer = match body.as_str() {
            "--" => "--",
            "-." => ".-",
            "==" => "==",
            _ => return Err(wrong(b, start)),
        };
        let end = s.find(closer).ok_or_else(|| wrong(b, start))?;
        label = Some(clean(&s.take(end)));
        let second = stroke(s);
        body.push_str(&second.0);
        (head, odd) = (second.1, second.2);
    }
    s.ws();
    if s.peek() == Some('|') {
        s.i += 1;
        let end = s.find("|").ok_or_else(|| bad(b.name, line, format!("the link text after '|' is not closed in '{text}'.")))?;
        label = Some(clean(&s.take(end)));
        s.i += 1;
    }
    if body.contains('=') {
        b.lose(line, "thick links are drawn as normal lines");
    }
    if odd {
        b.lose(line, "circle and cross link ends are drawn as arrowheads");
    }
    if body.contains('~') {
        b.lose(line, "invisible links (~~~), which only steer Mermaid's layout");
    }
    let arrow = match (lead, head) {
        (true, true) => "both",
        (false, false) => "none",
        _ => "end",
    };
    Ok(Link { label, style: if body.contains('.') { "async" } else { "sync" }, arrow, drawn: !body.contains('~') })
}

// ---- sequence diagrams

const MESSAGE_ARROWS: &[&str] = &["<<-->>", "<<->>", "-->>", "->>", "--x", "-x", "--)", "-)", "-->", "->"];

/// The target and the text of `note <where> <target>: text`.
fn note_parts(rest: &str) -> Option<(&'static str, &str, &str)> {
    let lower = rest.to_ascii_lowercase();
    let (side, skip) = [("right of", "right"), ("left of", "left"), ("over", "top")].iter().find(|(p, _)| lower.starts_with(p)).map(|(p, s)| (*s, p.len()))?;
    let (target, text) = rest[skip..].split_once(':').unwrap_or((&rest[skip..], ""));
    Some((side, target.split(',').next().unwrap_or("").trim(), text))
}

/// What an `end` closes.
enum Open {
    /// A frame round messages, by its place in `Build::frames`.
    Frame(usize),
    /// A box round participants: its title, and the group made for it once it has a member.
    Box(Option<String>, Option<usize>),
    /// A frame past the limits of the spec; its messages are kept.
    Skipped,
}

/// The title of `box <colour> <title>`: the colour, which the spec has no place for, is taken off.
fn box_title(rest: &str) -> (Option<String>, bool) {
    const COLOURS: &[&str] = &["transparent", "aqua", "black", "blue", "brown", "cyan", "gold", "gray", "green", "grey", "lime", "magenta", "navy", "orange", "pink", "purple", "red", "silver", "teal", "violet", "white", "yellow"];
    let rest = rest.trim();
    let lower = rest.to_ascii_lowercase();
    let cut = if lower.starts_with("rgb") {
        rest.find(')').map(|i| i + 1)
    } else {
        let word = lower.split_whitespace().next().unwrap_or("");
        (word.starts_with('#') || COLOURS.contains(&word) || COLOURS.iter().any(|c| word.strip_prefix("light").or(word.strip_prefix("dark")) == Some(c))).then_some(word.len())
    };
    let title = clean(&rest[cut.unwrap_or(0)..]);
    ((!title.is_empty()).then_some(title), cut.is_some_and(|c| c > 0 && !lower.starts_with("transparent")))
}

fn sequence(b: &mut Build, lines: &[(usize, &str)]) -> Result<(), AppError> {
    let mut open: Vec<Open> = Vec::new();
    for (line, t) in lines {
        if b.common(t) {
            continue;
        }
        let word = t.split_whitespace().next().unwrap_or("");
        let rest = t[word.len()..].trim();
        let declare = |b: &mut Build, open: &mut Vec<Open>, kind: Option<&'static str>, rest: &str| -> Result<(), AppError> {
            let (raw, label) = match rest.split_once(" as ") {
                Some((id, l)) => (id.trim(), Some(clean(l))),
                None => (rest, None),
            };
            if raw.is_empty() {
                return Err(bad(b.name, *line, format!("a participant needs a name in '{t}'.")));
            }
            // A participant declared in a box belongs to the box's group, made on first use.
            let mut parent = None;
            if let Some(Open::Box(title, group)) = open.iter_mut().rev().find(|o| matches!(o, Open::Box(..))) {
                if group.is_none() {
                    let name = format!("box {}", b.groups.len() + 1);
                    *group = Some(b.group(&name, title.clone(), None, *line)?);
                }
                parent = *group;
            }
            b.node(raw, label, kind, parent, *line)
        };
        match word {
            "participant" => declare(b, &mut open, None, rest)?,
            "actor" => declare(b, &mut open, Some("actor"), rest)?,
            "create" => match rest.split_once(char::is_whitespace) {
                Some(("participant", r)) => declare(b, &mut open, None, r.trim())?,
                Some(("actor", r)) => declare(b, &mut open, Some("actor"), r.trim())?,
                _ => return Err(bad(b.name, *line, format!("'{t}' is not understood."))),
            },
            "title" | "title:" => b.title = Some(clean(rest.trim_start_matches(':'))),
            w if w.eq_ignore_ascii_case("note") => {
                let Some((side, target, text)) = note_parts(rest) else { return Err(bad(b.name, *line, format!("a note is 'Note right of X: text', 'Note left of X: text' or 'Note over X: text', not '{t}'."))) };
                let text = clean(text);
                if target.is_empty() || text.is_empty() {
                    return Err(bad(b.name, *line, format!("a note needs a participant and a text in '{t}'.")));
                }
                b.node(target, None, None, None, *line)?;
                b.notes.push((target.to_string(), text, side, *line));
                b.lose(*line, "the place of a note among the messages: it is drawn beside its participant");
            }
            "box" => {
                let (title, coloured) = box_title(rest);
                if coloured {
                    b.lose(*line, "the colours of boxes and rect frames");
                }
                open.push(Open::Box(title, None));
            }
            "loop" | "alt" | "opt" | "par" | "critical" | "break" | "rect" => {
                let depth = open.iter().filter(|o| matches!(o, Open::Frame(_))).count();
                if depth >= crate::spec::MAX_FRAME_DEPTH || b.frames.len() >= crate::spec::MAX_FRAMES {
                    b.lose(*line, &format!("frames past the limits of a spec ({} frames, {} deep); the messages inside are kept", crate::spec::MAX_FRAMES, crate::spec::MAX_FRAME_DEPTH));
                    open.push(Open::Skipped);
                } else {
                    let (kind, label) = if word == "rect" {
                        b.lose(*line, "the colours of boxes and rect frames");
                        ("plain", None)
                    } else {
                        (word, Some(clean(rest)).filter(|l| !l.is_empty()))
                    };
                    let kind = ["loop", "alt", "opt", "par", "critical", "break", "plain"].into_iter().find(|k| *k == kind).unwrap_or("plain");
                    b.frames.push(F { kind, label, first: None, last: 0, sections: Vec::new(), line: *line });
                    open.push(Open::Frame(b.frames.len() - 1));
                }
            }
            "else" | "and" | "option" => match open.last() {
                Some(Open::Frame(f)) if matches!(b.frames[*f].kind, "alt" | "par" | "critical") => {
                    let f = *f;
                    b.frames[f].sections.push((Some(clean(rest)).filter(|l| !l.is_empty()), None));
                }
                Some(Open::Skipped) => {}
                _ => return Err(bad(b.name, *line, format!("'{word}' has no frame to split: it belongs inside 'alt', 'par' or 'critical'."))),
            },
            "end" => {
                open.pop();
            }
            "activate" | "deactivate" => b.lose(*line, "activation bars"),
            "autonumber" => b.lose(*line, "message numbers (autonumber)"),
            "destroy" => b.lose(*line, "the end of a participant (destroy)"),
            "link" | "links" => b.lose(*line, "participant links"),
            _ => {
                let (head, text) = t.split_once(':').unwrap_or((t, ""));
                let found = head.char_indices().skip(1).find_map(|(i, _)| MESSAGE_ARROWS.iter().find(|a| head[i..].starts_with(**a)).map(|a| (i, *a)));
                let Some((at, arrow)) = found else { return Err(bad(b.name, *line, format!("'{t}' is not understood; a message is 'A->>B: text'."))) };
                let from = head[..at].trim();
                let mut to = head[at + arrow.len()..].trim();
                if let Some(r) = to.strip_prefix(['+', '-']) {
                    to = r.trim();
                    b.lose(*line, "activation bars");
                }
                if from.is_empty() || to.is_empty() {
                    return Err(bad(b.name, *line, format!("a message needs a sender and a receiver in '{t}'.")));
                }
                if arrow.ends_with('x') {
                    b.lose(*line, "circle and cross link ends are drawn as arrowheads");
                }
                let dashed = arrow.contains("--") || arrow.ends_with(')');
                let ends = match arrow {
                    "<<-->>" | "<<->>" => "both",
                    "-->" | "->" => "none",
                    _ => "end",
                };
                b.node(from, None, None, None, *line)?;
                b.node(to, None, None, None, *line)?;
                let at = b.edges.len();
                b.edge(from, to, Some(clean(text)), if dashed { "async" } else { "sync" }, ends, *line)?;
                for o in &open {
                    if let Open::Frame(f) = o {
                        let frame = &mut b.frames[*f];
                        frame.first.get_or_insert(at);
                        frame.last = at;
                        if let Some(section) = frame.sections.last_mut() {
                            section.1.get_or_insert(at);
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

// ---- state diagrams

/// The start or end marker of a scope, made on first use.
fn marker(b: &mut Build, end: bool, scope: Option<usize>, line: usize) -> Result<String, AppError> {
    let word = if end { "end" } else { "start" };
    let (raw, base) = match scope {
        Some(g) => (format!("[*] {word} {}", b.groups[g].raw), format!("{}-{word}", b.groups[g].raw)),
        None => (format!("[*] {word}"), word.to_string()),
    };
    b.node(&raw, None, Some(word), scope, line)?;
    let i = b.node_at[&raw];
    b.nodes[i].base = base;
    Ok(raw)
}

fn state_id<'t>(b: &Build, text: &'t str, line: usize) -> Result<&'t str, AppError> {
    let id = text.split(":::").next().unwrap_or("").trim();
    if id.is_empty() || id.contains(char::is_whitespace) {
        return Err(bad(b.name, line, format!("'{}' is not a state name.", text.trim())));
    }
    Ok(id)
}

fn state(b: &mut Build, lines: &[(usize, &str)]) -> Result<(), AppError> {
    b.down = true;
    let mut open: Vec<usize> = Vec::new();
    // A note written over several lines: its target, side, first line and text so far.
    let mut note: Option<(String, &'static str, usize, String)> = None;
    for (line, t) in lines {
        if let Some((target, side, at, text)) = note.as_mut() {
            if t.eq_ignore_ascii_case("end note") {
                let text = clean(text);
                if !text.is_empty() {
                    b.notes.push((target.clone(), text, side, *at));
                }
                note = None;
            } else {
                text.push(' ');
                text.push_str(t);
            }
            continue;
        }
        if b.common(t) {
            continue;
        }
        let scope = open.last().copied();
        let word = t.split_whitespace().next().unwrap_or("");
        let rest = t[word.len()..].trim();
        match word {
            "}" => {
                open.pop();
            }
            "--" => b.lose(*line, "parallel regions (--) are drawn in one region"),
            "direction" => match open.is_empty() {
                true => direction(b, rest, *line),
                false => b.lose(*line, "a direction of its own inside a composite state"),
            },
            "hide" | "scale" => {}
            "classDef" | "class" | "style" => b.lose(*line, "colours and styles (style, classDef, class, linkStyle); the theme decides them"),
            w if w.eq_ignore_ascii_case("note") => {
                let Some((side, target, text)) = note_parts(rest) else { return Err(bad(b.name, *line, format!("a note is 'note right of X: text' or 'note left of X: text', not '{t}'."))) };
                let target = state_id(b, target, *line)?.to_string();
                b.node(&target, None, None, scope, *line)?;
                match rest.contains(':') {
                    true => b.notes.push((target, clean(text), side, *line)),
                    false => note = Some((target, side, *line, String::new())),
                }
            }
            "state" => {
                let (body, opens) = match rest.strip_suffix('{') {
                    Some(r) => (r.trim(), true),
                    None => (rest, false),
                };
                let (id, label, kind) = if let Some(r) = body.strip_prefix('"') {
                    let Some((label, after)) = r.split_once('"') else { return Err(bad(b.name, *line, format!("the quoted text is not closed in '{t}'."))) };
                    let Some(id) = after.trim().strip_prefix("as") else { return Err(bad(b.name, *line, format!("'state \"text\" as name' is expected, not '{t}'."))) };
                    (state_id(b, id, *line)?, Some(clean(label)), None)
                } else if let Some((id, mark)) = body.split_once("<<") {
                    let kind = match mark.trim_end_matches('>').trim() {
                        "choice" => Some("decision"),
                        _ => {
                            b.lose(*line, "fork and join bars are drawn as boxes");
                            Some("box")
                        }
                    };
                    (state_id(b, id, *line)?, None, kind)
                } else {
                    (state_id(b, body, *line)?, None, None)
                };
                if opens {
                    // The frame is titled as the state was, or failing that by its name.
                    let label = label.or_else(|| b.node_at.get(id).and_then(|i| b.nodes[*i].label.clone())).or_else(|| Some(clean(id)));
                    let g = b.group(id, label, scope, *line)?;
                    open.push(g);
                } else {
                    b.node(id, label, kind, scope, *line)?;
                }
            }
            _ => {
                if let Some((from, after)) = t.split_once("-->") {
                    let (to, label) = after.split_once(':').unwrap_or((after, ""));
                    let end = |b: &mut Build, text: &str, last: bool| -> Result<String, AppError> {
                        if text.trim() == "[*]" {
                            return marker(b, last, scope, *line);
                        }
                        let id = state_id(b, text, *line)?.to_string();
                        b.node(&id, None, None, scope, *line)?;
                        Ok(id)
                    };
                    let (from, to) = (end(b, from, false)?, end(b, to, true)?);
                    b.edge(&from, &to, Some(clean(label)), "sync", "end", *line)?;
                } else if let Some((id, label)) = t.split_once(':') {
                    let id = state_id(b, id, *line)?.to_string();
                    b.node(&id, Some(clean(label)), None, scope, *line)?;
                } else {
                    let id = state_id(b, t, *line)?.to_string();
                    b.node(&id, None, None, scope, *line)?;
                }
            }
        }
    }
    Ok(())
}

// ---- the spec as text

/// A scalar as YAML: bare when that is safe, quoted otherwise.
fn scalar(s: &str) -> String {
    let word = s.to_ascii_lowercase();
    let safe = s.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
        && !s.ends_with(' ')
        && s.chars().all(|c| c.is_ascii_alphanumeric() || " _./'()+-".contains(c))
        && !s.contains(" -")
        && !["true", "false", "null", "yes", "no", "on", "off", "y", "n"].contains(&word.as_str());
    if safe { s.to_string() } else { serde_json::to_string(s).unwrap_or_default() }
}

fn inline(v: &Value) -> String {
    match v {
        Value::String(s) => scalar(s),
        Value::Array(a) => format!("[{}]", a.iter().map(inline).collect::<Vec<_>>().join(", ")),
        Value::Object(m) => format!("{{ {} }}", m.iter().map(|(k, v)| format!("{k}: {}", inline(v))).collect::<Vec<_>>().join(", ")),
        other => other.to_string(),
    }
}

/// The translated spec as YAML, laid out the way the examples are, with what was left
/// out in a comment at the top.
pub fn to_yaml(t: &Translation) -> String {
    let mut out = String::from("# Translated from Mermaid by svggod import.\n");
    for l in &t.left_out {
        out.push_str(&format!("# Left out (line {}): {}.\n", l.line, l.what));
    }
    for (k, v) in t.doc.as_object().into_iter().flatten() {
        match v {
            Value::Array(items) => {
                out.push_str(&format!("{k}:\n"));
                for item in items {
                    out.push_str(&format!("  - {}\n", inline(item)));
                }
            }
            _ => out.push_str(&format!("{k}: {}\n", inline(v))),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(text: &str) -> Value {
        let t = translate(text, "t.mmd").unwrap();
        crate::spec::parse(&t.doc).unwrap_or_else(|e| panic!("the translation is not a valid spec: {}\n{}", e.to_text(), to_yaml(&t)));
        t.doc
    }

    #[test]
    fn detects_mermaid_by_its_header_only() {
        assert!(is_mermaid("%% a comment\n\nflowchart LR\n  A --> B\n"));
        assert!(is_mermaid("---\ntitle: Orders\n---\nsequenceDiagram\n"));
        assert!(is_mermaid("graph TD;\nA-->B;"));
        assert!(!is_mermaid("version: 1\ndiagram: flow\ntitle: graph\n"));
        assert!(!is_mermaid("---\nversion: 1\ndiagram: flow\n"));
        assert!(!is_mermaid("{\"version\": 1}"));
        assert!(!is_mermaid("timeline: 3\n"));
    }

    #[test]
    fn flowchart_nodes_links_and_subgraphs() {
        let d = spec("flowchart LR\n  A[Web app] -->|POST /orders| B{Valid?}\n  B -- yes --> C[(Orders DB)]\n  B -. no .-> A\n  subgraph Back end\n    C --- D\n  end\n  D <--> A\n");
        assert_eq!(d["diagram"], "flow");
        assert!(d.get("direction").is_none());
        assert_eq!(d["nodes"], json!([{"id": "a", "label": "Web app"}, {"id": "b", "label": "Valid?", "kind": "decision"}, {"id": "c", "label": "Orders DB", "kind": "datastore"}, {"id": "d", "label": "D"}]));
        assert_eq!(d["edges"], json!(["a -> b: POST /orders", "b -> c: yes", "b --> a: no", "c -- d", "d <-> a"]));
        // C was first seen outside the subgraph, and still belongs to it.
        assert_eq!(d["groups"], json!([{"id": "back-end", "label": "Back end", "members": ["c", "d"]}]));
    }

    #[test]
    fn flowchart_chains_fan_out_and_parallel_edges() {
        let d = spec("graph TD;\n  A-->B-->C;\n  A & B --> D;\n  A-->B\n");
        assert_eq!(d["direction"], "down");
        assert_eq!(d["edges"], json!(["a -> b", "b -> c", "a -> d", "b -> d", {"id": "a--b-2", "from": "a", "to": "b"}]));
    }

    #[test]
    fn ids_that_collide_are_told_apart() {
        let d = spec("flowchart LR\n  A --> a\n  my_node --> 1st\n");
        let ids: Vec<&str> = d["nodes"].as_array().unwrap().iter().map(|n| n["id"].as_str().unwrap()).collect();
        assert_eq!(ids, ["a", "a-2", "my-node", "n-1st"]);
    }

    #[test]
    fn an_edge_may_name_a_subgraph_and_an_empty_one_is_a_box() {
        let d = spec("flowchart LR\n  user --> backend\n  subgraph backend [Back end]\n    api --> db\n  end\n  subgraph empty\n  end\n  user --> empty\n");
        assert_eq!(d["edges"][0], "user -> backend");
        assert_eq!(d["groups"], json!([{"id": "backend", "label": "Back end", "members": ["api", "db"]}]));
        assert!(d["nodes"].as_array().unwrap().iter().any(|n| n["id"] == "empty"));
    }

    #[test]
    fn what_is_left_out_is_listed_once() {
        let t = translate("flowchart RL\n  A ==> B\n  style A fill:#f00\n  classDef x fill:#0f0\n  click A \"https://example.com\"\n", "t.mmd").unwrap();
        let lines: Vec<usize> = t.left_out.iter().map(|l| l.line).collect();
        assert_eq!(lines, [1, 2, 3, 5]);
    }

    #[test]
    fn sequence_messages_participants_and_notes() {
        let d = spec("sequenceDiagram\n  actor U as User\n  participant App\n  U->>App: sign in\n  App->>+Auth: verify\n  Auth-->>-App: token\n  loop every hour\n    App-)Auth: refresh\n  end\n  Note right of Auth: Tokens last one hour\n  App-->>U: signed in\n");
        assert_eq!(d["diagram"], "sequence");
        assert_eq!(d["nodes"], json!([{"id": "u", "label": "User", "kind": "actor"}, {"id": "app", "label": "App"}, {"id": "auth", "label": "Auth"}]));
        assert_eq!(d["edges"], json!(["u -> app: sign in", "app -> auth: verify", "auth --> app: token", {"id": "app--auth-2", "from": "app", "to": "auth", "label": "refresh", "style": "async"}, "app --> u: signed in"]));
        assert_eq!(d["notes"], json!([{"attach": "auth", "text": "Tokens last one hour"}]));
        assert_eq!(d["frames"], json!([{"kind": "loop", "label": "every hour", "first": "app--auth-2", "last": "app--auth-2"}]));
    }

    #[test]
    fn sequence_frames_branches_and_boxes() {
        let src = "sequenceDiagram\n  box Purple Front\n  participant A\n  end\n  box Empty\n  end\n  A->>B: ask\n  alt fine\n    B-->>A: yes\n    par\n      A->>C: one\n    and second\n      A->>D: two\n    end\n  else broken\n    B-->>A: no\n  else\n  end\n  rect rgb(0,0,0)\n    A->>B: bye\n  end\n  opt never\n  end\n";
        let t = translate(src, "t.mmd").unwrap();
        let d = &t.doc;
        assert_eq!(d["groups"], json!([{"id": "box-1", "label": "Front", "members": ["a"]}]));
        assert_eq!(
            d["frames"],
            json!([
                {"kind": "alt", "label": "fine", "first": "b--a", "last": "b--a-2", "sections": [{"first": "b--a-2", "label": "broken"}]},
                {"kind": "par", "first": "a--c", "last": "a--d", "sections": [{"first": "a--d", "label": "second"}]},
                {"first": "a--b-2", "last": "a--b-2"},
            ])
        );
        let what: Vec<&str> = t.left_out.iter().map(|l| l.what.as_str()).collect();
        assert_eq!(what, ["the colours of boxes and rect frames", "branches of a frame with no messages in them", "frames with no messages in them"]);
        crate::spec::parse(d).unwrap();
        assert!(translate("sequenceDiagram\n  A->>B: x\n  else y\n", "t.mmd").is_err());
        // Past the depth a spec allows, the frame goes and its messages stay.
        let deep = format!("sequenceDiagram\n{}  A->>B: x\n{}", "  loop l\n".repeat(8), "  end\n".repeat(8));
        let t = translate(&deep, "t.mmd").unwrap();
        assert_eq!(t.doc["frames"].as_array().unwrap().len(), crate::spec::MAX_FRAME_DEPTH);
        crate::spec::parse(&t.doc).unwrap();
    }

    #[test]
    fn state_markers_composites_and_choices() {
        let d = spec("stateDiagram-v2\n  [*] --> Draft\n  Draft --> Placed: submit\n  state Placed {\n    [*] --> Waiting\n    Waiting --> Paid: payment ok\n  }\n  state check <<choice>>\n  Placed --> check\n  check --> [*]\n  note right of Draft: Not yet sent\n");
        assert_eq!(d["diagram"], "state");
        assert_eq!(d["direction"], "down");
        assert_eq!(d["nodes"][0], json!({"id": "start", "kind": "start"}));
        assert_eq!(d["groups"], json!([{"id": "placed", "label": "Placed", "members": ["placed-start", "waiting", "paid"]}]));
        assert!(d["nodes"].as_array().unwrap().contains(&json!({"id": "check", "label": "check", "kind": "decision"})));
        assert_eq!(d["edges"][1], "draft -> placed: submit");
        assert_eq!(d["notes"], json!([{"attach": "draft", "text": "Not yet sent"}]));
    }

    #[test]
    fn titles_come_from_the_source_or_the_file_name() {
        assert_eq!(spec("---\ntitle: Order flow\n---\nflowchart LR\n  A --> B\n")["title"], "Order flow");
        assert_eq!(spec("flowchart LR\n  accTitle: Checkout\n  A --> B\n")["title"], "Checkout");
        assert_eq!(translate("flowchart LR\n  A --> B\n", "docs/sign-in_flow.mmd").unwrap().doc["title"], "Sign in flow");
        assert_eq!(translate("flowchart LR\n  A --> B\n", "spec").unwrap().doc["title"], "Flowchart");
    }

    #[test]
    fn long_text_is_cut_and_reported() {
        let t = translate(&format!("flowchart LR\n  A -->|{}| B\n", "word ".repeat(20)), "t.mmd").unwrap();
        let edge = t.doc["edges"][0].as_str().unwrap();
        assert!(edge.ends_with('…') && edge.chars().count() == "a -> b: ".len() + 40);
        assert_eq!(t.left_out.len(), 1);
        crate::spec::parse(&t.doc).unwrap();
    }

    #[test]
    fn errors_name_the_line() {
        let e = translate("flowchart LR\n  A --> B\n  C[open --> D\n", "t.mmd").err().unwrap();
        assert!(e.to_text().contains("line 3"), "{}", e.to_text());
        let e = translate("classDiagram\n  A <|-- B\n", "t.mmd").err().unwrap();
        assert!(e.to_text().contains("unsupported-mermaid"), "{}", e.to_text());
        assert!(translate("sequenceDiagram\n  what is this\n", "t.mmd").is_err());
        assert!(translate("flowchart LR\n", "t.mmd").is_err());
    }

    #[test]
    fn a_fan_out_cannot_ask_for_endless_edges() {
        let many = vec!["n"; 200].iter().enumerate().map(|(i, n)| format!("{n}{i}")).collect::<Vec<_>>().join(" & ");
        let e = translate(&format!("flowchart LR\n  {many} --> {many}\n"), "t.mmd").err().unwrap();
        assert!(e.to_text().contains("diagram-too-large"), "{}", e.to_text());
    }

    #[test]
    fn the_yaml_reads_back_as_the_same_spec() {
        for text in [
            "flowchart LR\n  A[\"Say: hi, {ok}\"] -->|yes: no| B[true]\n  subgraph G [Group #1]\n    B -.-> C[- dash]\n  end\n  style A fill:#f00\n",
            "sequenceDiagram\n  A->>B: żółć & more\n  B--)A: on\n  A->>B: say \"hi\" 'now'\n  Note over A,B: both: sides\n",
            "stateDiagram-v2\n  [*] --> A\n  A --> [*]: done\n",
        ] {
            let t = translate(text, "t.mmd").unwrap();
            let yaml = to_yaml(&t);
            assert_eq!(crate::spec::read_document(&yaml, "t.yaml").unwrap(), t.doc, "{yaml}");
        }
    }
}

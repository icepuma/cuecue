//! Go's `http.ServeMux` routing (Go 1.22 patterns, `net/http/pattern.go` and
//! `routing_tree.go`): `[METHOD ]/path` with `{name}`, `{name...}` and `{$}` segments, and
//! the detection of conflicting patterns (`routing_index.go`).

use std::collections::{BTreeSet, HashMap};

use crate::tool::go_quote;

/// A segment of a pattern's path.
#[derive(Clone, Debug)]
struct Segment {
    /// A literal, or a wildcard's name (`""` for a trailing slash).
    s: String,
    wild: bool,
    multi: bool,
}

/// A parsed pattern (Go's `pattern`).
#[derive(Clone, Debug)]
pub(super) struct Pattern {
    /// The pattern as written (Go's `pattern.String`).
    text: String,
    method: String,
    segments: Vec<Segment>,
}

impl Pattern {
    fn last(&self) -> &Segment {
        &self.segments[self.segments.len() - 1]
    }

    /// The names of the wildcards, in order (the anonymous trailing one left out).
    pub(super) fn wildcards(&self) -> Vec<String> {
        self.segments
            .iter()
            .filter(|s| s.wild && !s.s.is_empty())
            .map(|s| s.s.clone())
            .collect()
    }
}

/// Go's `parsePattern` (without a host, which `Serve` never sets).
pub(super) fn parse(s: &str) -> Result<Pattern, String> {
    let at = |off: usize, e: String| format!("at offset {off}: {e}");
    if s.is_empty() {
        return Err("empty pattern".into());
    }
    let (method, mut rest) = match s.find([' ', '\t']) {
        Some(i) => (&s[..i], s[i + 1..].trim_start_matches([' ', '\t'])),
        None => ("", s),
    };
    if !method.is_empty() && !valid_method(method) {
        return Err(at(0, format!("invalid method {method:?}")));
    }
    let mut off = if method.is_empty() {
        0
    } else {
        method.len() + 1
    };
    let Some(i) = rest.find('/') else {
        return Err(at(off, "host/path missing /".into()));
    };
    if i > 0 {
        return Err(at(off, "host patterns are not supported".into()));
    }
    off += i;
    if !method.is_empty() && method != "CONNECT" && rest != clean_path(rest) {
        return Err(at(
            off,
            "non-CONNECT pattern with unclean path can never match".into(),
        ));
    }
    let mut p = Pattern {
        text: s.to_owned(),
        method: method.to_owned(),
        segments: Vec::new(),
    };
    let mut seen = BTreeSet::new();
    while !rest.is_empty() {
        rest = &rest[1..];
        off = s.len() - rest.len();
        if rest.is_empty() {
            p.segments.push(Segment {
                s: String::new(),
                wild: true,
                multi: true,
            });
            break;
        }
        let i = rest.find('/').unwrap_or(rest.len());
        let seg = &rest[..i];
        rest = &rest[i..];
        let Some(j) = seg.find('{') else {
            p.segments.push(Segment {
                s: path_unescape(seg),
                wild: false,
                multi: false,
            });
            continue;
        };
        if j != 0 {
            return Err(at(off, "bad wildcard segment (must start with '{')".into()));
        }
        if !seg.ends_with('}') {
            return Err(at(off, "bad wildcard segment (must end with '}')".into()));
        }
        let name = &seg[1..seg.len() - 1];
        if name == "$" {
            if !rest.is_empty() {
                return Err(at(off, "{$} not at end".into()));
            }
            p.segments.push(Segment {
                s: "/".into(),
                wild: false,
                multi: false,
            });
            break;
        }
        let (name, multi) = name
            .strip_suffix("...")
            .map_or((name, false), |n| (n, true));
        if multi && !rest.is_empty() {
            return Err(at(off, "{...} wildcard not at end".into()));
        }
        if name.is_empty() {
            return Err(at(off, "empty wildcard".into()));
        }
        let valid = name
            .chars()
            .enumerate()
            .all(|(i, c)| c.is_alphabetic() || c == '_' || (i > 0 && c.is_numeric()));
        if !valid {
            return Err(at(off, format!("bad wildcard name {name:?}")));
        }
        if !seen.insert(name.to_owned()) {
            return Err(at(off, format!("duplicate wildcard name {name:?}")));
        }
        p.segments.push(Segment {
            s: name.to_owned(),
            wild: true,
            multi,
        });
    }
    Ok(p)
}

/// Go's `validMethod`: an HTTP token.
fn valid_method(m: &str) -> bool {
    m.bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
}

/// Go's `url.PathUnescape`, leaving the text as it is if it is malformed.
pub(super) fn path_unescape(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            match s
                .get(i + 1..i + 3)
                .and_then(|h| u8::from_str_radix(h, 16).ok())
            {
                Some(x) => {
                    out.push(x);
                    i += 3;
                    continue;
                }
                None => return s.to_owned(),
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| s.to_owned())
}

/// Go's `cleanPath`: `path.Clean`, keeping a trailing slash.
pub(super) fn clean_path(p: &str) -> String {
    if p.is_empty() {
        return "/".into();
    }
    let rooted = if p.starts_with('/') {
        p.to_owned()
    } else {
        format!("/{p}")
    };
    let mut out: Vec<&str> = Vec::new();
    for seg in rooted.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                out.pop();
            }
            s => out.push(s),
        }
    }
    let mut np = format!("/{}", out.join("/"));
    if p.ends_with('/') && np != "/" {
        np.push('/');
    }
    np
}

/// A node of the routing tree (Go's `routingNode`); `R` is what a pattern routes to.
#[derive(Debug)]
struct Node<R> {
    leaf: Option<(Pattern, R)>,
    children: Vec<(String, Node<R>)>,
    multi: Option<Box<Node<R>>>,
    empty: Option<Box<Node<R>>>,
}

impl<R> Default for Node<R> {
    fn default() -> Self {
        Node {
            leaf: None,
            children: Vec::new(),
            multi: None,
            empty: None,
        }
    }
}

impl<R> Node<R> {
    fn child_mut(&mut self, key: &str) -> &mut Node<R> {
        if key.is_empty() {
            return self.empty.get_or_insert_with(Box::default);
        }
        let i = self
            .children
            .iter()
            .position(|(k, _)| k == key)
            .unwrap_or_else(|| {
                self.children.push((key.to_owned(), Node::default()));
                self.children.len() - 1
            });
        &mut self.children[i].1
    }

    fn child(&self, key: &str) -> Option<&Node<R>> {
        if key.is_empty() {
            return self.empty.as_deref();
        }
        self.children.iter().find(|(k, _)| k == key).map(|(_, n)| n)
    }

    /// Go's `matchPath`: the leaf for `path` and the wildcards' values.
    fn match_path(&self, path: &str, mut matches: Vec<String>) -> Option<(&Node<R>, Vec<String>)> {
        if path.is_empty() {
            return self.leaf.as_ref().map(|_| (self, matches));
        }
        let (seg, rest) = first_segment(path);
        if let Some(r) = self
            .child(&seg)
            .and_then(|c| c.match_path(rest, matches.clone()))
        {
            return Some(r);
        }
        if seg != "/"
            && let Some(e) = &self.empty
        {
            let mut m = matches.clone();
            m.push(seg);
            if let Some(r) = e.match_path(rest, m) {
                return Some(r);
            }
        }
        let c = self.multi.as_deref()?;
        if c.leaf
            .as_ref()
            .and_then(|(p, _)| p.segments.last())
            .is_some_and(|s| !s.s.is_empty())
        {
            matches.push(path_unescape(&path[1..]));
        }
        Some((c, matches))
    }
}

/// Go's `firstSegment`.
fn first_segment(path: &str) -> (String, &str) {
    if path == "/" {
        return ("/".into(), "");
    }
    let p = &path[1..];
    let i = p.find('/').unwrap_or(p.len());
    (path_unescape(&p[..i]), &p[i..])
}

/// The outcome of routing a request (Go's `ServeMux.findHandler`).
#[derive(Debug)]
pub(super) enum Route<'a, R> {
    /// The pattern's target and its wildcards' values by name.
    Found(&'a R, Vec<(String, String)>),
    /// Go's `RedirectHandler` with 307 to this URL.
    Redirect(String),
    /// `405`, with the allowed methods.
    MethodNotAllowed(Vec<String>),
    NotFound,
}

/// Go's `ServeMux` routing tree: method, then path segments.
#[derive(Debug)]
pub(super) struct Mux<R> {
    root: Node<R>,
    /// The patterns added, which the index refers to by position.
    patterns: Vec<Pattern>,
    index: Index,
}

impl<R> Default for Mux<R> {
    fn default() -> Self {
        Mux {
            root: Node::default(),
            patterns: Vec::new(),
            index: Index::default(),
        }
    }
}

impl<R> Mux<R> {
    /// Go's `ServeMux.registerErr` after parsing: adds `p`, routing to `r`, unless it
    /// conflicts with a pattern added before. `loc` is where the pattern is registered.
    pub(super) fn add(&mut self, p: Pattern, r: R, loc: &str) -> Result<(), String> {
        for j in self.index.possibly_conflicting(&p) {
            let p2 = &self.patterns[j];
            if p.conflicts_with(p2) {
                return Err(format!(
                    "pattern {} (registered at {loc}) conflicts with pattern {} (registered at {loc}):\n{}",
                    go_quote(&p.text),
                    go_quote(&p2.text),
                    describe_conflict(&p, p2)
                ));
            }
        }
        self.index.add(&p, self.patterns.len());
        self.patterns.push(p.clone());
        self.add_to_tree(p, r);
        Ok(())
    }

    /// Go's `routingNode.addPattern`.
    fn add_to_tree(&mut self, p: Pattern, r: R) {
        let mut n = self.root.child_mut(&p.method);
        let segs = p.segments.clone();
        for (i, seg) in segs.iter().enumerate() {
            if seg.multi {
                debug_assert_eq!(i, segs.len() - 1);
                n = n.multi.get_or_insert_with(Box::default);
                break;
            }
            n = n.child_mut(if seg.wild { "" } else { &seg.s });
        }
        n.leaf = Some((p, r));
    }

    /// Go's `matchMethodAndPath`.
    fn find(&self, method: &str, path: &str) -> Option<(&Node<R>, Vec<String>)> {
        if let Some(r) = self
            .root
            .child(method)
            .and_then(|n| n.match_path(path, Vec::new()))
        {
            return Some(r);
        }
        if method == "HEAD"
            && let Some(r) = self
                .root
                .child("GET")
                .and_then(|n| n.match_path(path, Vec::new()))
        {
            return Some(r);
        }
        self.root.empty.as_deref()?.match_path(path, Vec::new())
    }

    /// Routes a request for `method` and escaped `path`, with query `query`.
    pub(super) fn route(&self, method: &str, escaped: &str, query: &str) -> Route<'_, R> {
        let with_query = |p: &str| {
            if query.is_empty() {
                p.to_owned()
            } else {
                format!("{p}?{query}")
            }
        };
        let path = clean_path(escaped);
        let mut n = self.find(method, &path);
        // Go's `matchOrRedirect`: a trailing slash that makes for an exact match.
        if !n.as_ref().is_some_and(|(n, _)| exact_match(n, &path)) && !path.ends_with('/') {
            let slashed = format!("{path}/");
            if self
                .find(method, &slashed)
                .is_some_and(|(n, _)| exact_match(n, &slashed))
            {
                return Route::Redirect(with_query(&slashed));
            }
        }
        if path != escaped {
            return Route::Redirect(with_query(&path));
        }
        let Some((n, matches)) = n.take() else {
            let mut ms = BTreeSet::new();
            self.matching_methods(&path, &mut ms);
            if !path.ends_with('/') {
                self.matching_methods(&format!("{path}/"), &mut ms);
            }
            if ms.contains("GET") {
                ms.insert("HEAD".into());
            }
            if ms.is_empty() {
                return Route::NotFound;
            }
            return Route::MethodNotAllowed(ms.into_iter().collect());
        };
        let Some((p, r)) = &n.leaf else {
            return Route::NotFound;
        };
        Route::Found(r, p.wildcards().into_iter().zip(matches).collect())
    }

    /// Go's `matchingMethodsPath`.
    fn matching_methods(&self, path: &str, set: &mut BTreeSet<String>) {
        for (method, c) in &self.root.children {
            if c.match_path(path, Vec::new()).is_some() {
                set.insert(method.clone());
            }
        }
    }
}

/// Go's `routingIndex`: the patterns by segment, to rule out those that cannot conflict.
#[derive(Debug, Default)]
struct Index {
    /// The patterns with a literal (or a wildcard, for `""`) at a position.
    segments: HashMap<(usize, String), Vec<usize>>,
    /// The order the keys of `segments` were added in.
    keys: Vec<(usize, String)>,
    /// The patterns ending in a multi wildcard or a trailing slash.
    multis: Vec<usize>,
}

impl Index {
    fn add(&mut self, p: &Pattern, i: usize) {
        if p.last().multi {
            self.multis.push(i);
            return;
        }
        for (pos, seg) in p.segments.iter().enumerate() {
            let key = (
                pos,
                if seg.wild {
                    String::new()
                } else {
                    seg.s.clone()
                },
            );
            let pats = self.segments.entry(key.clone()).or_insert_with(|| {
                self.keys.push(key);
                Vec::new()
            });
            pats.push(i);
        }
    }

    fn at(&self, pos: usize, s: &str) -> &[usize] {
        self.segments
            .get(&(pos, s.to_owned()))
            .map_or(&[], Vec::as_slice)
    }

    /// Go's `possiblyConflictingPatterns`: the patterns that might conflict with `p`, in
    /// the order Go checks them. Go visits the patterns of an all-wildcard pattern in map
    /// order; these come in the order their keys were added.
    fn possibly_conflicting(&self, p: &Pattern) -> Vec<usize> {
        let mut out = self.multis.clone();
        if p.last().s == "/" {
            out.extend_from_slice(self.at(p.segments.len() - 1, "/"));
            return out;
        }
        let mut best: Option<(&[usize], &[usize])> = None;
        for (i, seg) in p.segments.iter().enumerate() {
            if seg.multi {
                break;
            }
            if !seg.wild {
                let (l, w) = (self.at(i, &seg.s), self.at(i, ""));
                if best.is_none_or(|(bl, bw)| l.len() + w.len() < bl.len() + bw.len()) {
                    best = Some((l, w));
                }
            }
        }
        if let Some((l, w)) = best {
            out.extend_from_slice(l);
            out.extend_from_slice(w);
            return out;
        }
        for k in &self.keys {
            out.extend_from_slice(&self.segments[k]);
        }
        out
    }
}

/// How two patterns relate (Go's `relationship`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Rel {
    Equivalent,
    MoreGeneral,
    MoreSpecific,
    Disjoint,
    Overlaps,
}

impl Rel {
    /// Go's `combineRelationships`.
    fn combine(self, r2: Rel) -> Rel {
        match self {
            Rel::Equivalent => r2,
            Rel::Disjoint => Rel::Disjoint,
            Rel::Overlaps if r2 == Rel::Disjoint => Rel::Disjoint,
            Rel::Overlaps => Rel::Overlaps,
            Rel::MoreGeneral | Rel::MoreSpecific => {
                if r2 == Rel::Equivalent {
                    self
                } else if r2 == self.inverse() {
                    Rel::Overlaps
                } else {
                    r2
                }
            }
        }
    }

    /// Go's `inverseRelationship`.
    fn inverse(self) -> Rel {
        match self {
            Rel::MoreSpecific => Rel::MoreGeneral,
            Rel::MoreGeneral => Rel::MoreSpecific,
            r => r,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Rel::Equivalent => "equivalent",
            Rel::MoreGeneral => "moreGeneral",
            Rel::MoreSpecific => "moreSpecific",
            Rel::Disjoint => "disjoint",
            Rel::Overlaps => "overlaps",
        }
    }
}

impl Pattern {
    /// Go's `conflictsWith` (no host: `Serve` patterns have none).
    fn conflicts_with(&self, p2: &Pattern) -> bool {
        let mrel = self.compare_methods(p2);
        if mrel == Rel::Disjoint {
            return false;
        }
        matches!(
            mrel.combine(self.compare_paths(p2)),
            Rel::Equivalent | Rel::Overlaps
        )
    }

    /// Go's `compareMethods`.
    fn compare_methods(&self, p2: &Pattern) -> Rel {
        match (self.method.as_str(), p2.method.as_str()) {
            (a, b) if a == b => Rel::Equivalent,
            ("", _) | ("GET", "HEAD") => Rel::MoreGeneral,
            (_, "") | ("HEAD", "GET") => Rel::MoreSpecific,
            _ => Rel::Disjoint,
        }
    }

    /// Go's `comparePaths`.
    fn compare_paths(&self, p2: &Pattern) -> Rel {
        let (s1, s2) = (&self.segments, &p2.segments);
        if s1.len() != s2.len() && !self.last().multi && !p2.last().multi {
            return Rel::Disjoint;
        }
        let mut rel = Rel::Equivalent;
        for (a, b) in s1.iter().zip(s2) {
            rel = rel.combine(compare_segments(a, b));
            if rel == Rel::Disjoint {
                return rel;
            }
        }
        if s1.len() == s2.len() {
            return rel;
        }
        if s1.len() < s2.len() && self.last().multi {
            return rel.combine(Rel::MoreGeneral);
        }
        if s2.len() < s1.len() && p2.last().multi {
            return rel.combine(Rel::MoreSpecific);
        }
        Rel::Disjoint
    }
}

/// Go's `compareSegments`.
fn compare_segments(s1: &Segment, s2: &Segment) -> Rel {
    if s1.multi && s2.multi {
        return Rel::Equivalent;
    }
    if s1.multi {
        return Rel::MoreGeneral;
    }
    if s2.multi {
        return Rel::MoreSpecific;
    }
    if s1.wild && s2.wild {
        return Rel::Equivalent;
    }
    if s1.wild {
        return if s2.s == "/" {
            Rel::Disjoint
        } else {
            Rel::MoreGeneral
        };
    }
    if s2.wild {
        return if s1.s == "/" {
            Rel::Disjoint
        } else {
            Rel::MoreSpecific
        };
    }
    if s1.s == s2.s {
        Rel::Equivalent
    } else {
        Rel::Disjoint
    }
}

/// Go's `describeConflict`.
fn describe_conflict(p1: &Pattern, p2: &Pattern) -> String {
    let (a, b) = (&p1.text, &p2.text);
    let mrel = p1.compare_methods(p2);
    let prel = p1.compare_paths(p2);
    let rel = mrel.combine(prel);
    if rel == Rel::Equivalent {
        return format!("{a} matches the same requests as {b}");
    }
    if prel == Rel::Overlaps {
        return format!(
            "{a} and {b} both match some paths, like {}.\nBut neither is more specific than the other.\n{a} matches {}, but {b} doesn't.\n{b} matches {}, but {a} doesn't.",
            go_quote(&common_path(p1, p2)),
            go_quote(&difference_path(p1, p2)),
            go_quote(&difference_path(p2, p1)),
        );
    }
    if mrel == Rel::MoreGeneral && prel == Rel::MoreSpecific {
        return format!("{a} matches more methods than {b}, but has a more specific path pattern");
    }
    if mrel == Rel::MoreSpecific && prel == Rel::MoreGeneral {
        return format!("{a} matches fewer methods than {b}, but has a more general path pattern");
    }
    format!(
        "bug: unexpected way for two patterns {a} and {b} to conflict: methods {}, paths {}",
        mrel.name(),
        prel.name()
    )
}

/// Go's `writeSegment`.
fn write_segment(b: &mut String, s: &Segment) {
    b.push('/');
    if !s.multi && s.s != "/" {
        b.push_str(&s.s);
    }
}

/// Go's `commonPath`: a path both patterns match.
fn common_path(p1: &Pattern, p2: &Pattern) -> String {
    let mut b = String::new();
    let (s1, s2) = (&p1.segments, &p2.segments);
    for (a, c) in s1.iter().zip(s2) {
        write_segment(&mut b, if a.wild { c } else { a });
    }
    let n = s1.len().min(s2.len());
    for s in s1[n..].iter().chain(&s2[n..]) {
        write_segment(&mut b, s);
    }
    b
}

/// Go's `differencePath`: a path `p1` matches and `p2` does not.
fn difference_path(p1: &Pattern, p2: &Pattern) -> String {
    let mut b = String::new();
    let (s1, s2) = (&p1.segments, &p2.segments);
    for (a, c) in s1.iter().zip(s2) {
        if a.multi && c.multi {
            b.push('/');
            return b;
        }
        if a.multi && !c.multi {
            b.push('/');
            if c.s == "/" {
                b.push_str(if a.s.is_empty() { "x" } else { &a.s });
            }
            return b;
        }
        if a.wild && !c.wild && a.s == c.s {
            b.push('/');
            b.push_str(&c.s);
            b.push('x');
        } else {
            write_segment(&mut b, a);
        }
    }
    let n = s1.len().min(s2.len());
    for s in s1[n..].iter().chain(&s2[n..]) {
        write_segment(&mut b, s);
    }
    b
}

/// Go's `exactMatch`.
fn exact_match<R>(n: &Node<R>, path: &str) -> bool {
    let Some((p, _)) = &n.leaf else {
        return false;
    };
    if !p.segments.last().is_some_and(|s| s.multi) {
        return true;
    }
    if !path.ends_with('/') {
        return false;
    }
    p.segments.len() == path.matches('/').count()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;

    fn found(m: &Mux<u8>, method: &str, path: &str) -> Option<(u8, Vec<(String, String)>)> {
        match m.route(method, path, "") {
            Route::Found(r, v) => Some((*r, v)),
            _ => None,
        }
    }

    #[test]
    fn routes() {
        let mut m = Mux::default();
        m.add(parse("/test").unwrap(), 1, "here").unwrap();
        m.add(parse("/one/{one}/{two...}").unwrap(), 2, "here")
            .unwrap();
        m.add(parse("GET /authz/{user}").unwrap(), 3, "here")
            .unwrap();
        m.add(parse("POST /authz").unwrap(), 4, "here").unwrap();
        m.add(parse("/dir/").unwrap(), 5, "here").unwrap();
        assert_eq!(found(&m, "GET", "/test").unwrap().0, 1);
        let (r, v) = found(&m, "GET", "/one/1/two/i/i").unwrap();
        assert_eq!(r, 2);
        assert_eq!(
            v,
            vec![("one".into(), "1".into()), ("two".into(), "two/i/i".into())]
        );
        assert_eq!(found(&m, "HEAD", "/authz/bob").unwrap().0, 3);
        assert!(
            matches!(m.route("PUT", "/authz", ""), Route::MethodNotAllowed(ms) if ms == ["POST"])
        );
        assert!(matches!(m.route("GET", "/nope", ""), Route::NotFound));
        assert!(matches!(m.route("GET", "/dir", "a=1"), Route::Redirect(u) if u == "/dir/?a=1"));
        assert_eq!(found(&m, "GET", "/dir/x/y").unwrap().0, 5);
        assert!(parse("GET /a/../b").is_err());
    }

    #[test]
    fn conflicts() {
        let mut m = Mux::default();
        m.add(parse("/{y}/b").unwrap(), 1, "L").unwrap();
        let e = m.add(parse("/a/{x}").unwrap(), 2, "L").unwrap_err();
        assert_eq!(
            e,
            "pattern \"/a/{x}\" (registered at L) conflicts with pattern \"/{y}/b\" (registered at L):\n\
             /a/{x} and /{y}/b both match some paths, like \"/a/b\".\n\
             But neither is more specific than the other.\n\
             /a/{x} matches \"/a/x\", but /{y}/b doesn't.\n\
             /{y}/b matches \"/y/b\", but /a/{x} doesn't."
        );
        m.add(parse("GET /c").unwrap(), 3, "L").unwrap();
        m.add(parse("POST /c").unwrap(), 4, "L").unwrap();
        // More methods, same path: more general, no conflict.
        m.add(parse("/c").unwrap(), 5, "L").unwrap();
        let e = m.add(parse("GET /{x}").unwrap(), 7, "L").unwrap_err();
        assert!(
            e.ends_with(
                "GET /{x} matches fewer methods than /c, but has a more general path pattern"
            ),
            "{e}"
        );
        let e = m.add(parse("GET /c").unwrap(), 6, "L").unwrap_err();
        assert!(
            e.ends_with("GET /c matches the same requests as GET /c"),
            "{e}"
        );
    }
}

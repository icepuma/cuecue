//! Go's `http.ServeMux` routing (Go 1.22 patterns, `net/http/pattern.go` and
//! `routing_tree.go`): `[METHOD ]/path` with `{name}`, `{name...}` and `{$}` segments.

use std::collections::BTreeSet;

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
    method: String,
    segments: Vec<Segment>,
}

impl Pattern {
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
}

impl<R> Default for Mux<R> {
    fn default() -> Self {
        Mux {
            root: Node::default(),
        }
    }
}

impl<R> Mux<R> {
    /// Go's `addPattern`.
    pub(super) fn add(&mut self, p: Pattern, r: R) {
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
        m.add(parse("/test").unwrap(), 1);
        m.add(parse("/one/{one}/{two...}").unwrap(), 2);
        m.add(parse("GET /authz/{user}").unwrap(), 3);
        m.add(parse("POST /authz").unwrap(), 4);
        m.add(parse("/dir/").unwrap(), 5);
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
}

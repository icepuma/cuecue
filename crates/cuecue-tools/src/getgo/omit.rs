//! Declaration and encoding-method selectors from `get_go_omit.go`.
use super::{BTreeSet, Decl, Extractor, Package, Packages, Spec, quote, token};
use cuecue_stdlib::text::path::{Os, match_};
use cuecue_syntax::literal::{is_digit, is_letter};

const METHODS: [&str; 8] = [
    "MarshalJSON",
    "UnmarshalJSON",
    "MarshalYAML",
    "UnmarshalYAML",
    "MarshalText",
    "UnmarshalText",
    "MarshalJSONTo",
    "UnmarshalJSONFrom",
];

struct Reading<'a> {
    package: &'a str,
    name: &'a str,
    method: Option<&'a str>,
}

pub(super) struct Selector<'a> {
    text: &'a str,
    readings: Vec<Reading<'a>>,
    error: Option<String>,
}

fn matches(glob: &str, name: &str) -> bool {
    match_(glob, name, Os::Unix) == Ok(true)
}

fn check(glob: &str, path: bool) -> Result<(), String> {
    if glob.is_empty() {
        return Err("must not have empty elements".into());
    }
    match_(glob, "", Os::Unix).map_err(|e| e.to_string())?;
    let mut chars = glob.char_indices();
    while let Some((i, mut c)) = chars.next() {
        match c {
            '*' | '?' => continue,
            '[' => {
                while let Some((_, ch)) = chars.next() {
                    if ch == ']' {
                        break;
                    }
                    if ch == '\\' {
                        chars.next();
                    }
                }
                continue;
            }
            '\\' => c = chars.next().ok_or("syntax error in pattern")?.1,
            _ => {}
        }
        if path {
            if !c.is_ascii_alphanumeric() && !"-._~+/".contains(c) {
                return Err(format!("{} can never match an import path", quote(glob)));
            }
        } else if c != '_' && !is_letter(c) && !(i > 0 && is_digit(c)) {
            return Err(format!("{} can never match a Go identifier", quote(glob)));
        }
    }
    Ok(())
}

pub(super) fn parse(values: &[String]) -> Result<Vec<Selector<'_>>, String> {
    let mut selectors = Vec::new();
    for text in values.iter().map(String::as_str).filter(|s| !s.is_empty()) {
        let mut readings = Vec::new();
        let mut error = None;
        let slash = text.rfind('/');
        let invalid = |why: &str| format!("invalid --omit selector {}: {why}", quote(text));
        if slash.is_none() && !text.contains('.') {
            return Err(invalid(&format!(
                "must be qualified by a package, such as {}",
                quote(&format!("*.{text}"))
            )));
        }
        for (i, _) in text
            .match_indices('.')
            .filter(|(i, _)| slash.is_none_or(|j| *i > j))
        {
            let package = &text[..i];
            let rest = &text[i + 1..];
            let (name, method) = rest
                .split_once('.')
                .map_or((rest, None), |(n, m)| (n, Some(m)));
            if !method.is_some_and(|m| m.contains('.')) {
                let validation = check(package, slash.is_some())
                    .and_then(|()| check(name, false))
                    .and_then(|()| {
                        if let Some(m) = method {
                            check(m, false)?;
                            if !METHODS.iter().any(|n| matches(m, n)) {
                                return Err(format!(
                                    "method {} must match one of {}",
                                    quote(m),
                                    METHODS.join(", ")
                                ));
                            }
                        }
                        Ok(())
                    });
                match validation {
                    Ok(()) => readings.push(Reading {
                        package,
                        name,
                        method,
                    }),
                    Err(msg) => {
                        error.get_or_insert_with(|| invalid(&msg));
                    }
                }
            }
            if slash.is_none() {
                break;
            }
        }
        if readings.is_empty() {
            return Err(error.unwrap_or_else(|| invalid("must be pkg.Name or pkg.Name.Method")));
        }
        selectors.push(Selector {
            text,
            readings,
            error,
        });
    }
    Ok(selectors)
}

#[derive(Default)]
pub(super) struct Omissions {
    matched: Vec<(String, BTreeSet<String>)>,
    items: BTreeSet<(String, String, Option<String>)>,
}

impl Omissions {
    pub(super) fn contains(&self, p: &Package, name: &str, method: Option<&str>) -> bool {
        !self.items.is_empty()
            && self.items.contains(&(
                p.import_path.clone(),
                name.into(),
                method.map(str::to_owned),
            ))
    }
    pub(super) fn for_package(&self, p: &Package, packages: &Packages) -> Vec<&str> {
        if self.matched.is_empty() {
            return Vec::new();
        }
        let mut deps = BTreeSet::new();
        let mut pending = vec![p];
        while let Some(pkg) = pending.pop() {
            if deps.insert(pkg.import_path.clone()) {
                pending.extend(pkg.imports.iter().filter_map(|path| packages.get(path)));
            }
        }
        self.matched
            .iter()
            .filter(|(_, paths)| !paths.is_disjoint(&deps))
            .map(|(s, _)| s.as_str())
            .collect()
    }
}

pub(super) fn resolve(
    e: &Extractor<'_>,
    selectors: Vec<Selector<'_>>,
) -> Result<Omissions, String> {
    let mut out = Omissions::default();
    for sel in selectors {
        let mut paths = BTreeSet::new();
        let mut hint = String::new();
        for p in e.packages.values().filter(|p| !p.standard || !p.dep_only) {
            for r in &sel.readings {
                if !matches(
                    r.package,
                    if r.package.contains('/') {
                        &p.import_path
                    } else {
                        &p.name
                    },
                ) {
                    continue;
                }
                for f in &p.files {
                    for d in &f.ast.decls {
                        let Decl::Gen { specs, tok, .. } = d else {
                            continue;
                        };
                        for spec in specs {
                            let names = match spec {
                                Spec::Type { name, .. } => std::slice::from_ref(name),
                                Spec::Value { names, .. }
                                    if *tok == token::Token::Const && r.method.is_none() =>
                                {
                                    names.as_slice()
                                }
                                _ => continue,
                            };
                            for n in names {
                                if !matches(r.name, &n.name) {
                                    continue;
                                }
                                if let Some(pattern) = r.method {
                                    let methods: Vec<_> = e
                                        .methods(p, &n.name)
                                        .into_iter()
                                        .filter(|m| matches(pattern, m))
                                        .collect();
                                    if methods.is_empty() {
                                        continue;
                                    }
                                    if let Spec::Type { assign, typ, .. } = spec
                                        && *assign != token::NO_POS
                                    {
                                        hint = format!(
                                            "; {} is an alias, so select the methods of {}.{} instead",
                                            n.name,
                                            p.name,
                                            f.text(typ)
                                        );
                                        continue;
                                    }
                                    for method in methods {
                                        out.items.insert((
                                            p.import_path.clone(),
                                            n.name.clone(),
                                            Some(method),
                                        ));
                                    }
                                } else {
                                    out.items
                                        .insert((p.import_path.clone(), n.name.clone(), None));
                                }
                                paths.insert(p.import_path.clone());
                            }
                        }
                    }
                }
            }
        }
        if paths.is_empty() {
            return Err(sel.error.unwrap_or_else(|| {
                format!("--omit selector {} matches nothing{hint}", quote(sel.text))
            }));
        }
        out.matched.push((sel.text.into(), paths));
    }
    Ok(out)
}

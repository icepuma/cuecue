mod constants;
use super::{
    BTreeMap, BTreeSet, Decl, Expr, Extractor, FieldList, File, Package, Spec, def, exported,
    quote, tags, token,
};
use cuecue_format::{FormatOptions, Node, RelPos};
use std::fmt::Write as _;

impl File {
    // The last named import of a path determines its qualifier in get_go.
    fn import_alias(&self, path: &str) -> Option<&str> {
        self.import_specs.iter().rev().find_map(|(_, name, p)| {
            (p == path && !matches!(name.as_str(), "." | "_")).then_some(name.as_str())
        })
    }
}

#[derive(Clone, Copy)]
struct Scope<'a> {
    pkg: &'a Package,
    file: &'a File,
}

impl<'a> Scope<'a> {
    fn named(self, e: &'a Extractor<'_>, x: &'a Expr) -> Option<(&'a Package, &'a str)> {
        match x {
            Expr::Ident(n) if self.pkg.decl(&n.name).is_some() => Some((self.pkg, &n.name)),
            Expr::Ident(n) if exported(&n.name) => {
                let pkg = e.packages.get(self.file.imports.get(".")?)?;
                pkg.decl(&n.name).map(|_| (pkg, n.name.as_str()))
            }
            Expr::Selector { x, sel } => Some((
                e.packages.get(self.file.imports.get(self.file.text(x))?)?,
                &sel.name,
            )),
            Expr::Index { x, .. } | Expr::IndexList { x, .. } | Expr::Paren { x, .. } => {
                self.named(e, x)
            }
            _ => None,
        }
    }

    fn underlying(mut self, e: &'a Extractor<'_>, mut x: &'a Expr) -> (Self, &'a Expr) {
        let mut seen = BTreeSet::new();
        while let Some((pkg, name)) = self.named(e, x) {
            if !seen.insert((&pkg.import_path, name)) {
                break;
            }
            let Some((file, typ, _)) = pkg.decl(name) else {
                break;
            };
            self = Scope { pkg, file };
            x = typ;
        }
        (self, x)
    }
}

pub(super) struct Writer<'a> {
    e: &'a Extractor<'a>,
    pkg: &'a Package,
    imports: BTreeMap<String, String>,
    docs: String,
    body: String,
    kubernetes: bool,
    aliases: BTreeSet<(&'a str, &'a str)>,
    params: BTreeMap<&'a str, &'a Expr>,
    source: Option<&'a File>,
    constants: BTreeMap<&'a str, (String, Option<constants::ConstantType<'a>>)>,
    literal_spellings: BTreeMap<String, &'a crate::go::ast::BasicLit>,
    enum_members: BTreeMap<&'a str, Vec<&'a str>>,
    constant_error: Option<String>,
}

fn basic(x: &Expr) -> Option<&str> {
    if let Expr::Ident(n) = x {
        Some(&n.name)
    } else {
        None
    }
}

fn deref(x: &Expr) -> (&Expr, bool) {
    if let Expr::Star { x, .. } = x {
        (x, true)
    } else {
        (x, false)
    }
}

pub(super) fn method_types(file: &File, list: &FieldList) -> Vec<String> {
    list.list
        .iter()
        .flat_map(|f| {
            let name = f.typ.as_ref().map_or_else(String::new, |t| {
                tags::expr_name(file, t, &mut |x| file.text(x).to_owned())
            });
            std::iter::repeat_n(name, f.names.len().max(1))
        })
        .collect()
}

fn encoding_method(file: &File, name: &str, typ: &crate::go::ast::FuncType) -> bool {
    let params = method_types(file, &typ.params);
    let results = typ
        .results
        .as_ref()
        .map_or_else(Vec::new, |r| method_types(file, r));
    let bytes = matches!(
        params.first().map(String::as_str),
        Some("[]uint8" | "[]byte")
    );
    let marshal = params.is_empty()
        && results.len() == 2
        && matches!(results[0].as_str(), "[]byte" | "[]uint8")
        && results[1] == "error";
    let unmarshal = params.len() == 1 && bytes && results == ["error"];
    match name {
        "MarshalJSON" | "MarshalText" => marshal,
        "UnmarshalJSON" | "UnmarshalText" => unmarshal,
        "MarshalYAML" => {
            params.is_empty()
                && (results == ["any", "error"] || results == ["interface{}", "error"])
        }
        "UnmarshalYAML" => {
            (params == ["func(any) error"] || params == ["func(interface{}) error"])
                && results == ["error"]
        }
        "MarshalJSONTo" | "UnmarshalJSONFrom" if params.len() == 1 && results == ["error"] => {
            let want = if name == "MarshalJSONTo" {
                "Encoder"
            } else {
                "Decoder"
            };
            params[0]
                .strip_prefix('*')
                .and_then(|p| p.split_once('.'))
                .is_some_and(|(alias, ty)| {
                    ty == want
                        && file
                            .imports
                            .get(alias)
                            .is_some_and(|p| p == "encoding/json/jsontext")
                })
        }
        _ => false,
    }
}
fn declared_methods(pkg: &Package, name: &str) -> BTreeMap<String, bool> {
    let mut methods = BTreeMap::new();
    for file in &pkg.files {
        for d in &file.ast.decls {
            let Decl::Func {
                recv: Some(r),
                name: n,
                typ,
                ..
            } = d
            else {
                continue;
            };
            let Some(receiver) = r.list.first().and_then(|f| f.typ.as_ref()) else {
                continue;
            };
            if basic(deref(receiver).0) != Some(name) {
                continue;
            }
            let valid = encoding_method(file, &n.name, typ);
            methods.insert(n.name.clone(), valid);
        }
    }
    methods
}

impl Extractor<'_> {
    pub(super) fn methods(&self, pkg: &Package, name: &str) -> BTreeSet<String> {
        let mut current = vec![(pkg, name)];
        let mut seen = BTreeSet::new();
        let mut result = BTreeMap::new();
        while !current.is_empty() {
            let mut level = BTreeMap::new();
            for (p, n) in std::mem::take(&mut current) {
                if seen.contains(&(&p.import_path, n)) {
                    continue;
                }
                let Some((file, expr, alias)) = p.decl(n) else {
                    continue;
                };
                let scope = Scope { pkg: p, file };
                if alias {
                    if let Some(target) = scope.named(self, expr) {
                        current.push(target);
                    }
                } else {
                    if let Expr::InterfaceType { methods, .. } = expr {
                        for m in &methods.list {
                            if let Some(Expr::FuncType(typ)) = &m.typ {
                                for id in &m.names {
                                    level
                                        .entry(id.name.clone())
                                        .and_modify(|v| *v = false)
                                        .or_insert_with(|| encoding_method(file, &id.name, typ));
                                }
                            }
                        }
                    }
                    for (method, ok) in declared_methods(p, n) {
                        level.entry(method).and_modify(|v| *v = false).or_insert(ok);
                    }
                    let (owner, body) = scope.underlying(self, expr);
                    if let Expr::StructType { fields, .. } = body {
                        for field in &fields.list {
                            if field.names.is_empty()
                                && let Some(x) = &field.typ
                                && let Some(target) = owner.named(self, deref(x).0)
                            {
                                current.push(target);
                            }
                        }
                    }
                }
                seen.insert((&p.import_path, n));
            }
            for (m, ok) in level {
                result.entry(m).or_insert(ok);
            }
        }
        result
            .into_iter()
            .filter_map(|(k, ok)| ok.then_some(k))
            .collect()
    }

    fn encoding(&self, pkg: &Package, name: &str) -> Option<&'static str> {
        let mut alt = None;
        let mut pkg = pkg;
        let mut name = name;
        let mut seen = BTreeSet::new();
        while let Some((file, x, true)) = pkg.decl(name) {
            if !seen.insert((&pkg.import_path, name)) {
                return None;
            }
            let (p, n) = (Scope { pkg, file }).named(self, x)?;
            pkg = p;
            name = n;
        }
        for method in self.methods(pkg, name) {
            if self.omissions.contains(pkg, name, Some(&method)) {
                continue;
            }
            if !method.ends_with("Text") {
                return Some("_");
            }
            alt = Some("string");
        }
        alt
    }
}

impl<'a> Writer<'a> {
    pub(super) fn new(e: &'a Extractor<'a>, pkg: &'a Package) -> Result<Self, String> {
        let kubernetes = pkg.files.iter().any(|f| {
            f.ast.comments.iter().any(|g| {
                g.list
                    .iter()
                    .any(|c| c.text.contains("+k8s:openapi-gen=true"))
            })
        });
        if e.cfg.verbose {
            eprintln!(
                "--- Package {} - Kubernetes semantics: {kubernetes}",
                pkg.import_path
            );
        }
        let mut writer = Self {
            e,
            pkg,
            imports: BTreeMap::new(),
            docs: String::new(),
            body: String::new(),
            kubernetes,
            params: BTreeMap::new(),
            aliases: BTreeSet::new(),
            source: None,
            constants: BTreeMap::new(),
            literal_spellings: BTreeMap::new(),
            enum_members: BTreeMap::new(),
            constant_error: None,
        };
        writer.collect_constants()?;
        Ok(writer)
    }

    pub(super) fn empty(&self) -> bool {
        self.docs.is_empty() && self.body.is_empty()
    }

    pub(super) fn finish(
        &mut self,
        header: &str,
        used: &mut BTreeSet<String>,
    ) -> Result<String, String> {
        let mut src = format!(
            "{header}{}package {}\n",
            self.docs,
            self.e.cfg.package.unwrap_or(&self.pkg.name)
        );
        let multi = self.imports.len() > 1;
        if multi {
            src.push_str("\nimport (\n");
        }
        let mut imports = std::mem::take(&mut self.imports)
            .into_iter()
            .collect::<Vec<_>>();
        imports.sort_by_key(|(path, _)| !self.e.packages[path].standard);
        for (path, alias) in imports {
            let p = &self.e.packages[&path];
            if !p.standard {
                used.insert(path.clone());
            }
            if !multi {
                src.push_str("\nimport ");
            }
            if alias != p.name {
                let _ = write!(src, "{alias} ");
            }
            let qualifier = if path.rsplit('/').next() == Some(&p.name) {
                String::new()
            } else {
                format!(":{}", p.name)
            };
            let _ = writeln!(src, "\"{path}{qualifier}\"");
        }
        if multi {
            src.push_str(")\n");
        }
        src.push_str(&self.body);
        self.docs.clear();
        self.body.clear();
        let opts = FormatOptions {
            simplify: true,
            language_version: Some(self.e.cfg.version.to_owned()),
            ..Default::default()
        };
        let mut file =
            crate::SourceFile::parse(&src, Some(self.e.cfg.version)).map_err(|errors| {
                errors
                    .into_iter()
                    .map(|d| d.message)
                    .collect::<Vec<_>>()
                    .join("\n")
            })?;
        // Like get_go.reportDecl, parse the exact numeric value first.
        // Go literal spelling can include an exponent that CUE cannot parse.
        let Node::File { decls } = file.tree.node(file.root) else {
            unreachable!()
        };
        for id in decls.clone() {
            let Node::Field(field) = file.tree.node(id) else {
                continue;
            };
            let (Some(label), Some(mut value)) = (field.label, field.value) else {
                continue;
            };
            if let Node::Binary {
                x,
                op: cuecue_syntax::lexer::TokenKind::And,
                y,
                ..
            } = *file.tree.node(value)
            {
                // get_go creates the type and string literals directly,
                // but parses numeric constants as standalone expressions.
                file.tree.set_rel(x, RelPos::None);
                let rel = if matches!(
                    file.tree.node(y),
                    Node::BasicLit {
                        kind: cuecue_syntax::lexer::TokenKind::String,
                        ..
                    }
                ) {
                    RelPos::None
                } else {
                    RelPos::NoSpace
                };
                file.tree.set_rel(y, rel);
                value = y;
            }
            if let Some(name) = crate::astutil::ident_name(&file.tree, label)
                && let Some(lit) = self.literal_spellings.remove(name)
            {
                if lit.kind == token::Token::Float {
                    let text = file.tree.intern(&lit.value);
                    if let Node::BasicLit { value, .. } = file.tree.node_mut(value) {
                        *value = text;
                    }
                } else if let Some(group) = file.tree.new_comment(false, &lit.value) {
                    // Keep the entire spelling on this literal. Re-parsing
                    // continuation lines would attach them to the next field.
                    file.tree.add_comment(value, group);
                }
            }
        }
        // ast.NewPredeclared binds these references to the builtin even if
        // a JSON label has the same spelling. Let Sanitize choose the spelling.
        let refs = &mut file.refs;
        let mut generated = Vec::new();
        file.tree.walk(
            file.root,
            &mut |t, id| {
                // Programmatic unions carry no spacing hints. Keep the
                // explicit newlines in enumerations.
                if let Node::Binary {
                    x,
                    y,
                    op: cuecue_syntax::lexer::TokenKind::Or,
                    ..
                } = *t.node(id)
                {
                    for operand in [x, y] {
                        if t.pos(operand).rel() == RelPos::Blank {
                            generated.push(operand);
                        }
                    }
                }
                if let Some(n) = crate::astutil::ident_name(t, id)
                    && (numeric(n) || matches!(n, "bool" | "bytes" | "string"))
                    && refs.node(id).is_some()
                {
                    refs.set_node(id, Some(crate::astutil::PREDECLARED));
                }
                true
            },
            &mut |_, _| {},
        );
        for operand in generated {
            file.tree.set_rel(operand, RelPos::None);
        }
        crate::astutil::sanitize_files(&mut [&mut file]).map_err(|errors| {
            errors
                .into_iter()
                .map(|e| e.msg)
                .collect::<Vec<_>>()
                .join("\n")
        })?;
        Ok(cuecue_format::print(&mut file.tree, file.root, &opts))
    }

    pub(super) fn add_file(&mut self, file: &'a File) -> Result<(), String> {
        self.source = Some(file);
        let doc = file.doc(file.ast.doc);
        if !self.docs.is_empty() && !doc.is_empty() {
            self.docs.push('\n');
        }
        self.docs.push_str(&doc);
        let scope = Scope {
            pkg: self.pkg,
            file,
        };
        for d in &file.ast.decls {
            let Decl::Gen {
                doc, specs, tok, ..
            } = d
            else {
                continue;
            };
            for (i, spec) in specs.iter().enumerate() {
                match spec {
                    Spec::Type {
                        name,
                        typ,
                        type_params,
                        assign,
                        ..
                    } => {
                        self.params.clear();
                        if let Some(params) = type_params {
                            for f in &params.list {
                                if let Some(t) = &f.typ {
                                    for n in &f.names {
                                        self.params.insert(&n.name, t);
                                    }
                                }
                            }
                        }
                        if self.excluded(self.pkg, &name.name) {
                            continue;
                        }
                        let value = if let Some(alt) = self.e.encoding(self.pkg, &name.name) {
                            alt.to_owned()
                        } else if !self.supported_decl(
                            scope,
                            &name.name,
                            typ,
                            *assign != token::NO_POS,
                            self.e.codecs[0],
                            &mut BTreeSet::new(),
                        ) {
                            continue;
                        } else if let Expr::StructType { fields, .. } = typ {
                            let Some(t) = self.structure(scope, fields, true) else {
                                continue;
                            };
                            t
                        } else if let Some(t) = self.typ(scope, typ) {
                            t
                        } else {
                            continue;
                        };
                        let _ = writeln!(
                            self.body,
                            "\n{}{}: {value}",
                            file.doc(*doc),
                            def(&name.name)
                        );
                        self.enums(scope, &name.name, typ);
                    }
                    Spec::Value { doc, names, .. } if *tok == token::Token::Const => {
                        for name in names {
                            let Some((mut value, typ)) = self.constants.remove(name.name.as_str())
                            else {
                                continue;
                            };
                            if let Some(t) = typ.and_then(|t| t.render(self))
                                && !matches!(t.as_str(), "string" | "error")
                            {
                                value = format!("{t} & {value}");
                            }
                            if i == 0 {
                                self.body.push('\n');
                            }
                            let _ = writeln!(
                                self.body,
                                "{}{}: {value}",
                                file.doc(*doc),
                                def(&name.name)
                            );
                        }
                    }
                    _ => {}
                }
            }
        }
        self.constant_error.take().map_or(Ok(()), Err)
    }

    fn excluded(&self, pkg: &Package, name: &str) -> bool {
        self.e.omissions.contains(pkg, name, None)
            || self.e.exclusions.iter().any(|r| r.is_match(name))
    }

    // go/types uses strict comparability for interface type sets. A union
    // must contain only comparable terms. Embedded constraints intersect,
    // so any comparable restriction makes the intersection comparable.
    fn comparable(&self, s: Scope<'a>, x: &'a Expr, seen: &mut BTreeSet<*const Expr>) -> bool {
        let (s, x) = s.underlying(self.e, x);
        let x = x.unparen();
        let key = std::ptr::from_ref(x);
        if !seen.insert(key) {
            return true;
        }
        let result = match x {
            Expr::Ident(n) => self.params.get(n.name.as_str()).map_or_else(
                || !matches!(n.name.as_str(), "any" | "error"),
                |constraint| self.comparable(s, constraint, seen),
            ),
            Expr::Star { .. } | Expr::ChanType { .. } => true,
            Expr::ArrayType {
                elt, len: Some(_), ..
            }
            | Expr::Unary {
                op: token::Token::Tilde,
                x: elt,
                ..
            } => self.comparable(s, elt, seen),
            Expr::StructType { fields, .. } => fields
                .list
                .iter()
                .all(|f| f.typ.as_ref().is_some_and(|t| self.comparable(s, t, seen))),
            Expr::Binary {
                x,
                op: token::Token::Or,
                y,
                ..
            } => self.comparable(s, x, seen) && self.comparable(s, y, seen),
            Expr::InterfaceType { methods, .. } => methods.list.iter().any(|f| {
                f.names.is_empty() && f.typ.as_ref().is_some_and(|t| self.comparable(s, t, seen))
            }),
            _ => false,
        };
        seen.remove(&key);
        result
    }

    fn typ(&mut self, s: Scope<'a>, x: &'a Expr) -> Option<String> {
        if let Some((pkg, name)) = s.named(self.e, x) {
            if let Some((file, expr, true)) = pkg.decl(name) {
                let key = (pkg.import_path.as_str(), name);
                if !self.aliases.insert(key) {
                    return None;
                }
                let result = self.typ(Scope { pkg, file }, expr);
                self.aliases.remove(&key);
                return result;
            }
            match (pkg.import_path.as_str(), name) {
                ("unsafe", "Pointer") => return Some("uint64".into()),
                ("time", "Duration") | ("math/big", "Int") => return Some("int".into()),
                ("cuelang.org/go/cue", "Value") => return Some("_".into()),
                ("time", "Time") => {}
                _ if pkg.standard => return Some(self.e.encoding(pkg, name).unwrap_or("_").into()),
                _ => {}
            }
            let local = pkg.import_path == self.pkg.import_path;
            if self.excluded(pkg, name) || (!local && !exported(name)) {
                return Some("_".into());
            }
            if local {
                return Some(def(name));
            }
            let alias = self
                .source
                .unwrap_or(s.file)
                .import_alias(&pkg.import_path)
                .unwrap_or(&pkg.name);
            let alias = self
                .imports
                .entry(pkg.import_path.clone())
                .or_insert_with(|| alias.to_owned());
            return Some(format!(
                "{alias}.{}{name}",
                if pkg.standard { "" } else { "#" }
            ));
        }
        match x {
            Expr::Ident(n) if self.params.contains_key(n.name.as_str()) => {
                let t = self.params.remove(n.name.as_str())?;
                let v = if self.comparable(s, t, &mut BTreeSet::new()) {
                    self.typ(s, t)
                } else {
                    Some("_".into())
                };
                self.params.insert(&n.name, t);
                v
            }
            Expr::Binary {
                x,
                op: token::Token::Or,
                y,
                ..
            } => Some(format!("{} | {}", self.typ(s, x)?, self.typ(s, y)?)),
            Expr::Ident(n) => Some(
                match n.name.as_str() {
                    "byte" => "uint8",
                    "uintptr" => "uint64",
                    "complex64" | "complex128" | "error" | "any" | "comparable" => "_",
                    n => n,
                }
                .into(),
            ),
            Expr::Star { x, .. }
            | Expr::Paren { x, .. }
            | Expr::Unary {
                x,
                op: token::Token::Tilde,
                ..
            } => self.typ(s, x),
            Expr::StructType { fields, .. } => self.structure(s, fields, false),
            Expr::ArrayType { elt, len, .. } => {
                let count = if let Some(n) = len {
                    Some(self.array_bound(s, n, 0, &mut BTreeSet::new(), false)?)
                } else {
                    None
                };
                if basic(elt) == Some("byte") {
                    return Some("bytes".into());
                }
                let elem = self.typ(s, elt)?;
                Some(if let Some(n) = count {
                    format!("{n} * [{elem}]")
                } else {
                    format!("[...{elem}]")
                })
            }
            Expr::MapType { value, .. } => {
                let mut elem = self.typ(s, value)?;
                if deref(value).1 && !self.kubernetes {
                    elem = format!("null | {elem}");
                }
                Some(format!("{{[string]: {elem}}}"))
            }
            Expr::InterfaceType { methods, .. } => {
                if !self.comparable(s, x, &mut BTreeSet::new()) {
                    return Some("_".into());
                }
                let mut terms = Vec::new();
                for f in &methods.list {
                    if f.names.is_empty()
                        && let Some(t) = &f.typ
                        && let Some(v) = self.typ(s, t)
                    {
                        terms.push(v);
                    }
                }
                Some(if terms.is_empty() {
                    "_".into()
                } else {
                    terms.join(" | ")
                })
            }
            _ => None,
        }
    }

    fn codec(&self, fields: &FieldList) -> &'a str {
        self.e
            .codecs
            .iter()
            .copied()
            .find(|c| {
                fields
                    .list
                    .iter()
                    .any(|f| tags::parse(f).contains_key(tags::key(c)))
            })
            .unwrap_or(self.e.codecs[0])
    }

    fn structure(
        &mut self,
        s: Scope<'a>,
        fields: &'a FieldList,
        definition: bool,
    ) -> Option<String> {
        let codec = self.codec(fields);
        let mut rows = Vec::new();
        // A named embed is a declaration even when it promotes zero
        // fields. Retain the source order and the range each field contributes.
        let mut groups = Vec::new();
        let mut parents = vec![fields];
        for f in &fields.list {
            let start = rows.len();
            let embed = self.collect(s, f, codec, &mut parents, false, &mut rows);
            groups.push((embed, start..rows.len()));
        }
        // Select the shallowest fields of each name, preferring a single tagged field.
        let mut winners = BTreeMap::new();
        for (i, row) in rows.iter().enumerate() {
            let rank = (row.depth, !row.tagged);
            winners
                .entry(row.name.clone())
                .and_modify(|(prev, winner)| {
                    if rank < *prev {
                        *prev = rank;
                        *winner = Some(i);
                    } else if rank == *prev {
                        *winner = None;
                    }
                })
                .or_insert((rank, Some(i)));
        }
        let mut out = Vec::new();
        let mut own_methods = BTreeMap::new();
        if !definition {
            for f in &fields.list {
                if f.names.is_empty()
                    && let Some(base) = &f.typ
                    && let Some((pkg, n)) = s.named(self.e, deref(base).0)
                {
                    for m in self.e.methods(pkg, n) {
                        own_methods
                            .entry(m)
                            .and_modify(|v| *v = false)
                            .or_insert(true);
                    }
                }
            }
        }
        let own = own_methods.values().any(|v| *v);
        let mut embedded = false;
        for (embed, indices) in groups {
            if let Some(expr) = embed
                && let Some((pkg, name)) = s.named(self.e, expr)
                && !self.excluded(pkg, name)
                && (pkg.import_path == self.pkg.import_path || exported(name))
                && (own || self.e.encoding(pkg, name).is_none())
                && self.supported(s, expr, codec, &mut BTreeSet::new())
                && indices.clone().all(|i| {
                    let name = &rows[i].name;
                    !name.is_empty() && winners[name].1 == Some(i)
                })
            {
                let mut reference = self.typ(s, expr)?;
                if cuecue_syntax::version::is_stable("explicitopen", self.e.cfg.version)
                    && reference
                        .rsplit('.')
                        .next()
                        .is_some_and(crate::astutil::is_def)
                {
                    reference.push_str("...");
                }
                if !out.is_empty() {
                    reference.insert(0, '\n');
                }
                out.push(reference);
                embedded = true;
                continue;
            }
            for i in indices {
                let row = &rows[i];
                if winners[&row.name].1 != Some(i)
                    || !self.supported(row.scope, row.expr, codec, &mut BTreeSet::new())
                {
                    continue;
                }
                if row.name.is_empty() {
                    let (scope, t) = row.scope.underlying(self.e, deref(row.expr).0);
                    if let Expr::MapType { value, .. } = t {
                        let mut names = winners
                            .iter()
                            .filter(|(k, (_, j))| !k.is_empty() && j.is_some())
                            .map(|(k, _)| format!("!={}", quote(k)))
                            .collect::<Vec<_>>()
                            .join(" & ");
                        if names.is_empty() {
                            names = "string".into();
                        }
                        out.push(format!("[{names}]: {}", self.typ(scope, value)?));
                    } else {
                        out.push("...".into());
                    }
                    continue;
                }
                if let Some(field) = self.field(row, codec) {
                    out.push(field);
                }
            }
        }
        if definition && out.len() == 1 && !embedded && !out[0].starts_with('\n') && out[0] != "..."
        {
            return out.pop();
        }
        Some(match out.len() {
            0 => "{}".into(),
            1 if !out[0].contains('\n') => format!("{{{}}}", out[0]),
            _ => format!("{{\n{}\n}}", out.join("\n")),
        })
    }

    fn collect(
        &self,
        s: Scope<'a>,
        f: &'a crate::go::ast::Field,
        codec: &'a str,
        parents: &mut Vec<&'a FieldList>,
        nilable: bool,
        rows: &mut Vec<Row<'a>>,
    ) -> Option<&'a Expr> {
        let expr = f.typ.as_ref()?;
        let tags = tags::parse(f);
        let opts = tags.get(tags::key(codec)).map_or("", String::as_str);
        let label = opts.split(',').next().unwrap_or_default();
        if label == "-" {
            return None;
        }
        let (base, pointer) = deref(expr);
        let (scope, typ) = s.underlying(self.e, base);
        let anonymous = f.names.is_empty();
        let embedded = if codec == "yaml" {
            anonymous && option(opts, "inline")
        } else {
            label.is_empty() && (anonymous || option(opts, "embed"))
        };
        if embedded && let Expr::StructType { fields: inner, .. } = typ {
            if parents.iter().any(|p| std::ptr::eq(*p, inner)) {
                return None;
            }
            parents.push(inner);
            for child in &inner.list {
                self.collect(scope, child, codec, parents, nilable || pointer, rows);
            }
            parents.pop();
            return (!pointer && self.codec(inner) == codec).then_some(base);
        }
        let fallback = embedded
            && (codec == "yaml" || option(opts, "embed"))
            && (matches!(typ, Expr::MapType { .. }) || is_jsontext(s, self.e, base));
        for i in 0..f.names.len().max(1) {
            let original = f.names.get(i).map_or_else(
                || s.file.text(base).rsplit('.').next().unwrap_or_default(),
                |n| &n.name,
            );
            if !exported(original) {
                continue;
            }
            let name = if fallback {
                ""
            } else if label.is_empty() {
                original
            } else {
                label
            };
            rows.push(Row {
                scope: s,
                depth: parents.len() - 1,
                nilable,
                expr,
                original,
                name: name.to_owned(),
                tagged: !label.is_empty(),
                tags: tags.clone(),
                doc: if s.pkg.import_path == self.pkg.import_path {
                    s.file.doc(f.doc)
                } else {
                    String::new()
                },
            });
        }
        None
    }

    fn field(&mut self, r: &Row<'a>, codec: &str) -> Option<String> {
        let tag = r.tags.get(tags::key(codec)).map_or("", String::as_str);
        let flag = |name: &str| {
            r.doc
                .lines()
                .any(|l| l.trim_start_matches('/').trim().split('=').next() == Some(name))
        };
        let required = flag("+required");
        if required && flag("+optional") {
            return None;
        }
        let (base, pointer) = deref(r.expr);
        let (_, t) = r.scope.underlying(self.e, base);
        let b = basic(t).unwrap_or_default();
        let numeric = numeric(b);
        let custom = r
            .scope
            .named(self.e, base)
            .and_then(|(p, n)| self.e.encoding(p, n))
            .is_some();
        let omit_empty = codec != "jsonv2" || custom || pointer || !(numeric || b == "bool");
        let optional = r.nilable
            || !required
                && (pointer
                    || flag("+optional")
                    || option(tag, "omitzero")
                    || option(tag, "omitempty") && omit_empty);
        let nullable =
            flag("+nullable") || (!required && pointer && codec != "toml" && !self.kubernetes);
        let stringify = option(tag, "string")
            && !custom
            && match codec {
                "json" => numeric || matches!(b, "string" | "bool"),
                "jsonv2" => numeric,
                _ => false,
            };
        let mut value = if stringify {
            "string".into()
        } else {
            self.typ(r.scope, r.expr)?
        };
        if nullable {
            value = format!("null | {value}");
        }
        let mut out = String::new();
        if !r.doc.is_empty() {
            out.push('\n');
            out.push_str(&r.doc);
        }
        if cuecue_syntax::literal::label_needs_quoting(&r.name) {
            out.push_str(&quote(&r.name));
        } else {
            out.push_str(&r.name);
        }
        if optional {
            out.push('?');
        }
        let _ = write!(out, ": {value}");
        if let Some(cue) = r.tags.get("cue").filter(|c| !c.is_empty()) {
            let src = format!("x: ({cue})");
            let parsed = cuecue_syntax::parse_file_with(
                &src,
                cuecue_syntax::FileId(0),
                &cuecue_syntax::ParseOptions::default().with_version(self.e.cfg.version),
            );
            if parsed.is_ok() && parsed.ast.file.decls.len == 1 {
                let _ = write!(out, " & {cue}");
            }
        }
        let source = self.source.unwrap_or(r.scope.file);
        let pkg = self.pkg;
        let e = self.e;
        let go_name = tags::qualified_name(
            r.scope.file,
            r.expr,
            &mut |n| {
                self.array_bound(r.scope, n, 0, &mut BTreeSet::new(), false)
                    .map_or_else(String::new, |v| v.to_string())
            },
            &|x| {
                let (owner, n) = r.scope.named(e, x)?;
                if owner.import_path == pkg.import_path {
                    return Some(n.to_owned());
                }
                let path = &owner.import_path;
                // go/types uses resolved package paths, whereas get_go builds
                // the qualifier table from import literals before vendoring.
                let prefix = if pkg
                    .import_map
                    .iter()
                    .any(|(raw, p)| raw != path && p == path)
                {
                    path.as_str()
                } else {
                    source.import_alias(path).unwrap_or(path)
                };
                Some(format!("{prefix}.{n}"))
            },
        );
        tags::attributes(&mut out, &r.tags, &r.name, r.original, &go_name, &value);
        Some(out)
    }
}

fn option(tag: &str, name: &str) -> bool {
    tag.split(',').skip(1).any(|s| s == name)
}

struct Row<'a> {
    scope: Scope<'a>,
    expr: &'a Expr,
    depth: usize,
    nilable: bool,
    original: &'a str,
    name: String,
    tagged: bool,
    tags: tags::Tags,
    doc: String,
}
fn numeric(b: &str) -> bool {
    matches!(
        b,
        "int"
            | "int8"
            | "int16"
            | "int32"
            | "int64"
            | "uint"
            | "uint8"
            | "uint16"
            | "uint32"
            | "uint64"
            | "byte"
            | "rune"
            | "uintptr"
            | "float32"
            | "float64"
    )
}

fn is_jsontext<'a>(s: Scope<'a>, e: &'a Extractor<'_>, base: &'a Expr) -> bool {
    s.named(e, base)
        .is_some_and(|(p, n)| p.import_path == "encoding/json/jsontext" && n == "Value")
}

// go/types tests the declaration's named type before looking at its RHS.
fn standard_support(pkg: &Package, name: &str, codec: &str) -> Option<bool> {
    match (pkg.import_path.as_str(), name) {
        ("unsafe", "Pointer")
        | ("math/big", "Int" | "Float")
        | ("time", "Time" | "Location" | "Month" | "Weekday") => Some(true),
        ("time", "Duration") => Some(codec != "jsonv2"),
        ("time", _) => Some(false),
        _ => None,
    }
}

impl<'a> Writer<'a> {
    // An interface used as a map key must have the empty method set and
    // no type restrictions. Embedded empty interfaces preserve that property.
    fn empty_interface(&self, s: Scope<'a>, x: &'a Expr) -> bool {
        match x.unparen() {
            Expr::Ident(n) => n.name == "any",
            Expr::InterfaceType { methods, .. } => methods.list.iter().all(|f| {
                f.names.is_empty()
                    && f.typ.as_ref().is_some_and(|typ| {
                        let (owner, k) = s.underlying(self.e, typ);
                        self.empty_interface(owner, k)
                    })
            }),
            _ => false,
        }
    }

    fn supported_decl(
        &self,
        s: Scope<'a>,
        name: &str,
        typ: &'a Expr,
        alias: bool,
        codec: &str,
        stack: &mut BTreeSet<(&'a str, &'a str)>,
    ) -> bool {
        // A definition inherits the underlying representation, not the
        // encoding methods or standard-library policy of the RHS name.
        if !alias && let Some(supported) = standard_support(s.pkg, name, codec) {
            return supported;
        }
        let (owner, body) = s.underlying(self.e, typ);
        self.supported(owner, body, codec, stack)
    }

    fn supported(
        &self,
        s: Scope<'a>,
        x: &'a Expr,
        codec: &str,
        stack: &mut BTreeSet<(&'a str, &'a str)>,
    ) -> bool {
        if let Some((pkg, n)) = s.named(self.e, x) {
            if self.e.encoding(pkg, n).is_some() {
                return true;
            }
            let Some((file, expr, alias)) = pkg.decl(n) else {
                return standard_support(pkg, n, codec).unwrap_or(false);
            };
            let key = (pkg.import_path.as_str(), n);
            if !stack.insert(key) {
                return true;
            }
            let valid = self.supported_decl(Scope { pkg, file }, n, expr, alias, codec, stack);
            stack.remove(&key);
            return valid;
        }
        match x {
            Expr::Star { x, .. } | Expr::Paren { x, .. } | Expr::ArrayType { elt: x, .. } => {
                self.supported(s, x, codec, stack)
            }
            Expr::StructType { fields, .. } => {
                let codec = self.codec(fields);
                if codec == "jsonv2" && !self.valid_json_v2(s, fields) {
                    return false;
                }
                fields.list.is_empty()
                    || fields.list.iter().any(|f| {
                        f.typ.as_ref().is_some_and(|t| {
                            let visible = if f.names.is_empty() {
                                exported(
                                    s.file
                                        .text(deref(t).0)
                                        .rsplit('.')
                                        .next()
                                        .unwrap_or_default(),
                                )
                            } else {
                                f.names.iter().any(|n| exported(&n.name))
                            };
                            visible && self.supported(s, t, codec, stack)
                        })
                    })
            }
            Expr::MapType { key, value, .. } => {
                let (owner, k) = s.underlying(self.e, key);
                let admissible = self.empty_interface(owner, k)
                    || basic(k.unparen()).is_some_and(|n| numeric(n) || n == "string")
                    || s.named(self.e, key).is_some_and(|(p, n)| {
                        self.e.methods(p, n).iter().any(|m| m.ends_with("Text"))
                    });
                admissible
                    && self.supported(s, key, codec, stack)
                    && self.supported(s, value, codec, stack)
            }
            Expr::Ident(_)
            | Expr::InterfaceType { .. }
            | Expr::Binary { .. }
            | Expr::Unary { .. } => true,
            _ => false,
        }
    }

    fn valid_json_v2(&self, s: Scope<'a>, fields: &'a FieldList) -> bool {
        let mut names = BTreeSet::new();
        let mut fallback = false;
        let mut has_field = fields.list.is_empty();
        for f in &fields.list {
            let Some(t) = &f.typ else { continue };
            let tags = tags::parse(f);
            let tag = tags.get("json").map_or("", String::as_str);
            has_field |= tags.contains_key("json");
            if tag == "-" {
                continue;
            }
            if tag.ends_with(',') {
                return false;
            }
            let (label, opts) = tag.split_once(',').unwrap_or((tag, ""));
            for opt in opts.split(',') {
                if matches!(
                    opt,
                    "" | "omitzero"
                        | "omitempty"
                        | "case:ignore"
                        | "case:strict"
                        | "string"
                        | "embed"
                ) {
                    continue;
                }
                let key = opt.split(':').next().unwrap_or_default();
                if ["omitzero", "omitempty", "case", "embed", "format", "string"]
                    .iter()
                    .any(|k| k.eq_ignore_ascii_case(key))
                {
                    return false;
                }
            }
            let embed = option(tag, "embed");
            if embed && tag != ",embed" {
                return false;
            }
            let base = deref(t).0;
            let (owner, typ) = s.underlying(self.e, base);
            let custom = s
                .named(self.e, base)
                .is_some_and(|(p, n)| self.e.encoding(p, n).is_some());
            if option(tag, "string") && !custom && !basic(typ).is_some_and(numeric) {
                return false;
            }
            for i in 0..f.names.len().max(1) {
                let field = f.names.get(i).map_or_else(
                    || s.file.text(base).rsplit('.').next().unwrap_or_default(),
                    |n| &n.name,
                );
                if !exported(field) {
                    if tags.contains_key("json") {
                        return false;
                    }
                    if !f.names.is_empty() {
                        continue;
                    }
                }
                has_field = true;
                if embed || f.names.is_empty() && label.is_empty() {
                    if custom {
                        return false;
                    }
                    if !matches!(typ, Expr::StructType { .. }) {
                        if !embed || fallback {
                            return false;
                        }
                        fallback = matches!(typ,Expr::MapType{key,..} if basic(owner.underlying(self.e,key).1)==Some("string"))
                            || is_jsontext(s, self.e, base);
                        if !fallback {
                            return false;
                        }
                    }
                } else if !names.insert(if label.is_empty() { field } else { label }.to_owned()) {
                    return false;
                }
            }
        }
        has_field
    }
}

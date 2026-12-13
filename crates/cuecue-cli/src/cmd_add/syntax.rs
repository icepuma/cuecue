//! The parsed files visible to a template through build.Instance.Files.
use cuecue_format::{Node, NodeId, Pos, RelPos};
use cuecue_load::{File, Instance};
use cuecue_stdlib::template::{Argument, Data, Method, Object, Parameter};
use cuecue_syntax::DiagnosticOrigin;
use cuecue_syntax::version::{FileExperiments, LATEST, is_stable};
use cuecue_tools::{
    SourceFile,
    astinternal::{Nodes, Val, go_type, start_pos},
    astutil::{self, end_pos},
};

use super::{Env, instance::slice};
use std::collections::{BTreeMap, HashMap, HashSet};

/// Instance.AddFile parses comments and resolves names in this file. Import
/// checking and linking to other files belong to Instance.Complete.
pub(super) fn added(
    filename: &str,
    src: &str,
    lang: &str,
    references: &mut Table,
) -> Result<Data, Data> {
    // parser.Version("") selects the current language version.
    let version = if lang.is_empty() { LATEST } else { lang };
    let f = File::parse(filename.into(), src.into(), Some(version.to_owned()));
    let file = TokenFile::added(filename, &f);
    if !f.parsed.diagnostics.is_empty() {
        return Err(parse_errors(&f, &file));
    }
    let (source, unresolved) = SourceFile::from_ast(&f.parsed.ast, src);
    Ok(View::new(filename, file, &source, unresolved, references).build(None))
}

pub(super) fn parse_errors(f: &File, file: &TokenFile) -> Data {
    super::instance::errors(parse_diagnostics(f, file))
}

pub(super) fn parse_diagnostics(f: &File, file: &TokenFile) -> Vec<Data> {
    // ParseFile sanitizes diagnostics before returning them. Scanner errors
    // have absolute positions only. Parser errors use the token's layout.
    let mut diagnostics: Vec<_> = f
        .parsed
        .diagnostics
        .iter()
        .zip(&f.parsed.diagnostic_origins)
        .collect();
    diagnostics.sort_by_key(|(d, _)| (d.span.start, &d.message));
    diagnostics.dedup_by_key(|(d, _)| (d.span.start, &d.message));
    diagnostics
        .into_iter()
        .map(|(d, origin)| {
            let offset = d.span.start;
            let index = (i64::from(offset) + 1) << SHIFT;
            let scanned = |comma| {
                let rel = cuecue_syntax::RelPos::of(&f.src, offset);
                file.position(Pos::scanned(offset, rel.into(), comma))
            };
            let pos = match origin {
                DiagnosticOrigin::Scanner => token_pos(file.0.clone(), index),
                DiagnosticOrigin::InsertedComma => {
                    token_pos(file.0.clone(), index | RelPos::Elided as i64)
                }
                DiagnosticOrigin::Token { has_comma } => scanned(*has_comma),
                DiagnosticOrigin::Experiments(cause) => {
                    return experiment_error(&d.message, scanned(false), cause);
                }
            };
            file_error(&d.message, pos)
        })
        .collect()
}

/// Resolve file-local names first. Package fields can refer to values in another file.
/// The table indices remain valid across files, even for mutual references.
pub(super) fn package(
    env: &Env,
    inst: &Instance,
    references: &mut Table,
    imports: &mut BTreeMap<String, Vec<Data>>,
) -> (Vec<Data>, Data) {
    let mut files = Vec::new();
    for f in &inst.files {
        let (source, unresolved) = SourceFile::from_ast(&f.parsed.ast, &f.src);
        let filename = env.root.join(&f.path).display().to_string();
        let file = TokenFile::new(&filename, f);
        files.push(View::new(&filename, file, &source, unresolved, references).build(Some(inst)));
    }
    let errors = references.resolve(&files, imports);
    (files, errors)
}

/// References stay valid when another file is added. Only Complete publishes
/// cross-file links and import errors. `AddSyntax` can reuse the same file.
#[derive(Default)]
pub(super) struct Table {
    pub(super) values: Vec<Data>,
    scopes: HashMap<usize, FileScope>,
}

#[derive(Default)]
struct FileScope {
    fields: HashMap<String, usize>,
    imports: BTreeMap<String, Vec<Data>>,
    errors: Vec<Data>,
    links: HashMap<NodeId, usize>,
    pending: Vec<NodeId>,
    slots: HashMap<NodeId, usize>,
    base: usize,
}

impl FileScope {
    fn index(&self, id: NodeId) -> usize {
        self.base + id.0 as usize
    }
}

impl Table {
    fn slot(&mut self, value: Data) -> usize {
        let index = self.values.len();
        self.values.push(value);
        index
    }

    pub(super) fn resolve(
        &mut self,
        files: &[Data],
        imports: &mut BTreeMap<String, Vec<Data>>,
    ) -> Data {
        let mut fields = HashMap::new();
        let mut indices = Vec::new();
        for file in files {
            let Data::Object(o) = file else {
                unreachable!()
            };
            let index = o
                .methods
                .iter()
                .find_map(|(name, m)| match m {
                    Method::Reference(i) if *name == "Unresolved" => Some(*i),
                    _ => None,
                })
                .expect("ast.File.Unresolved");
            fields.extend(
                self.scopes[&index]
                    .fields
                    .iter()
                    .map(|(k, v)| (k.as_str(), *v)),
            );
            indices.push(index);
        }
        let mut errors = Vec::new();
        for (file, index) in files.iter().zip(indices) {
            let scope = &self.scopes[&index];
            for (id, positions) in &scope.imports {
                imports
                    .entry(id.clone())
                    .or_default()
                    .extend_from_slice(positions);
            }
            errors.extend_from_slice(&scope.errors);
            let mut unresolved = Vec::new();
            for &id in &scope.pending {
                let slot = scope.slots[&id];
                let ident = &self.values[scope.index(id)];
                let Data::Object(o) = ident else {
                    unreachable!("unresolved identifier")
                };
                let name = super::instance::string(o, "Name");
                if let Some(&target) = fields.get(name) {
                    self.values[slot] = self.values[target].clone();
                    self.values[slot + 1] = file.clone();
                } else if let Some(&target) = scope.links.get(&id) {
                    self.values[slot] = self.values[target].clone();
                } else {
                    unresolved.push(ident.clone());
                }
            }
            self.values[index] = slice("[]*ast.Ident", unresolved);
        }
        super::instance::errors(errors)
    }
}

fn file_error(message: &str, pos: Data) -> Data {
    super::instance::error_object("*errors.posError", message, pos).into()
}

fn experiment_error(message: &str, pos: Data, cause: &str) -> Data {
    // The parser wraps errors.Join from experiment selection.
    let mut joined = Object::new("*errors.joinError");
    joined.display = Some(cause.to_owned());
    let items = cause
        .lines()
        .map(|msg| super::instance::error_object("*errors.errorString", msg, no_pos()).into())
        .collect();
    joined.methods = vec![
        ("Error", Method::Getter(Data::String(cause.into()))),
        ("Unwrap", Method::Getter(slice("[]error", items))),
    ];
    let mut error = super::instance::error_object("*errors.wrapped", message, pos);
    let cause = Data::from(joined);
    error.methods.extend([
        ("Unwrap", Method::Getter(cause.clone())),
        ("Cause", Method::Getter(cause)),
    ]);
    error.into()
}

fn declarations<'a>(f: &'a SourceFile<'_>) -> impl Iterator<Item = (&'a str, NodeId, NodeId)> {
    f.decls().iter().filter_map(|&id| {
        let Node::Field(field) = f.tree.node(id) else {
            return None;
        };
        Some((
            astutil::ident_name(&f.tree, field.label?)?,
            id,
            field.value?,
        ))
    })
}

struct View<'a> {
    filename: &'a str,
    source: &'a SourceFile<'a>,
    file: TokenFile,
    positions: HashMap<Pos, Data>,
    nodes: Nodes<'a, 'a>,
    scope: FileScope,
    unresolved_slot: usize,
    references: &'a mut Table,
}

impl<'a> View<'a> {
    fn new(
        filename: &'a str,
        file: TokenFile,
        source: &'a SourceFile<'a>,
        unresolved: Vec<NodeId>,
        references: &'a mut Table,
    ) -> Self {
        let unresolved_slot = references.slot(Data::Null);
        let base = references.values.len();
        references
            .values
            .resize(base + source.tree.len(), Data::Null);
        // Keep adjacent Node and Scope slots for each identifier. Reserved
        // slots allow a template to retain an identifier across Complete.
        let slots = unresolved
            .iter()
            .map(|&id| {
                let slot = references.slot(Data::Null);
                references.slot(Data::Null);
                (id, slot)
            })
            .collect();
        Self {
            filename,
            source,
            file,
            positions: HashMap::new(),
            nodes: Nodes::new(&source.tree, &source.refs, filename),
            references,
            unresolved_slot,
            scope: FileScope {
                base,
                pending: unresolved,
                slots,
                ..FileScope::default()
            },
        }
    }

    fn build(mut self, inst: Option<&Instance>) -> Data {
        self.collect_imports(inst);
        if !self.source.package_name().is_empty() {
            for (name, _, value) in declarations(self.source) {
                self.scope
                    .fields
                    .insert(name.to_owned(), self.scope.index(value));
            }
        }
        let root = self.node(self.source.root);
        self.references
            .scopes
            .insert(self.unresolved_slot, self.scope);
        root
    }

    /// Collect the file-local import bindings for build.Instance.resolveFile.
    fn collect_imports(&mut self, inst: Option<&Instance>) {
        let f = self.source;
        let t = &f.tree;
        let mut declared: HashMap<_, _> = declarations(f)
            .map(|(name, id, _)| (name.to_owned(), id))
            .collect();
        let mut used: HashSet<_> = f.refs.targets().collect();
        let mut unused = Vec::new();
        for spec in astutil::import_specs(t, f.root) {
            let Some(info) = astutil::parse_import_spec(t, spec) else {
                continue;
            };
            let Node::ImportSpec { name, path } = t.node(spec) else {
                continue;
            };
            let Node::BasicLit { value, .. } = t.node(*path) else {
                continue;
            };
            let ident = if name.is_none() {
                inst.into_iter()
                    .flat_map(|i| &i.imports)
                    .find(|(p, _)| p == &info.id)
                    .map_or(info.ident, |(_, i)| i.package.clone())
            } else {
                info.ident
            };
            let pos = self.position(start_pos(t, spec));
            self.scope
                .imports
                .entry(info.id)
                .or_default()
                .push(pos.clone());
            if let Some(&prev) = declared.get(&ident) {
                self.scope.errors.push(file_error(
                    &format!(
                        "{ident} redeclared as imported package name\n\tprevious declaration at {}",
                        self.nodes.position(start_pos(t, prev))
                    ),
                    pos,
                ));
                continue;
            }
            declared.insert(ident.clone(), spec);
            for &id in &self.scope.pending {
                if astutil::ident_name(t, id) == Some(&ident) {
                    self.scope.links.insert(id, self.scope.index(spec));
                    used.insert(spec);
                }
            }
            if !used.contains(&spec) {
                let mut msg = format!("imported and not used: {}", t.text(*value));
                if name.is_some() {
                    msg.push_str(" as ");
                    msg.push_str(&ident);
                }
                unused.push(file_error(&msg, pos));
            }
        }
        self.scope.errors.extend(unused);
    }

    fn position(&mut self, p: Pos) -> Data {
        // A field and its label, for example, start at the same token.
        self.positions
            .entry(p)
            .or_insert_with(|| self.file.position(p))
            .clone()
    }

    fn node(&mut self, id: NodeId) -> Data {
        let t = &self.source.tree;
        let mut node = Object::new(go_type(t.node(id)));
        // ast.File.Pos creates a one-byte token.File for an empty named file.
        let pos = if id == self.source.root
            && self.source.decls().is_empty()
            && !self.filename.is_empty()
        {
            token_pos(TokenFile::empty(self.filename).0, 1 << SHIFT)
        } else {
            self.position(start_pos(t, id))
        };
        node.methods = vec![
            ("Pos", Method::Getter(pos)),
            ("End", Method::Getter(self.position(end_pos(t, id)))),
        ];
        let pending = self.scope.slots.get(&id).copied();
        for (key, v) in self.nodes.fields(id) {
            // Ident.Node is a non-owning edge, including for self references.
            if let Val::Ref(None) = v
                && let Some(index) = pending
            {
                node.methods.push((key, Method::Reference(index)));
            } else if let Val::Ref(Some(target)) = v {
                node.methods
                    .push((key, Method::Reference(self.scope.index(target))));
            } else {
                let field = match v {
                    Val::Int(n) if key == "Position" && node.name == "*ast.CommentGroup" => {
                        comment_position(n.into())
                    }
                    _ => self.value(v),
                };
                node.fields.push((key, field));
            }
        }
        let groups = t.comments(id).iter().map(|&g| self.node(g)).collect();
        bind_comments(&mut node, groups);
        match t.node(id) {
            Node::CommentGroup { list, .. } => {
                let mut lines = Vec::new();
                let mut blank = true;
                for c in list {
                    let line = t.text(c.text).strip_prefix("//").unwrap_or_default();
                    let line = line
                        .strip_prefix(' ')
                        .unwrap_or(line)
                        .trim_end_matches([' ', '\t', '\r', '\n']);
                    if !blank || !line.is_empty() {
                        lines.push(line);
                    }
                    blank = line.is_empty();
                }
                if !blank {
                    lines.push("");
                }
                node.methods
                    .push(("Text", Method::Getter(Data::String(lines.join("\n")))));
            }
            Node::File { .. } => {
                let unresolved = self
                    .scope
                    .pending
                    .iter()
                    .map(|id| self.references.values[self.scope.index(*id)].clone())
                    .collect();
                let index = self.unresolved_slot;
                self.references.values[index] = slice("[]*ast.Ident", unresolved);
                node.methods.push(("Unresolved", Method::Reference(index)));
                node.methods.push((
                    "PackageName",
                    Method::Getter(Data::String(self.source.package_name())),
                ));
            }
            Node::Ident { name, .. } => {
                if let Some(index) = pending {
                    node.methods.push(("Scope", Method::Reference(index + 1)));
                } else if let Some(scope) = self.source.refs.scope(id) {
                    node.methods
                        .push(("Scope", Method::Reference(self.scope.index(scope))));
                } else {
                    node.fields.push(("Scope", Data::Null));
                }
                let name = t.text(*name);
                node.display = Some(name.to_owned());
                node.methods
                    .push(("String", Method::Getter(Data::String(name.into()))));
            }
            _ => {}
        }
        let data = Data::from(node);
        self.references.values[self.scope.index(id)] = data.clone();
        data
    }

    fn value(&mut self, v: Val) -> Data {
        match v {
            Val::Node(id) | Val::Ref(id) => id.map_or(Data::Null, |id| self.node(id)),
            Val::Nodes(ty, _, ids) => slice(
                ty,
                ids.into_iter()
                    .map(|id| self.value(Val::Node(id)))
                    .collect(),
            ),
            Val::Comments(comments) => slice(
                "[]*ast.Comment",
                comments
                    .into_iter()
                    .map(|c| {
                        let mut comment = Object::new("*ast.Comment");
                        let text = self.source.tree.text(c.text);
                        let pos = self.position(c.slash);
                        let end = self.position(
                            c.slash
                                .offset_by(u32::try_from(text.len()).expect("comment span")),
                        );
                        comment.fields = vec![
                            ("Slash", pos.clone()),
                            ("Text", Data::String(text.to_owned())),
                        ];
                        comment.methods =
                            vec![("Pos", Method::Getter(pos)), ("End", Method::Getter(end))];
                        bind_comments(&mut comment, Vec::new());
                        comment.into()
                    })
                    .collect(),
            ),
            Val::Pos(p) => self.position(p),
            Val::Str(s) => Data::String(s),
            Val::Bool(b) => Data::Bool(b),
            Val::Int(n) => Data::Int(n.into()),
            Val::Tok(k) => Data::String(k.unwrap_or("ILLEGAL").into()),
        }
    }
}

fn comment_position(value: i64) -> Data {
    Object::named_integer("int8", value, comment_position).into()
}

fn bind_comments(node: &mut Object, groups: Vec<Data>) {
    let leaf = matches!(node.name, "*ast.Comment" | "*ast.CommentGroup");
    node.methods.push((
        "Comments",
        Method::Getter(Data::Slice(
            "[]*ast.CommentGroup",
            (!leaf).then_some(groups),
        )),
    ));
    node.methods.push(("AddComment", Method::Invalid(1, "")));
    if !leaf {
        node.methods.push(("SetComments", Method::Invalid(1, "")));
    }
}

/// All positions in one syntax tree refer to the same `token.File`. Store its
/// line table once, including for positions constructed by a template.
pub(super) struct TokenFile(Data);

impl TokenFile {
    pub(super) fn new(filename: &str, f: &File) -> Self {
        Self::from_file(filename, f, filename)
    }

    pub(super) fn added(filename: &str, f: &File) -> Self {
        // Instance.AddFile parses a named source without a filesystem location.
        Self::from_file(filename, f, "")
    }

    fn from_file(filename: &str, f: &File, location: &str) -> Self {
        let mut lines = vec![0];
        for (i, _) in f.src.match_indices('\n') {
            if i + 1 < f.src.len() {
                lines.push(file_index(i + 1));
            }
        }
        let exp = f.parsed.ast.experiments();
        let file = Self::object(
            filename,
            location,
            file_index(f.src.len()),
            lines,
            Some(&exp),
        );
        Self(file.into())
    }

    pub(super) fn empty(filename: &str) -> Self {
        Self(Self::object(filename, "", 1, vec![0], None).into())
    }

    fn object(
        filename: &str,
        location: &str,
        size: i64,
        lines: Vec<i64>,
        exp: Option<&FileExperiments>,
    ) -> Object {
        let mut file = Object::new("*token.File");
        file.fields.push(("experiments", experiments(exp)));
        file.methods = vec![
            ("Name", Method::Getter(Data::String(filename.into()))),
            ("Base", Method::Getter(Data::GoInt(1))),
            ("Size", Method::Getter(Data::GoInt(size))),
            (
                "LanguageVersion",
                Method::Getter(Data::String(
                    exp.map_or("", FileExperiments::language_version).into(),
                )),
            ),
            ("FSLoc", Method::Getter(super::instance::location(location))),
            ("Content", Method::Getter(Data::Slice("[]uint8", None))),
            ("Revision", Method::Getter(revision(0))),
        ];
        bind_file_methods(&mut file, lines);
        file
    }

    pub(super) fn position(&self, p: Pos) -> Data {
        if !p.is_valid() {
            return no_pos();
        }
        let file = if p.has_abs() {
            self.0.clone()
        } else {
            nil_file()
        };
        let index = p.offset().map_or(0, |off| i64::from(off) + 1);
        let bits = i64::from(p.rel() as u8)
            | if p.has_comma() { COMMA } else { 0 }
            | if p.is_scanned() { SCANNED } else { 0 };
        token_pos(file, (index << SHIFT) | bits)
    }
}

fn revision(value: i64) -> Data {
    Object::named_integer("int32", value, revision).into()
}

fn rel_value(arg: &Argument<'_>) -> i64 {
    match arg {
        Argument::Int(i) => *i,
        Argument::Object(o) => o.integer_value().expect("token.RelPos is an integer"),
        _ => unreachable!(),
    }
}

fn bind_file_methods(file: &mut Object, lines: Vec<i64>) {
    use std::sync::{Arc, RwLock};

    const POS: Parameter = Parameter::Type("token.Pos");
    const SINGLE: &[Parameter] = &[POS];
    const ADJUSTED: &[Parameter] = &[POS, Parameter::Type("bool")];
    // These methods have no result, which Go templates reject before invocation.
    for (name, count) in [
        ("AddLine", 1),
        ("MergeLine", 1),
        ("AddLineInfo", 3),
        ("SetLinesForContent", 1),
        ("SetContent", 1),
        ("SetRevision", 1),
        ("SetExperiments", 1),
        ("SetLayer", 2),
        ("SetFSLoc", 1),
    ] {
        file.methods.push((name, Method::Invalid(count, "")));
    }
    let size = integer(getter(file, "Size"));
    file.bind(
        "Pos",
        &[Parameter::Type("int"), Parameter::NamedInt("token.RelPos")],
        move |f, args| {
            let [Argument::Int(off), rel] = args else {
                unreachable!()
            };
            let bits = ((1 + (*off).clamp(0, size)) << SHIFT).wrapping_add(rel_value(rel));
            Ok(token_pos(Data::Object(f.clone()), bits))
        },
    );
    let lines = Arc::new(RwLock::new(lines));
    let table = lines.clone();
    file.bind("LineCount", &[], move |_, _| {
        let offsets = table.read().expect("token line table");
        Ok(Data::GoInt(file_index(offsets.len())))
    });
    let table = lines.clone();
    file.bind("Lines", &[], move |_, _| {
        let offsets = table.read().expect("token line table");
        Ok(slice(
            "[]int",
            offsets.iter().copied().map(Data::GoInt).collect(),
        ))
    });
    let table = lines.clone();
    file.bind("SetLines", &[Parameter::Type("[]int")], move |_, args| {
        let values = match args {
            [Argument::Slice(values)] => values.as_slice(),
            [Argument::Nil] => &[],
            _ => unreachable!(),
        };
        let offsets: Vec<_> = values.iter().map(integer).collect();
        if offsets.windows(2).any(|p| p[0] >= p[1]) || offsets.last().is_some_and(|&n| n >= size) {
            return Ok(Data::Bool(false));
        }
        *table.write().expect("token line table") = offsets;
        Ok(Data::Bool(true))
    });
    // File methods interpret the index in the receiver, even when the
    // supplied position came from a different file.
    for (name, params) in [
        ("Offset", SINGLE),
        ("Line", SINGLE),
        ("Position", SINGLE),
        ("PositionFor", ADJUSTED),
    ] {
        let table = lines.clone();
        file.bind(name, params, move |f, args| {
            let Argument::Object(p) = &args[0] else {
                unreachable!()
            };
            let offset = ((raw(p) >> SHIFT) - 1).clamp(0, size);
            if name == "Offset" {
                return Ok(Data::GoInt(offset));
            }
            // CUE has no line directives. Both adjustment modes unpack
            // the same line table (AddLineInfo has no return value).
            let valid = matches!(getter(p, "IsValid"), Data::Bool(true));
            let offsets = table.read().expect("token line table");
            let line = if valid {
                offsets.partition_point(|&start| start <= offset)
            } else {
                0
            };
            if name == "Line" {
                return Ok(Data::GoInt(file_index(line)));
            }
            let column = if line == 0 {
                0
            } else {
                offset - offsets[line - 1] + 1
            };
            let filename = match getter(f, "Name") {
                Data::String(s) if valid => s.as_str(),
                _ => "",
            };
            Ok(flat_position(filename, offset, file_index(line), column))
        });
    }
}

fn experiments(exp: Option<&FileExperiments>) -> Data {
    let mut obj = Object::new("cueexperiment.File");
    let version = exp.map_or("", FileExperiments::language_version);
    let names = exp.map_or(&[][..], FileExperiments::experiments);
    let enabled = |name| names.iter().any(|n| n.eq_ignore_ascii_case(name));
    obj.fields = vec![
        ("version", Data::String(version.into())),
        ("experiments", Data::String(names.join(","))),
        ("Testing", Data::Bool(enabled("testing"))),
        (
            "Accepted_",
            Data::Bool(enabled("accepted_") || (exp.is_some() && is_stable("accepted_", version))),
        ),
        ("StructCmp", Data::Bool(exp.is_some_and(|e| e.struct_cmp))),
        (
            "ExplicitOpen",
            Data::Bool(exp.is_some_and(|e| e.explicit_open)),
        ),
        ("AliasV2", Data::Bool(exp.is_some_and(|e| e.alias_v2))),
        ("Try", Data::Bool(exp.is_some_and(|e| e.try_))),
        ("ShortCircuit", Data::Bool(enabled("shortcircuit"))),
        ("Functions", Data::Bool(exp.is_some_and(|e| e.functions))),
        ("OpenLists", Data::Bool(exp.is_some_and(|e| e.open_lists))),
    ];
    obj.into()
}

fn nil_file() -> Data {
    static FILE: std::sync::LazyLock<Data> = std::sync::LazyLock::new(|| {
        let mut file = TokenFile::object("", "", 0, Vec::new(), None);
        file.nil = true;
        // A nil receiver still has methods. Go checks their signatures
        // before any attempt to dereference it.
        for (_, method) in &mut file.methods {
            let params = match method {
                Method::Getter(_) => &[][..],
                Method::Bound(params, _) => *params,
                _ => continue,
            };
            *method = Method::Call(params, |_, _| {
                Err("runtime error: invalid memory address or nil pointer dereference".into())
            });
        }
        file.into()
    });
    FILE.clone()
}

pub(super) fn no_pos() -> Data {
    static NO_POS: std::sync::LazyLock<Data> =
        std::sync::LazyLock::new(|| token_pos(nil_file(), 0));
    NO_POS.clone()
}

// Match cue/token/position.go. Pos.Add keeps an unclamped index so that a
// subsequent Add can bring it back into range. Only Offset and Position clamp.
const REL_MASK: i64 = 0xf;
const COMMA: i64 = 0x10;
const SCANNED: i64 = 0x20;
const SHIFT: u32 = 6;

fn getter<'a>(obj: &'a Object, name: &str) -> &'a Data {
    super::instance::getter(obj, name).unwrap_or(&Data::Null)
}

fn integer(d: &Data) -> i64 {
    match d {
        Data::GoInt(n) => *n,
        _ => 0,
    }
}

fn raw(p: &Object) -> i64 {
    p.field("offset").map_or(0, integer)
}

fn with_bits(p: &Object, mask: i64, bits: i64) -> Data {
    token_pos(getter(p, "File").clone(), (raw(p) & !mask) | bits)
}

fn with_flag(p: &Object, args: &[Argument<'_>], bit: i64) -> Data {
    let [Argument::Bool(on)] = args else {
        unreachable!()
    };
    with_bits(p, bit, if *on { bit } else { 0 })
}

pub(super) fn compare(a: &Object, args: &[Argument<'_>]) -> std::cmp::Ordering {
    fn key(p: &Object) -> (bool, bool, &str, i64) {
        let name = match getter(p, "Filename") {
            Data::String(s) => s.as_str(),
            _ => "",
        };
        (
            matches!(getter(p, "IsValid"), Data::Bool(false)),
            !std::path::Path::new(name).is_absolute(),
            name,
            integer(getter(p, "Offset")),
        )
    }
    let [Argument::Object(b)] = args else {
        unreachable!()
    };
    key(a).cmp(&key(b))
}

fn relative(value: i64) -> Data {
    let mut rel = Object::named_integer("token.RelPos", value, relative);
    let text = match value {
        0 => "invalid".into(),
        1 => "elided".into(),
        2 => "nospace".into(),
        3 => "blank".into(),
        4 => "newline".into(),
        5 => "section".into(),
        _ => format!("RelPos({value})"),
    };
    rel.display = Some(text.clone());
    rel.methods = vec![
        ("String", Method::Getter(Data::String(text))),
        (
            "Pos",
            Method::Call(&[], |o, _| {
                Ok(token_pos(
                    nil_file(),
                    o.integer_value().expect("token.RelPos is an integer"),
                ))
            }),
        ),
    ];
    rel.into()
}

fn flat_position(name: &str, offset: i64, line: i64, column: i64) -> Data {
    let text = match (name, line) {
        ("", 0) => "-".into(),
        (_, 0) => name.into(),
        ("", _) => format!("{line}:{column}"),
        _ => format!("{name}:{line}:{column}"),
    };
    let mut loc = Object::new("token.Position");
    loc.display = Some(text.clone());
    loc.fields = vec![
        ("Filename", Data::String(name.into())),
        ("Offset", Data::GoInt(offset)),
        ("Line", Data::GoInt(line)),
        ("Column", Data::GoInt(column)),
    ];
    // Position.IsValid is a pointer method. A Pos.Position result is not addressable.
    loc.methods
        .push(("String", Method::Getter(Data::String(text))));
    loc.into()
}

// Pos holds a file and an offset. Only Position snapshots the coordinates.
fn unpack(p: &std::sync::Arc<Object>) -> Data {
    let Data::Object(file) = getter(p, "File") else {
        unreachable!()
    };
    if file.nil {
        return flat_position("", 0, 0, 0);
    }
    for (name, method) in &file.methods {
        if *name == "Position"
            && let Method::Bound(_, f) = method
        {
            return f(file, &[Argument::Object(p)]).expect("token.File.Position");
        }
    }
    unreachable!("token.File has a Position method")
}

pub(super) fn pos_string(p: &std::sync::Arc<Object>) -> String {
    let Data::Object(loc) = unpack(p) else {
        unreachable!()
    };
    loc.display.clone().expect("token.Position has a display")
}

fn file_index(index: usize) -> i64 {
    i64::try_from(index).expect("a source slice fits in isize")
}

fn shifted(p: &Object, args: &[Argument<'_>]) -> Data {
    let [Argument::Int(n)] = args else {
        unreachable!()
    };
    let delta = if matches!(getter(p, "HasAbsPos"), Data::Bool(true)) {
        n << SHIFT
    } else {
        0
    };
    token_pos(getter(p, "File").clone(), raw(p).wrapping_add(delta))
}

fn token_pos(file: Data, bits: i64) -> Data {
    let Data::Object(f) = &file else {
        unreachable!()
    };
    let has_file = !f.nil;
    let offset = ((bits >> SHIFT) - 1).clamp(0, integer(getter(f, "Size")));
    let (filename, version) = if has_file {
        (
            getter(f, "Name").clone(),
            getter(f, "LanguageVersion").clone(),
        )
    } else {
        (Data::String(String::new()), Data::String(String::new()))
    };
    let rel = bits & REL_MASK;
    let mut pos = Object::new("token.Pos");
    pos.dynamic_display(pos_string);
    pos.fields = vec![("file", file.clone()), ("offset", Data::GoInt(bits))];
    pos.methods = vec![
        ("IsValid", Method::Getter(Data::Bool(has_file || bits != 0))),
        ("Offset", Method::Getter(Data::GoInt(offset))),
        ("Filename", Method::Getter(filename)),
        ("LanguageVersion", Method::Getter(version)),
        (
            "Experiment",
            Method::Getter(f.field("experiments").cloned().unwrap_or(Data::Null)),
        ),
        (
            "Priority",
            Method::Invalid(0, "second return value should be error; is bool"),
        ),
        ("File", Method::Getter(file)),
        ("HasRelPos", Method::Getter(Data::Bool(rel != 0))),
        ("HasAbsPos", Method::Getter(Data::Bool(has_file))),
        (
            "IsNewline",
            Method::Getter(Data::Bool(rel >= i64::from(RelPos::Newline as u8))),
        ),
        ("HasComma", Method::Getter(Data::Bool(bits & COMMA != 0))),
        ("Scanned", Method::Getter(Data::Bool(bits & SCANNED != 0))),
        (
            "RelPos",
            Method::Call(&[], |p, _| Ok(relative(raw(p) & REL_MASK))),
        ),
        (
            "WithRel",
            Method::Call(&[Parameter::NamedInt("token.RelPos")], |p, args| {
                Ok(with_bits(p, REL_MASK, rel_value(&args[0])))
            }),
        ),
        (
            "WithComma",
            Method::Call(&[Parameter::Type("bool")], |p, a| {
                Ok(with_flag(p, a, COMMA))
            }),
        ),
        (
            "WithScanned",
            Method::Call(&[Parameter::Type("bool")], |p, a| {
                Ok(with_flag(p, a, SCANNED))
            }),
        ),
        (
            "Add",
            Method::Call(&[Parameter::Type("int")], |p, a| Ok(shifted(p, a))),
        ),
        (
            "Compare",
            Method::Call(&[Parameter::Type("token.Pos")], |p, a| {
                Ok(Data::GoInt(compare(p, a) as i64))
            }),
        ),
        (
            "Before",
            Method::Call(&[Parameter::Type("token.Pos")], |p, a| {
                Ok(Data::Bool(compare(p, a).is_lt()))
            }),
        ),
    ];
    pos.bind("String", &[], |p, _| Ok(Data::String(pos_string(p))));
    pos.bind("Position", &[], |p, _| Ok(unpack(p)));
    for name in ["Line", "Column"] {
        pos.bind(name, &[], move |p, _| {
            let Data::Object(loc) = unpack(p) else {
                unreachable!()
            };
            Ok(loc.field(name).expect("position coordinate").clone())
        });
    }
    pos.into()
}

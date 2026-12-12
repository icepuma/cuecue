//! The parsed files visible to a template through build.Instance.Files.
use cuecue_format::{Node, NodeId, Pos, RelPos};
use cuecue_load::{File, Instance};
use cuecue_stdlib::template::{Argument, Data, Method, Object, Parameter};
use cuecue_syntax::version::{FileExperiments, is_stable};
use cuecue_tools::{
    SourceFile,
    astinternal::{Nodes, Val, go_type, start_pos},
    astutil::{self, end_pos},
};

use super::{Env, instance::slice};
use std::collections::{BTreeMap, HashMap, HashSet};

/// Resolve file-local names first. Package fields can refer to values in another file.
/// The table indices remain valid across files, even for mutual references.
pub(super) fn package(
    env: &Env,
    inst: &Instance,
    references: &mut Vec<Data>,
    imports: &mut BTreeMap<String, Vec<Data>>,
) -> (Vec<Data>, Data) {
    let mut fields = HashMap::new();
    let mut files = Vec::new();
    for f in &inst.files {
        let (source, unresolved) = SourceFile::from_ast(&f.parsed.ast, &f.src);
        let base = references.len();
        references.resize(base + source.tree.len(), Data::Null);
        if !source.package_name().is_empty() {
            for (name, _, value) in declarations(&source) {
                fields.insert(name.to_owned(), base + value.0 as usize);
            }
        }
        let filename = env.root.join(&f.path).display().to_string();
        let file = TokenFile::new(&filename, f);
        files.push((filename, file, source, base, unresolved));
    }
    let mut out = Vec::new();
    let mut errors = Vec::new();
    for (filename, file, source, base, unresolved) in files {
        let mut view = View {
            source: &source,
            file,
            positions: HashMap::new(),
            nodes: Nodes::new(&source.tree, &source.refs, &filename),
            base,
            references,
            links: HashMap::new(),
            unresolved,
        };
        view.resolve(inst, &fields, &mut errors, imports);
        out.push(view.node(source.root));
    }
    let err = if let Some((first, pos)) = errors.first() {
        let (kind, message) = if errors.len() == 1 {
            ("*errors.posError", first.clone())
        } else {
            (
                "errors.list",
                format!("{first} (and {} more errors)", errors.len() - 1),
            )
        };
        let mut e = super::instance::error_object(kind, &message, pos.clone());
        if errors.len() > 1 {
            let items = errors
                .into_iter()
                .map(|(msg, pos)| {
                    super::instance::error_object("*errors.posError", &msg, pos).into()
                })
                .collect();
            e.elements = Some(items);
            e.methods.push((
                "Unwrap",
                Method::Call(&[], |o, _| Ok(Data::Slice("[]error", o.elements.clone()))),
            ));
            e.methods.push(("Err", Method::Reference(references.len())));
            let result = e.into();
            references.push(Data::clone(&result));
            return (out, result);
        }
        e.into()
    } else {
        super::instance::nil_error()
    };
    (out, err)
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
    source: &'a SourceFile<'a>,
    file: TokenFile,
    positions: HashMap<Pos, Data>,
    nodes: Nodes<'a, 'a>,
    base: usize,
    links: HashMap<NodeId, usize>,
    unresolved: Vec<NodeId>,
    references: &'a mut Vec<Data>,
}

impl View<'_> {
    /// Go build.Instance.resolveFile.
    fn resolve(
        &mut self,
        inst: &Instance,
        fields: &HashMap<String, usize>,
        errors: &mut Vec<(String, Data)>,
        imports: &mut BTreeMap<String, Vec<Data>>,
    ) {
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
                inst.imports
                    .iter()
                    .find(|(p, _)| p == &info.id)
                    .map_or(info.ident, |(_, i)| i.package.clone())
            } else {
                info.ident
            };
            let pos = self.position(start_pos(t, spec));
            imports.entry(info.id).or_default().push(pos.clone());
            if let Some(&prev) = declared.get(&ident) {
                errors.push((
                    format!(
                        "{ident} redeclared as imported package name\n\tprevious declaration at {}",
                        self.nodes.position(start_pos(t, prev))
                    ),
                    pos,
                ));
                continue;
            }
            declared.insert(ident.clone(), spec);
            for &id in &self.unresolved {
                if astutil::ident_name(t, id) == Some(&ident) {
                    self.links.insert(id, self.base + spec.0 as usize);
                    used.insert(spec);
                }
            }
            if !used.contains(&spec) {
                let mut msg = format!("imported and not used: {}", t.text(*value));
                if name.is_some() {
                    msg.push_str(" as ");
                    msg.push_str(&ident);
                }
                unused.push((msg, pos));
            }
        }
        errors.extend(unused);
        self.unresolved.retain(|&id| {
            if let Some(&target) = astutil::ident_name(t, id).and_then(|name| fields.get(name)) {
                self.links.insert(id, target);
            }
            !self.links.contains_key(&id)
        });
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
        node.methods = vec![
            ("Pos", Method::Getter(self.position(start_pos(t, id)))),
            ("End", Method::Getter(self.position(end_pos(t, id)))),
        ];
        for (key, v) in self.nodes.fields(id) {
            // Ident.Node is a non-owning edge, including for self references.
            if let Val::Ref(None) = v
                && let Some(&index) = self.links.get(&id)
            {
                node.methods.push((key, Method::Reference(index)));
            } else if let Val::Ref(Some(target)) = v {
                node.methods
                    .push((key, Method::Reference(self.base + target.0 as usize)));
            } else {
                node.fields.push((key, self.value(v)));
            }
        }
        match t.node(id) {
            Node::File { .. } => {
                node.fields.push((
                    "Unresolved",
                    slice(
                        "[]*ast.Ident",
                        self.unresolved
                            .iter()
                            .map(|id| self.references[self.base + id.0 as usize].clone())
                            .collect(),
                    ),
                ));
                node.methods.push((
                    "PackageName",
                    Method::Getter(Data::String(self.source.package_name())),
                ));
            }
            Node::Ident { name, .. } => {
                let scope = self
                    .source
                    .refs
                    .scope(id)
                    .or_else(|| self.links.contains_key(&id).then_some(self.source.root));
                if let Some(scope) = scope {
                    node.methods
                        .push(("Scope", Method::Reference(self.base + scope.0 as usize)));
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
        self.references[self.base + id.0 as usize] = data.clone();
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
                        comment.fields = vec![
                            ("Slash", self.position(c.slash)),
                            (
                                "Text",
                                Data::String(self.source.tree.text(c.text).to_owned()),
                            ),
                        ];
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

/// All positions in one syntax tree refer to the same `token.File`. Store its
/// line table once, including for positions constructed by a template.
pub(super) struct TokenFile(Data);

impl TokenFile {
    pub(super) fn new(filename: &str, f: &File) -> Self {
        let mut file = Object::new("*token.File");
        let mut lines = vec![Data::GoInt(0)];
        for (i, _) in f.src.match_indices('\n') {
            if i + 1 < f.src.len() {
                lines.push(Data::GoInt(file_index(i + 1)));
            }
        }
        let exp = f.parsed.ast.experiments();
        file.fields.push(("experiments", experiments(Some(&exp))));
        file.methods = vec![
            ("Name", Method::Getter(Data::String(filename.into()))),
            ("Base", Method::Getter(Data::GoInt(1))),
            ("Size", Method::Getter(Data::GoInt(file_index(f.src.len())))),
            (
                "LineCount",
                Method::Getter(Data::GoInt(file_index(lines.len()))),
            ),
            ("Lines", Method::Getter(Data::Slice("[]int", Some(lines)))),
            (
                "LanguageVersion",
                Method::Getter(Data::String(exp.language_version().into())),
            ),
            ("FSLoc", Method::Getter(super::instance::location(filename))),
        ];
        Self(file.into())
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
        let mut file = Object::new("*token.File");
        file.nil = true;
        file.fields.push(("experiments", experiments(None)));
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
    obj.methods
        .iter()
        .find_map(|(n, m)| match m {
            Method::Getter(d) if *n == name => Some(d),
            _ => None,
        })
        .unwrap_or(&Data::Null)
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

fn compare(a: &Object, args: &[Argument<'_>]) -> std::cmp::Ordering {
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

fn flat_position(p: &Object) -> Data {
    let mut loc = Object::new("token.Position");
    loc.display.clone_from(&p.display);
    for name in ["Filename", "Offset", "Line", "Column"] {
        loc.fields.push((name, getter(p, name).clone()));
    }
    // Position.IsValid is a pointer method. A Pos.Position result is not addressable.
    loc.methods
        .push(("String", Method::Getter(getter(p, "String").clone())));
    loc.into()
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
    let (line, column) = match getter(f, "Lines") {
        Data::Slice(_, Some(lines)) => {
            let line = lines.partition_point(|start| integer(start) <= offset);
            (file_index(line), offset - integer(&lines[line - 1]) + 1)
        }
        _ => (0, 0),
    };
    let (filename, version) = if has_file {
        (
            getter(f, "Name").clone(),
            getter(f, "LanguageVersion").clone(),
        )
    } else {
        (Data::String(String::new()), Data::String(String::new()))
    };
    let text = match &filename {
        _ if line == 0 => "-".into(),
        Data::String(name) if !name.is_empty() => format!("{name}:{line}:{column}"),
        _ => format!("{line}:{column}"),
    };
    let rel = bits & REL_MASK;
    let mut pos = Object::new("token.Pos");
    pos.display = Some(text.clone());
    pos.fields = vec![("file", file.clone()), ("offset", Data::GoInt(bits))];
    pos.methods = vec![
        ("String", Method::Getter(Data::String(text))),
        ("IsValid", Method::Getter(Data::Bool(has_file || bits != 0))),
        ("Offset", Method::Getter(Data::GoInt(offset))),
        ("Filename", Method::Getter(filename)),
        ("Line", Method::Getter(Data::GoInt(line))),
        ("Column", Method::Getter(Data::GoInt(column))),
        ("Position", Method::Call(&[], |p, _| Ok(flat_position(p)))),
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
                let rel = match args {
                    [Argument::Int(i)] => *i,
                    [Argument::Object(o)] => o.integer_value().expect("token.RelPos is an integer"),
                    _ => unreachable!(),
                };
                Ok(with_bits(p, REL_MASK, rel))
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
    pos.into()
}

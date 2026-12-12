//! The decoder: Go's `decoder` and `state` (decode.go).

use std::collections::HashMap;

use cuecue_format::{Constraint, Node, NodeId, Pos, RelPos};
use cuecue_syntax::lexer::TokenKind as T;

use super::builder::Builder;
use super::constraints::{self, NUM_PHASES};
use super::doc::{BOOL, Doc, INT, Kinds, LIST, NULL, NUMBER, STRING, STRUCT, V, kind_name};
use super::refs;
use super::{Config, Diagnostic, Error, MapFn, MapRefFn, SchemaLoc, Version, VersionSet};
use crate::out::Out;
use crate::path::{CuePath, pointer_from_path};
use crate::url::Url;

pub(crate) const ALL_TYPES: Kinds = BOOL | LIST | NULL | NUMBER | INT | STRING | STRUCT;

/// JSON Schema core types, indexing [`State::types`].
pub(crate) const NUM_T: usize = 2;
pub(crate) const STRING_T: usize = 3;
pub(crate) const ARRAY_T: usize = 4;
pub(crate) const OBJECT_T: usize = 5;
const CORE_TO_CUE: [Kinds; 6] = [NULL, BOOL, NUMBER, STRING, LIST, STRUCT];
const CORE_TYPE_NAME: [&str; 6] = ["null", "bool", "number", "string", "array", "object"];

/// The resolved configuration.
pub(crate) struct Cfg<'c> {
    pub(crate) c: &'c Config,
    pub(crate) strict_features: bool,
    pub(crate) strict_keywords: bool,
    pub(crate) open_only_when_explicit: bool,
    pub(crate) default_version: Version,
    /// The target has `==` on numbers (experiment `structcmp`, stable in v0.15.0).
    pub(crate) struct_cmp: bool,
    /// The target has postfix aliases (experiment `aliasv2`, stable in v0.18.0).
    pub(crate) alias_v2: bool,
    pub(crate) map: Option<MapFn>,
    pub(crate) map_ref: Option<&'c MapRefFn>,
}

#[derive(Debug)]
pub(crate) struct DefinedSchema {
    pub(crate) import_path: String,
    pub(crate) path: CuePath,
    pub(crate) schema: Option<NodeId>,
}

/// A schema with an `$id`, or the root: what Go's `state.up` chain is searched for.
#[derive(Debug)]
pub(crate) struct Frame {
    pub(crate) id: Option<Url>,
    pub(crate) pos: V,
    pub(crate) is_root: bool,
    pub(crate) version: Version,
}

pub(crate) struct Decoder<'d, 'a, 'c> {
    pub(crate) cfg: Cfg<'c>,
    pub(crate) doc: &'d Doc<'d, 'a>,
    pub(crate) o: Out,
    pub(crate) errs: Vec<Diagnostic>,
    pub(crate) root: V,
    pub(crate) root_id: Url,
    pub(crate) def_for_value: HashMap<V, Option<usize>>,
    pub(crate) dangling_refs: usize,
    pub(crate) defs: HashMap<String, usize>,
    pub(crate) def_store: Vec<DefinedSchema>,
    pub(crate) builder: Builder,
    pub(crate) need_another_pass: bool,
    pub(crate) frames: Vec<Frame>,
    /// The input offset of the keyword value being decoded (Go's `n` in
    /// `constraintInfo.add(n, x)`).
    pub(crate) cur_pos: Option<u32>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct ConstraintInfo {
    pub(crate) constraints: Vec<NodeId>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Openness {
    #[default]
    ImplicitlyOpen,
    ExplicitlyOpen,
    ExplicitlyClosed,
    AllFieldsCovered,
}

/// What a decoded schema reports to its parent (Go's `schemaInfo`).
#[derive(Clone, Debug, Default)]
pub(crate) struct SchemaInfo {
    pub(crate) allowed_types: Kinds,
    pub(crate) known_types: Kinds,
    pub(crate) title: String,
    pub(crate) description: String,
    pub(crate) deprecated: bool,
    pub(crate) schema_version: Version,
    pub(crate) schema_version_present: bool,
    pub(crate) has_constraints: bool,
}

/// The state of the schema being decoded (Go's `state`).
#[derive(Debug)]
pub(crate) struct State {
    pub(crate) info: SchemaInfo,
    /// Index of this schema's frame in [`Decoder::frames`].
    pub(crate) frame: usize,
    pub(crate) pos: V,
    pub(crate) types: [ConstraintInfo; 6],
    pub(crate) all: ConstraintInfo,
    pub(crate) nullable: Option<NodeId>,
    pub(crate) exclusive_min: bool,
    pub(crate) exclusive_max: bool,
    pub(crate) min_contains: Option<u64>,
    pub(crate) max_contains: Option<u64>,
    pub(crate) if_constraint: Option<V>,
    pub(crate) then_constraint: Option<V>,
    pub(crate) else_constraint: Option<V>,
    pub(crate) obj: Option<NodeId>,
    pub(crate) patterns: Vec<String>,
    pub(crate) pattern_skipped: bool,
    pub(crate) list: Option<NodeId>,
    pub(crate) list_struct: Option<NodeId>,
    pub(crate) list_prefix_len: usize,
    pub(crate) min_items: u64,
    pub(crate) min_items_expr: Option<NodeId>,
    pub(crate) list_items_is_array: bool,
    pub(crate) has_properties: bool,
    pub(crate) has_additional_properties: bool,
    pub(crate) has_items: bool,
    pub(crate) is_array: bool,
    pub(crate) has_ref_keyword: bool,
    pub(crate) preserve_unknown_fields: bool,
    pub(crate) k8s_resource_kind: String,
    pub(crate) k8s_api_version: String,
    pub(crate) openness: Openness,
}

impl State {
    fn new(info: SchemaInfo, frame: usize, pos: V) -> State {
        State {
            info,
            frame,
            pos,
            types: Default::default(),
            all: ConstraintInfo::default(),
            nullable: None,
            exclusive_min: false,
            exclusive_max: false,
            min_contains: None,
            max_contains: None,
            if_constraint: None,
            then_constraint: None,
            else_constraint: None,
            obj: None,
            patterns: Vec::new(),
            pattern_skipped: false,
            list: None,
            list_struct: None,
            list_prefix_len: 0,
            min_items: 0,
            min_items_expr: None,
            list_items_is_array: false,
            has_properties: false,
            has_additional_properties: false,
            has_items: false,
            is_array: false,
            has_ref_keyword: false,
            preserve_unknown_fields: false,
            k8s_resource_kind: String::new(),
            k8s_api_version: String::new(),
            openness: Openness::default(),
        }
    }

    pub(crate) fn version(&self) -> Version {
        self.info.schema_version
    }
}

fn target_at_least(target: &str, min: (u64, u64, u64)) -> bool {
    if target.is_empty() {
        return true;
    }
    let v: Vec<u64> = target
        .trim_start_matches('v')
        .split(['.', '-'])
        .take(3)
        .map(|p| p.parse().unwrap_or(0))
        .collect();
    let get = |i: usize| v.get(i).copied().unwrap_or(0);
    (get(0), get(1), get(2)) >= min
}

/// Go's `extract`: decodes the schema at `v` and builds the output file. `extra` may add
/// declarations before the file is sanitized (CRD extraction adds resource fields).
pub(crate) fn extract_tree(
    doc: &Doc<'_, '_>,
    v: V,
    c: &Config,
    extra: impl FnOnce(&mut Out, NodeId) -> Vec<NodeId>,
) -> Result<(Out, NodeId), Error> {
    let mut default_version = c.default_version;
    if default_version == Version::Unknown {
        default_version = super::DEFAULT_VERSION;
    }
    let cfg = Cfg {
        c,
        strict_features: c.strict || c.strict_features,
        strict_keywords: c.strict || c.strict_keywords,
        open_only_when_explicit: c.open_only_when_explicit || default_version.is(VersionSet::K8S),
        default_version,
        struct_cmp: target_at_least(&c.target_language_version, (0, 15, 0)),
        alias_v2: target_at_least(&c.target_language_version, (0, 18, 0)),
        map: c.map,
        map_ref: c.map_ref.as_deref(),
    };
    let id = if c.id.is_empty() {
        super::DEFAULT_ROOT_ID
    } else {
        &c.id
    };
    let root_id = Url::parse(id).map_err(|e| {
        Error::msg(format!(
            "invalid Config.ID value {}: {e}",
            crate::lit::go_quote(id)
        ))
    })?;
    if !root_id.is_abs() {
        return Err(Error::msg(format!(
            "Config.ID {} is not absolute URI",
            crate::lit::go_quote(id)
        )));
    }
    let mut d = Decoder {
        cfg,
        doc,
        o: Out::default(),
        errs: Vec::new(),
        root: v,
        root_id,
        def_for_value: HashMap::new(),
        dangling_refs: 0,
        defs: HashMap::new(),
        def_store: Vec::new(),
        builder: Builder::default(),
        need_another_pass: false,
        frames: Vec::new(),
        cur_pos: None,
    };
    let file = d.decode(v);
    if !d.errs.is_empty() {
        return Err(Error {
            diagnostics: d.errs,
        });
    }
    let Some(file) = file else {
        return Err(Error::msg("no expression was extracted"));
    };
    let more = extra(&mut d.o, file);
    if let Node::File { decls } = d.o.node_mut(file) {
        decls.extend(more);
    }
    d.o.sanitize(file);
    Ok((d.o, file))
}

impl Decoder<'_, '_, '_> {
    pub(crate) fn errf(&mut self, n: Option<V>, msg: String) -> NodeId {
        let diag = self.doc.diag(n, msg);
        self.errs.push(diag);
        self.o.push(Node::BadExpr {
            from: Pos::NONE,
            to: Pos::NONE,
        })
    }

    /// Go's `seedBase`: adds [`Config::base`] to the empty builder.
    fn seed_base(&mut self) -> bool {
        let c = self.cfg.c;
        let Some(base) = &c.base else {
            return true;
        };
        let doc = self.doc;
        let leaf = |o: &mut Out, v: V| crate::openapi::syntax(doc, o, v);
        match self.builder.add_base(&mut self.o, base, &leaf) {
            Ok(()) => true,
            Err(e) => {
                self.errf(None, format!("invalid Config.Base value: {e}"));
                false
            }
        }
    }

    fn decode(&mut self, v: V) -> Option<NodeId> {
        let mut v = v;
        let mut defs_root: Option<V> = None;
        let mut root_values: Vec<V> = Vec::new();
        let use_roots = self.cfg.c.roots.is_some();
        let doc_root = v;
        if let Some(roots) = &self.cfg.c.roots {
            for r in roots.clone() {
                match refs::lookup_root(self.doc, v, &r) {
                    Err(e) => {
                        self.errf(
                            None,
                            format!(
                                "invalid Config.Roots value {}: {e}",
                                crate::lit::go_quote(&r)
                            ),
                        );
                        return None;
                    }
                    Ok(None) => {
                        if self.cfg.c.allow_non_existent_root {
                            continue;
                        }
                        self.errf(Some(v), format!("root value at path {r} does not exist"));
                        return None;
                    }
                    Ok(Some(n)) => root_values.push(n),
                }
            }
        } else if !self.cfg.c.root.is_empty() {
            let root_ref = self.cfg.c.root.clone();
            let path = match refs::parse_root_ref(&root_ref) {
                Ok(p) => p,
                Err(e) => {
                    self.errf(
                        None,
                        format!(
                            "invalid Config.Root value {}: {e}",
                            crate::lit::go_quote(&root_ref)
                        ),
                    );
                    return None;
                }
            };
            let root = refs::lookup_cue_path(self.doc, v, &path);
            if root.is_none() && !self.cfg.c.allow_non_existent_root {
                self.errf(
                    Some(v),
                    format!("root value at path {root_ref} does not exist"),
                );
                return None;
            }
            if self.cfg.c.single_root {
                v = root?;
            } else {
                match root {
                    None => defs_root = None,
                    Some(r) if self.doc.kind(r) != STRUCT => {
                        let lit = self.doc.literal(r);
                        self.errf(
                            Some(r),
                            format!("value at path {root_ref} must be struct containing definitions but is actually {lit}"),
                        );
                        return None;
                    }
                    Some(r) => defs_root = Some(r),
                }
            }
        }
        if !self.seed_base() {
            return None;
        }
        let mut root_info = SchemaInfo::default();
        let mut extra_schemas: Vec<V> = Vec::new();
        let mut base_pass = 0;
        let mut pass = 0;
        loop {
            if pass > 10 {
                self.errf(
                    Some(v),
                    "internal error: too many passes without resolution".into(),
                );
                return None;
            }
            self.frames.clear();
            self.frames.push(Frame {
                id: Some(self.root_id.clone()),
                pos: doc_root,
                is_root: true,
                version: self.cfg.default_version,
            });
            let mut root = State::new(
                SchemaInfo {
                    schema_version: self.cfg.default_version,
                    ..SchemaInfo::default()
                },
                0,
                doc_root,
            );
            if use_roots {
                for &n in &root_values {
                    self.ensure_definition(n);
                    self.schema(&root, n);
                }
            } else if let Some(dr) = defs_root {
                constraints::add_definitions(self, "schemas", dr, &mut root);
            } else if self.cfg.c.root.is_empty() || self.cfg.c.single_root {
                let (expr, info) =
                    self.schema_state(&root, v, ALL_TYPES, |s| s.is_root_override = true);
                if info.allowed_types == 0 {
                    self.errf(Some(v), "constraints are not possible to satisfy".into());
                    return None;
                }
                let comment = self.comment(&info);
                if !self.builder.put(&CuePath::default(), expr, comment) {
                    self.errf(Some(v), "duplicate definition at root".into());
                    return None;
                }
                root_info = info;
            }
            if self.dangling_refs > 0 && pass == base_pass + 1 {
                let dangling: Vec<V> = self
                    .def_for_value
                    .iter()
                    .filter(|(_, d)| d.is_none())
                    .map(|(&n, _)| n)
                    .collect();
                for n in dangling {
                    extra_schemas.push(n);
                    base_pass = pass;
                }
            }
            for &n in &extra_schemas.clone() {
                self.schema(&root, n);
            }
            if !self.need_another_pass && self.dangling_refs == 0 {
                break;
            }
            self.builder = Builder::default();
            if !self.seed_base() {
                return None;
            }
            for d in &mut self.def_store {
                d.schema = None;
            }
            self.need_another_pass = false;
            pass += 1;
        }
        let (decls, comment) = match self.builder.syntax(&mut self.o) {
            Ok(x) => x,
            Err(e) => {
                self.errf(Some(v), format!("cannot build final syntax: {e}"));
                return None;
            }
        };
        let mut preamble = Vec::new();
        if !self.cfg.c.pkg_name.is_empty() {
            let name = self.o.ident(&self.cfg.c.pkg_name.clone());
            preamble.push(self.o.push(Node::Package {
                pos: Pos::NONE,
                name,
            }));
        }
        if root_info.schema_version_present {
            let t = format!(
                "@jsonschema(schema={})",
                crate::lit::go_quote(root_info.schema_version.as_str())
            );
            preamble.push(self.o.attr(&t));
        }
        if root_info.deprecated {
            preamble.push(self.o.attr("@deprecated()"));
        }
        preamble.extend(decls);
        let file = self.o.push(Node::File { decls: preamble });
        if let Some(c) = comment {
            self.o.set_comments(file, vec![c]);
        }
        Some(file)
    }

    pub(crate) fn comment(&mut self, info: &SchemaInfo) -> Option<NodeId> {
        let mut doc = info.title.trim().to_owned();
        if !info.description.is_empty() {
            if !doc.is_empty() {
                doc.push_str("\n\n");
            }
            doc.push_str(&info.description);
            doc = doc.trim().to_owned();
        }
        self.o.doc_comment(&doc)
    }

    pub(crate) fn ensure_definition(&mut self, n: V) {
        if let std::collections::hash_map::Entry::Vacant(e) = self.def_for_value.entry(n) {
            e.insert(None);
            self.dangling_refs += 1;
        }
    }

    pub(crate) fn schema(&mut self, s: &State, n: V) -> NodeId {
        self.schema_state(s, n, ALL_TYPES, |_| {}).0
    }

    /// Go's `schemaState`: decodes the schema `n` as a child of `s0`.
    pub(crate) fn schema_state(
        &mut self,
        s0: &State,
        n: V,
        types: Kinds,
        init: impl FnOnce(&mut InitState),
    ) -> (NodeId, SchemaInfo) {
        let parent_frame = &self.frames[s0.frame];
        let mut init_state = InitState {
            is_root_override: false,
            preserve_unknown_fields: s0.preserve_unknown_fields,
        };
        init(&mut init_state);
        let is_root = init_state.is_root_override || (parent_frame.is_root && n == s0.pos);
        let version = s0.version();
        self.frames.push(Frame {
            id: None,
            pos: n,
            is_root,
            version,
        });
        let mut s = State::new(
            SchemaInfo {
                schema_version: version,
                allowed_types: types,
                known_types: ALL_TYPES,
                ..SchemaInfo::default()
            },
            self.frames.len() - 1,
            n,
        );
        s.preserve_unknown_fields = init_state.preserve_unknown_fields;
        let (expr, info) = self.schema_state_body(&mut s, n);
        let expr = self.maybe_define(&s, expr, &info);
        self.frames.pop();
        (expr, info)
    }

    fn schema_state_body(&mut self, s: &mut State, n: V) -> (NodeId, SchemaInfo) {
        let kind = self.doc.kind(n);
        if kind == BOOL {
            if s.version().is(VersionSet::from(Version::Draft6)) {
                let b = self.doc.as_bool(n).unwrap_or(false);
                let e = self.bool_schema(b);
                return (e, s.info.clone());
            }
            let e = self.errf(
                Some(n),
                format!("boolean schemas not supported in {}", s.version()),
            );
            return (e, s.info.clone());
        }
        if kind != STRUCT {
            let e = self.errf(
                Some(n),
                format!("schema expects mapping node, found {}", kind_name(kind)),
            );
            return (e, s.info.clone());
        }
        let fields = self.doc.fields(n);
        for pass in 0..NUM_PHASES {
            for &(key, value) in &fields {
                if pass == 0 && key == "$ref" {
                    s.has_ref_keyword = true;
                }
                let Some(c) = constraints::lookup(key) else {
                    if key.starts_with("x-") {
                        continue;
                    }
                    if pass == 0 && self.cfg.strict_keywords {
                        self.warn_unrecognized_keyword(
                            s,
                            key,
                            value,
                            format!("unknown keyword {}", crate::lit::go_quote(key)),
                        );
                    }
                    continue;
                };
                if c.phase != pass {
                    continue;
                }
                if !s.version().is(c.versions) {
                    let msg = format!(
                        "keyword {} is not supported in JSON schema version {}",
                        crate::lit::go_quote(key),
                        s.version()
                    );
                    self.warn_unrecognized_keyword(s, key, value, msg);
                    continue;
                }
                if pass > 0
                    && !s.version().is(VersionSet::from(Version::Draft2019_09))
                    && s.has_ref_keyword
                    && key != "$ref"
                {
                    let msg = format!(
                        "ignoring keyword {} alongside $ref",
                        crate::lit::go_quote(key)
                    );
                    self.warn_unrecognized_keyword(s, key, value, msg);
                    continue;
                }
                let saved = self.cur_pos.replace(self.doc.offset(value).unwrap_or(0));
                (c.f)(self, key, value, s);
                self.cur_pos = saved;
            }
            if s.version() == Version::KubernetesCrd && self.frames[s.frame].is_root {
                let c = constraints::lookup("x-kubernetes-embedded-resource");
                if let Some(c) = c
                    && c.phase == pass
                {
                    (c.f)(self, "x-kubernetes-embedded-resource", n, s);
                }
            }
        }
        if self.frames[s.frame].id.is_some() {
            self.ensure_definition(s.pos);
        }
        super::combinator::if_then_else(self, s);
        if s.version() == Version::KubernetesCrd && s.has_properties && s.has_additional_properties
        {
            self.errf(
                Some(n),
                format!(
                    "additionalProperties may not be combined with properties in {}",
                    s.version()
                ),
            );
        }
        if s.version().is(VersionSet::OPENAPI_LIKE) && s.is_array && !s.has_items {
            self.errf(
                Some(n),
                format!(
                    "\"items\" must be present when the \"type\" is \"array\" in {}",
                    s.version()
                ),
            );
        }
        let e = self.finalize(s);
        s.info.has_constraints = self.has_constraints(s);
        (e, s.info.clone())
    }

    pub(crate) fn warn_unrecognized_keyword(&mut self, s: &State, key: &str, n: V, msg: String) {
        if !self.cfg.strict_keywords {
            return;
        }
        if s.version().is(VersionSet::OPENAPI_LIKE) && key.starts_with("x-") {
            return;
        }
        self.errf(Some(n), msg);
    }

    /// Go's `maybeDefine`.
    fn maybe_define(&mut self, s: &State, expr: NodeId, info: &SchemaInfo) -> NodeId {
        let Some(def) = self.defined_schema_for_node(s, s.pos) else {
            return expr;
        };
        if self.def_store[def].path.is_empty() {
            return expr;
        }
        self.def_store[def].schema = Some(expr);
        let comment = self.comment(info);
        let (import_path, path) = (
            self.def_store[def].import_path.clone(),
            self.def_store[def].path.clone(),
        );
        if import_path.is_empty() && !self.builder.put(&path, expr, comment) {
            self.errf(
                Some(s.pos),
                format!("redefinition of schema CUE path {path}"),
            );
            return expr;
        }
        self.ref_expr(s.pos, &import_path, &path).unwrap_or(expr)
    }

    fn defined_schema_for_node(&mut self, s: &State, n: V) -> Option<usize> {
        match self.def_for_value.get(&n) {
            None => None,
            Some(Some(d)) => Some(*d),
            Some(None) => {
                self.need_another_pass = true;
                let def = self.add_definition(s, n)?;
                self.def_for_value.insert(n, Some(def));
                self.dangling_refs -= 1;
                Some(def)
            }
        }
    }

    /// The frame of the nearest enclosing schema with an ID (Go's `schemaRoot`).
    pub(crate) fn schema_root(&self, s: &State) -> usize {
        (0..=s.frame)
            .rev()
            .find(|&i| self.frames[i].id.is_some())
            .unwrap_or(0)
    }

    pub(crate) fn frame_id(&self, f: usize) -> Url {
        self.frames[f]
            .id
            .clone()
            .unwrap_or_else(|| self.root_id.clone())
    }

    fn add_definition(&mut self, s: &State, n: V) -> Option<usize> {
        let sr = self.schema_root(s);
        let rel = self.doc.rel_path(n, self.frames[sr].pos);
        let id = self.frame_id(sr).with_fragment(&pointer_from_path(&rel));
        let id_str = id.to_string();
        if let Some(&d) = self.defs.get(&id_str) {
            return Some(d);
        }
        let loc = SchemaLoc {
            id,
            is_local: true,
            path: self.doc.rel_path(n, self.root),
        };
        match self.map_ref(&loc) {
            Err(e) => {
                self.errf(Some(n), format!("cannot get reference for {loc}: {e}"));
                None
            }
            Ok((import_path, path)) => {
                let d = self.def_store.len();
                self.def_store.push(DefinedSchema {
                    import_path,
                    path,
                    schema: None,
                });
                self.defs.insert(id_str, d);
                Some(d)
            }
        }
    }

    pub(crate) fn map_ref(&self, loc: &SchemaLoc) -> Result<(String, CuePath), String> {
        match self.cfg.map_ref {
            Some(f) => f(loc),
            None => refs::default_map_ref(loc, self.cfg.map),
        }
    }

    /// Go's `refExpr`.
    pub(crate) fn ref_expr(&mut self, n: V, import_path: &str, path: &CuePath) -> Option<NodeId> {
        if import_path.is_empty() {
            return match self.builder.get_ref(&mut self.o, path) {
                Ok(e) => Some(e),
                Err(e) => {
                    self.errf(Some(n), format!("cannot generate reference: {e}"));
                    None
                }
            };
        }
        let q = refs::import_qualifier(import_path);
        if q.is_empty() {
            self.errf(
                Some(n),
                format!(
                    "cannot determine package name from import path {}",
                    crate::lit::go_quote(import_path)
                ),
            );
            return None;
        }
        let ident = self.o.import_ident(&q, import_path);
        match super::builder::path_ref(&mut self.o, path.selectors(), ident) {
            Ok(e) => Some(e),
            Err(e) => {
                self.errf(Some(n), format!("cannot determine CUE path: {e}"));
                None
            }
        }
    }

    /// Adds `x` to `c` with the position of `n` (Go's `constraintInfo.add`).
    pub(crate) fn add_to(&mut self, c: &mut ConstraintInfo, x: NodeId) {
        if !self.o.is_top(x) {
            if let Some(p) = self.cur_pos {
                self.o.mark(x, p);
            }
            self.o.set_pos(x);
            self.o.clear_rel(x);
            c.constraints.push(x);
        }
    }

    pub(crate) fn add(&mut self, s: &mut State, t: usize, x: NodeId) {
        let mut c = std::mem::take(&mut s.types[t]);
        self.add_to(&mut c, x);
        s.types[t] = c;
    }

    pub(crate) fn add_all(&mut self, s: &mut State, x: NodeId) {
        let mut c = std::mem::take(&mut s.all);
        self.add_to(&mut c, x);
        s.all = c;
    }

    /// Go's `addPositioned`.
    pub(crate) fn add_positioned(&mut self, s: &mut State, x: NodeId) {
        self.o.clear_rel(x);
        s.all.constraints.push(x);
    }

    pub(crate) fn kind_to_ast(&mut self, k: Kinds) -> NodeId {
        match k {
            NULL => self.o.null(),
            BOOL => self.o.ident("bool"),
            NUMBER => self.o.ident("number"),
            INT => self.o.ident("int"),
            STRING => self.o.ident("string"),
            LIST => {
                let e = self.o.ellipsis(None);
                self.o.list(vec![e])
            }
            _ => {
                if self.cfg.open_only_when_explicit {
                    self.o.struct_(Vec::new())
                } else {
                    let e = self.o.ellipsis(None);
                    self.o.struct_(vec![e])
                }
            }
        }
    }

    pub(crate) fn bool_schema(&mut self, ok: bool) -> NodeId {
        if ok {
            self.o.top()
        } else {
            self.error_disallowed()
        }
    }

    pub(crate) fn error_disallowed(&mut self) -> NodeId {
        let s = self.o.string("disallowed");
        self.o.call_ident("error", vec![s])
    }

    pub(crate) fn is_error_call(&self, e: NodeId) -> bool {
        matches!(self.o.node(e), Node::Call { fun, .. } if self.o.ident_name(*fun) == Some("error"))
    }

    /// Go's `state.object`.
    pub(crate) fn object(&mut self, s: &mut State, _n: V) -> NodeId {
        if let Some(o) = s.obj {
            return o;
        }
        let o = self.o.struct_raw(Vec::new());
        s.obj = Some(o);
        o
    }

    fn finalize_object(&mut self, s: &mut State) {
        if s.obj.is_none()
            && s.version() == Version::KubernetesCrd
            && s.info.allowed_types & STRUCT != 0
            && s.preserve_unknown_fields
        {
            self.object(s, s.pos);
        }
        let Some(obj) = s.obj else { return };
        if s.preserve_unknown_fields {
            s.openness = Openness::ExplicitlyOpen;
        }
        let mut e = obj;
        if (self.cfg.open_only_when_explicit && s.openness == Openness::ImplicitlyOpen)
            || s.openness == Openness::AllFieldsCovered
        {
        } else if s.openness == Openness::ExplicitlyClosed {
            e = self.o.call_ident("close", vec![obj]);
        } else {
            let el = self.o.ellipsis(None);
            if let Some(elts) = self.o.struct_elts_mut(obj) {
                elts.push(el);
            }
        }
        self.add(s, OBJECT_T, e);
    }

    fn has_constraints(&self, s: &State) -> bool {
        !s.all.constraints.is_empty()
            || s.types.iter().any(|t| !t.constraints.is_empty())
            || !s.patterns.is_empty()
            || !s.info.title.is_empty()
            || !s.info.description.is_empty()
            || s.obj.is_some()
            || self.frames[s.frame].id.is_some()
    }

    /// Go's `finalize`.
    fn finalize(&mut self, s: &mut State) -> NodeId {
        if s.info.allowed_types == 0 {
            return self.error_disallowed();
        }
        self.finalize_object(s);
        let is_list = |o: &Out, x: NodeId| matches!(o.node(x), Node::List { .. });
        let is_struct = |o: &Out, x: NodeId| matches!(o.node(x), Node::Struct { .. });
        let o = &self.o;
        s.types[ARRAY_T].constraints.sort_by_key(|&x| is_list(o, x));
        s.types[OBJECT_T]
            .constraints
            .sort_by_key(|&x| is_struct(o, x));

        let mut excluded: Vec<(NodeId, usize)> = Vec::new();
        let mut disjuncts = Vec::new();
        let mut needs = s.info.allowed_types != s.info.known_types;
        if !needs {
            needs = s.types.iter().enumerate().any(|(i, t)| {
                !t.constraints.is_empty() && s.info.allowed_types & CORE_TO_CUE[i] != 0
            });
        }
        if needs {
            let (mut npossible, mut nexcluded) = (0, 0);
            for i in 0..s.types.len() {
                let k = CORE_TO_CUE[i];
                let allowed = s.info.allowed_types & k != 0;
                if !s.types[i].constraints.is_empty() {
                    npossible += 1;
                    if !allowed {
                        nexcluded += 1;
                        for &c in &s.types[i].constraints {
                            excluded.push((c, i));
                        }
                        continue;
                    }
                    let cs = s.types[i].constraints.clone();
                    if let Some(x) = self.o.bin(T::And, &cs) {
                        disjuncts.push(x);
                    }
                } else if allowed {
                    npossible += 1;
                    if s.info.known_types & k != 0 {
                        let x = self.kind_to_ast(k);
                        disjuncts.push(x);
                    }
                }
            }
            if nexcluded == npossible {
                for (constraint, i) in excluded {
                    let msg = format!(
                        "constraint not allowed because type {} is excluded",
                        CORE_TYPE_NAME[i]
                    );
                    let diag = match self.o.input_offset(constraint) {
                        Some(off) => self.doc.diag_at(off, msg),
                        None => self.doc.diag(None, msg),
                    };
                    self.errs.push(diag);
                }
            }
        }
        let mut conjuncts = s.all.constraints.clone();
        if let Some(x) = self.o.bin(T::Or, &disjuncts) {
            conjuncts.push(x);
        }
        let mut e = match self.o.bin(T::And, &conjuncts) {
            Some(e) => e,
            None => self.o.top(),
        };
        if let Some(null) = s.nullable {
            e = self.o.binary(T::Or, null, e);
        }
        if let Some(id) = self.frames[s.frame].id.clone() {
            let tag = self.o.attr(&format!(
                "@jsonschema(id={})",
                crate::lit::go_quote(&id.to_string())
            ));
            if let Some(elts) = self.o.struct_elts_mut(e) {
                elts.insert(0, tag);
            } else {
                let em = self.o.embed(e);
                e = self.o.struct_raw(vec![tag, em]);
            }
        }
        s.info.known_types = s.info.allowed_types;
        e
    }

    /// Go's `constValue`.
    pub(crate) fn const_value(&mut self, n: V) -> NodeId {
        match self.doc.kind(n) {
            LIST => {
                let a = self
                    .doc
                    .items(n)
                    .into_iter()
                    .map(|x| self.const_value(x))
                    .collect();
                let l = self.o.list(a);
                self.set_pos_of(l, n);
                l
            }
            STRUCT => {
                let mut a = Vec::new();
                for (key, v) in self.doc.fields(n) {
                    let label = self.o.string(key);
                    let value = self.const_value(v);
                    a.push(self.o.field(label, Constraint::Required, value));
                }
                let st = self.o.struct_raw(a);
                let c = self.o.call_ident("close", vec![st]);
                self.set_pos_of(c, n);
                c
            }
            k => {
                let text = self.doc.literal(n);
                let kind = match k {
                    NULL => T::Null,
                    BOOL => {
                        if text == "true" {
                            T::True
                        } else {
                            T::False
                        }
                    }
                    INT => T::Int,
                    super::doc::FLOAT => T::Float,
                    _ => T::String,
                };
                let x = self.o.lit(kind, &text);
                self.set_pos_of(x, n);
                if k & NUMBER == 0 {
                    return x;
                }
                if self.cfg.struct_cmp {
                    let u = self.o.unary(T::Eql, x);
                    self.set_pos_of(u, n);
                    return u;
                }
                let y = self.o.lit(kind, &text);
                self.set_pos_of(y, n);
                let ge = self.o.unary(T::Geq, x);
                self.set_pos_of(ge, n);
                let le = self.o.unary(T::Leq, y);
                self.set_pos_of(le, n);
                self.o.binary(T::And, ge, le)
            }
        }
    }

    /// Go's `setPos(x, n)`: `x` has the position of the input value `n`.
    fn set_pos_of(&mut self, x: NodeId, n: V) {
        self.o.set_pos(x);
        if let Some(p) = self.doc.offset(n) {
            self.o.mark(x, p);
        }
    }

    pub(crate) fn str_value(&mut self, n: V) -> Option<String> {
        if let Some(s) = self.doc.as_str(n) {
            return Some(s.to_owned());
        }
        self.errf(Some(n), "invalid string".into());
        None
    }

    pub(crate) fn bool_value(&mut self, n: V) -> bool {
        if let Some(b) = self.doc.as_bool(n) {
            return b;
        }
        self.errf(Some(n), "invalid bool".into());
        false
    }

    /// Go's `decoder.uint`: an unsigned integer literal.
    pub(crate) fn uint(&mut self, n: V) -> NodeId {
        let v = self.doc.as_u64(n).unwrap_or_else(|()| {
            self.errf(Some(n), "invalid uint".into());
            0
        });
        let x = self.o.lit(T::Float, &v.to_string());
        let rel = self.doc.pos_rel(n);
        if rel == RelPos::None {
            self.o.set_pos(x);
        } else {
            self.o.set_rel(x, rel);
        }
        x
    }

    /// Go's `decoder.number`: the literal as written.
    pub(crate) fn number(&mut self, n: V) -> NodeId {
        let text = self.doc.literal(n);
        let kind = if self.doc.kind(n) == INT {
            T::Int
        } else {
            T::Float
        };
        self.o.lit(kind, &text)
    }

    /// Go's `listItems`.
    pub(crate) fn list_items(&mut self, name: &str, n: V, allow_empty: bool) -> Vec<V> {
        let k = self.doc.kind(n);
        if k != LIST {
            self.errf(
                Some(n),
                format!(
                    "value of {} must be an array, found {}",
                    crate::lit::go_quote(name),
                    kind_name(k)
                ),
            );
        }
        let a = self.doc.items(n);
        if !allow_empty && a.is_empty() {
            self.errf(
                Some(n),
                format!("array for {} must be non-empty", crate::lit::go_quote(name)),
            );
        }
        a
    }

    /// Go's `checkRegexp`.
    pub(crate) fn check_regexp(&mut self, n: V, s: &str) -> bool {
        let Err(e) = cuecue_stdlib::text::regexp::valid(s) else {
            return true;
        };
        let msg = e.message().to_owned();
        if msg.contains("invalid or unsupported Perl syntax") {
            if self.cfg.strict_features {
                self.errf(
                    Some(n),
                    format!(
                        "unsupported Perl regexp syntax in {}: {msg}",
                        crate::lit::go_quote(s)
                    ),
                );
            }
            return false;
        }
        if msg.contains("invalid character class range") {
            if self.cfg.strict_features {
                self.errf(
                    Some(n),
                    format!(
                        "unsupported regexp character class in {}: {msg}",
                        crate::lit::go_quote(s)
                    ),
                );
            }
            return false;
        }
        self.errf(
            Some(n),
            format!("invalid regexp {}: {msg}", crate::lit::go_quote(s)),
        );
        false
    }

    /// `[!~"^(a|b)$"]`-style exclusion of the named fields among `decls`.
    pub(crate) fn exclude_fields(&mut self, decls: &[NodeId]) -> Option<NodeId> {
        let mut names = Vec::new();
        for &d in decls {
            if let Node::Field(f) = self.o.node(d)
                && let Some(l) = f.label
                && let Some(name) = self.o.label_name(l)
                && !name.is_empty()
            {
                names.push(cuecue_stdlib::text::regexp::quote_meta(&name));
            }
        }
        if names.is_empty() {
            return None;
        }
        let re = format!("^({})$", names.join("|"));
        let s = self.o.string(&re);
        Some(self.o.unary(T::NMat, s))
    }

    /// `matchN(first, [args...])`, keeping `first` on the line of `matchN`.
    pub(crate) fn match_n(&mut self, first: NodeId, list: Vec<NodeId>) -> NodeId {
        self.o.set_rel(first, RelPos::NoSpace);
        let l = self.o.list(list);
        self.o.call_ident("matchN", vec![first, l])
    }
}

/// The options a parent may set on a child state before it is decoded.
#[derive(Debug)]
pub(crate) struct InitState {
    pub(crate) is_root_override: bool,
    pub(crate) preserve_unknown_fields: bool,
}

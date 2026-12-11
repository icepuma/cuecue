//! Kubernetes `CustomResourceDefinition`s to CUE: Go's `jsonschema.ExtractCRDs` and the
//! files `cue get crd` writes.

use cuecue_encoding::Data;
use cuecue_format::{Constraint, Node, NodeId, Pos};

use crate::jsonschema::{self, Doc, Error, Format, Version, doc};
use crate::out::Out;

/// Options for [`extract`] (Go's `jsonschema.CRDConfig`).
#[derive(Clone, Debug, Default)]
pub struct Config {
    /// The CUE language version the output must parse at (see
    /// [`jsonschema::Config::target_language_version`]).
    pub target_language_version: String,
    /// Produce what `cue get crd` writes: the schema as the definition `#<kind>` of the
    /// version package, instead of the extracted file of Go's `ExtractCRDs`.
    pub definition: bool,
}

/// One CRD found in the input.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Crd {
    pub group: String,
    pub kind: String,
    pub plural: String,
    pub singular: String,
    pub scope: String,
    /// In the order of `spec.versions`.
    pub versions: Vec<CrdVersion>,
}

/// The CUE for one version of a CRD.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct CrdVersion {
    pub name: String,
    /// The CUE path of the schema in the CRD, e.g. `spec.versions[0].schema.openAPIV3Schema`.
    pub path: String,
    /// CUE source of package `name`.
    pub source: String,
}

/// Extracts the CRDs among the documents of `data` (a document may also be a list of
/// resources); documents that are not CRDs are skipped.
pub fn extract(
    data: &Data<'_>,
    name: &str,
    src: &str,
    format: Format,
    cfg: &Config,
) -> Result<Vec<Crd>, Error> {
    let mut out = Vec::new();
    for d in data.documents() {
        let roots = if matches!(d.kind(), cuecue_encoding::Kind::List(_)) {
            d.items().map(cuecue_encoding::NodeRef::id).collect()
        } else {
            vec![d.id()]
        };
        for root in roots {
            let doc = Doc::new(data, root, name, src, format);
            if let Some(crd) = extract_one(&doc, cfg)? {
                out.push(crd);
            }
        }
    }
    Ok(out)
}

/// Go's `#crdlike`.
fn is_crd(doc: &Doc<'_, '_>) -> bool {
    let r = doc.root();
    let field = |k: &str| doc.lookup(r, k).and_then(|v| doc.as_str(v));
    doc.kind(r) == doc::STRUCT
        && field("apiVersion") == Some("apiextensions.k8s.io/v1")
        && field("kind") == Some("CustomResourceDefinition")
}

fn decode_err(msg: &str) -> Error {
    Error::msg(format!("cannot decode CRD: {msg}"))
}

/// A required string at `path` below `v` (Go decodes into `CRDSpec`).
fn string_at<'d>(doc: &Doc<'d, '_>, v: doc::V, path: &[&str]) -> Result<&'d str, Error> {
    let mut x = v;
    for (i, k) in path.iter().enumerate() {
        x = doc.lookup(x, k).ok_or_else(|| {
            decode_err(&format!(
                "{}: field is required but not present",
                path[..=i].join(".")
            ))
        })?;
    }
    doc.as_str(x).ok_or_else(|| {
        decode_err(&format!(
            "{}: conflicting values (mismatched types)",
            path.join(".")
        ))
    })
}

fn extract_one(doc: &Doc<'_, '_>, cfg: &Config) -> Result<Option<Crd>, Error> {
    if !is_crd(doc) {
        return Ok(None);
    }
    let r = doc.root();
    let group = string_at(doc, r, &["spec", "group"])?.to_owned();
    let kind = string_at(doc, r, &["spec", "names", "kind"])?.to_owned();
    let plural = string_at(doc, r, &["spec", "names", "plural"])?.to_owned();
    let singular = string_at(doc, r, &["spec", "names", "singular"])?.to_owned();
    let scope = string_at(doc, r, &["spec", "scope"])?.to_owned();
    if scope != "Namespaced" && scope != "Cluster" {
        return Err(decode_err(&format!(
            "spec.scope: 2 errors in empty disjunction: {scope:?} is neither \"Namespaced\" nor \"Cluster\""
        )));
    }
    let versions = doc
        .lookup(r, "spec")
        .and_then(|s| doc.lookup(s, "versions"))
        .filter(|&v| doc.kind(v) == doc::LIST)
        .ok_or_else(|| decode_err("spec.versions: field is required but not present"))?;
    let mut out = Vec::new();
    for (i, v) in doc.items(versions).into_iter().enumerate() {
        let name = string_at(doc, v, &["name"])?.to_owned();
        if doc
            .lookup(v, "schema")
            .and_then(|s| doc.lookup(s, "openAPIV3Schema"))
            .is_none()
        {
            return Err(decode_err(&format!(
                "spec.versions.{i}.schema.openAPIV3Schema: field is required but not present"
            )));
        }
        let jcfg = jsonschema::Config {
            pkg_name: name.clone(),
            strict_keywords: true,
            root: format!("#/spec/versions/{i}/schema/openAPIV3Schema"),
            single_root: true,
            default_version: Version::KubernetesCrd,
            target_language_version: cfg.target_language_version.clone(),
            ..jsonschema::Config::default()
        };
        let namespace = if scope == "Namespaced" {
            Constraint::Required
        } else {
            Constraint::Optional
        };
        let api_version = format!("{group}/{name}");
        let (mut o, file) = jsonschema::extract_tree(doc, r, &jcfg, |o, _| {
            resource_decls(o, &api_version, &kind, namespace)
        })?;
        let root = if cfg.definition {
            definition_file(&mut o, file, &name, &kind)
        } else {
            file
        };
        out.push(CrdVersion {
            path: format!("spec.versions[{i}].schema.openAPIV3Schema"),
            source: o.print(root),
            name,
        });
    }
    Ok(Some(Crd {
        group,
        kind,
        plural,
        singular,
        scope,
        versions: out,
    }))
}

/// The fields every resource has (Go's `resourceDecls`).
fn resource_decls(
    o: &mut Out,
    api_version: &str,
    kind: &str,
    namespace: Constraint,
) -> Vec<NodeId> {
    let field = |o: &mut Out, name: &str, c: Constraint, v: NodeId| {
        let l = o.ident(name);
        o.field(l, c, v)
    };
    let string_map = |o: &mut Out| {
        let s = o.ident("string");
        let label = o.list(vec![s]);
        let v = o.ident("string");
        let f = o.field(label, Constraint::None, v);
        o.struct_(vec![f])
    };
    let v = o.string(api_version);
    let api = field(o, "apiVersion", Constraint::None, v);
    let v = o.string(kind);
    let kind = field(o, "kind", Constraint::None, v);
    let s = o.ident("string");
    let name = field(o, "name", Constraint::Required, s);
    let s = o.ident("string");
    let ns = field(o, "namespace", namespace, s);
    let m = string_map(o);
    let labels = field(o, "labels", Constraint::Optional, m);
    let m = string_map(o);
    let annotations = field(o, "annotations", Constraint::Optional, m);
    let e = o.ellipsis(None);
    let meta = o.struct_(vec![name, ns, labels, annotations, e]);
    let metadata = field(o, "metadata", Constraint::Required, meta);
    vec![api, kind, metadata]
}

/// `cue get crd`'s file: `package <version>` and the schema as `#<kind>`.
fn definition_file(o: &mut Out, file: NodeId, version: &str, kind: &str) -> NodeId {
    let decls = match o.node(file) {
        Node::File { decls } => decls.clone(),
        _ => Vec::new(),
    };
    let mut p = 0;
    for (i, &d) in decls.iter().enumerate() {
        match o.node(d) {
            Node::Package { .. } | Node::ImportDecl { .. } => p = i + 1,
            Node::CommentGroup { .. } | Node::Attribute { .. } => {}
            _ => break,
        }
    }
    let body = &decls[p..];
    let value = if let [d] = body
        && let Node::Embed { expr } = *o.node(*d)
    {
        expr
    } else {
        o.struct_raw(body.to_vec())
    };
    let name = o.ident(version);
    let pkg = o.push(Node::Package {
        pos: Pos::NONE,
        name,
    });
    let label = o.ident(&format!("#{kind}"));
    let f = o.field(label, Constraint::None, value);
    let new = o.push(Node::File {
        decls: vec![pkg, f],
    });
    o.sanitize(new);
    new
}

//! Embedding API: load CUE instances, evaluate them and export JSON.
//!
//! ```
//! let mut ctx = cuecue::Context::new();
//! let v = ctx.compile_str("in.cue", "a: 1\nb: a + 1").unwrap();
//! assert_eq!(ctx.export_json(v).unwrap(), r#"{"a":1,"b":2}"#);
//! ```
//!
//! With the default `serde` feature, Rust data can be checked against a CUE schema.
//!
//! ```
//! # #[cfg(feature = "serde")]
//! # {
//! let mut ctx = cuecue::Context::new();
//! let data = ctx.encode(&[80_u16, 443]).unwrap();
//! let ports = ctx.compile_str("ports.cue", "[...uint16 & >0]").unwrap();
//! let checked = ctx.unify(&[data, ports]);
//! assert_eq!(ctx.decode::<Vec<u16>>(checked).unwrap(), [80, 443]);
//! # }
//! ```
//!
//! Enable the `registry` feature to resolve imports from the shared CUE module
//! cache. Pass a `RegistryResolver` to [`Loader::with_resolver`]. Use
//! `ModuleCache::from_env()` for registry access or `ModuleCache::offline(dir)`
//! to use only modules that are already in the cache.

/// Decoded documents used by [`DataFile::decode`], [`Schema`] and [`exported_data`].
pub mod encoding {
    pub use cuecue_encoding::{
        Builder, Children, Comment, CommentPos, Data, DateTimeKind, Error, FileId, Kind, LineCol,
        Location, Node, NodeId, NodeRef, Span, line_col, toml::encode as encode_toml,
        yaml::encode as encode_yaml,
    };
}

/// Syntax trees returned by [`DefOutput::tree`] and their formatter.
pub mod format {
    pub use cuecue_format::{
        Comment, Constraint, FieldData, FormatError, FormatOptions, Node, NodeId, Pos, RelPos, Str,
        Tree, print,
    };
}

/// Module registry configuration and versions used by [`ModuleCache`].
/// The [`registry()`] function creates the separate registry of builtin packages.
#[cfg(feature = "registry")]
pub mod registry {
    pub use cuecue_registry::{
        Dep, Env, Error, Imports, Lit, Located, Location, MainModule, ModFile, ModuleCache,
        Registry, ResolvedModules, Resolver, Version, check, check_path_major,
    };
}

/// Go's `convert.maxNestingDepth` for host values and task results.
const MAX_NESTING_DEPTH: usize = 10_000;

mod args;
mod attribute;
mod build_instances;
mod context;
mod data;
mod debug;
#[cfg(feature = "serde")]
mod decode;
#[cfg(feature = "serde")]
mod encode;
mod error;
pub mod flow;
mod frozen;
mod head;
mod inspect;
mod interpret;
mod json;
mod jsonpb;
mod length;
mod number;
mod path;
mod print;
mod source;
mod textproto;
mod value_format;
pub use value_format::ValueFormat;

pub use args::{ArgOptions, Built, Selected};
pub use attribute::{AttrKind, Attribute, AttributeArg};
pub use context::{
    CompileOptions, Context, ContextId, DataOptions, ExportOptions, IncrementalBuild, Value,
    registry, total_stats,
};
/// The builtin interface, for host packages (see [`Context::in_call`]).
pub use cuecue_eval::builtin;
pub use cuecue_eval::builtin::Registry;
pub use cuecue_eval::{
    Attr, CancelToken, Clause, Conjunct, Constraint, Decl, Elem, Exported, Expr, Hoisted, Int,
    Kind, Limits, LinkTarget, Literal, Num, NumKind, Op, PatternLabel, Pos, Reference, Selector,
    SelectorType, SizeLimits, SrcKind, Stats, SubsumeOptions, ValidateOptions,
};
#[cfg(feature = "registry")]
pub use cuecue_load::RegistryResolver;
pub use cuecue_load::{
    AbsolutePackage, Content, DataFile, Dependencies, DirEntry, Embed, EmbedDecoder, EmbedPattern,
    EmbedValue, ErrorKind, ErrorPos, File, FileKind, FileOrigin, FileSystem, ImportCause,
    ImportFailure, ImportFingerprints, Injected, Injection, Instance, Interpretation, LoadConfig,
    LoadError, Loader, MemFs, Module, ModuleResolver, OsFs, ParseCache, ResolvedPackage,
    SchemaTags, SkipReason, SkippedDir, TagVar,
};
pub use cuecue_num::Decimal;
pub use cuecue_pkg::builtin_source;
pub use cuecue_pkg::encoding::yaml::{YamlMetadata, exported_data};
#[cfg(feature = "registry")]
pub use cuecue_registry::{Error as RegistryError, Imports, MainModule, ModFile, ModuleCache};
pub use cuecue_syntax as syntax;
pub use debug::DebugFlags;
#[cfg(feature = "serde")]
pub use encode::EncodeOptions;
pub use error::{Diagnostic, Error, InputNote, SubsumeError};
pub use frozen::FrozenValue;
pub use inspect::{ConjunctInfo, Disjunction, Field, FieldEntry, FieldOption, PatternField, Src};
pub use interpret::{Converted, Interpreter, Schema, detect};
pub use path::{Path, parse_path};
pub use print::{DefOutput, LinkedTree, PrintOptions, SyntaxOption};
pub use source::{Source, SourceNode};

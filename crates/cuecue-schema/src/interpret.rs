//! The [`cuecue::Interpreter`] for `jsonschema:` and `openapi:` data files (Go's
//! `internal/encoding` `jsonSchemaFunc` and `openAPIFunc`).

use cuecue::{Interpretation, Interpreter, Schema};

use crate::jsonschema::{self, Format};
use crate::openapi;

/// Converts JSON Schema and `OpenAPI` documents to CUE, for [`cuecue::Context::set_interpreter`].
pub fn interpreter() -> Interpreter {
    Interpreter::new(convert)
}

/// Converts one schema document to CUE, with the map of its offsets back to the source.
///
/// # Errors
///
/// The conversion's errors, as `cue` prints them.
pub fn convert(s: &Schema<'_>) -> Result<cuecue::Converted, String> {
    let format = if s.yaml { Format::Yaml } else { Format::Json };
    // Go does not set `Strict`: the tags it implies are resolved already.
    let r = match s.interpretation {
        Interpretation::OpenApi if experiment("openapiv2") => {
            let cfg = openapi::v2::ExtractConfig {
                pkg_name: s.package.to_owned(),
                strict_features: s.tags.strict_features.unwrap_or(false),
                strict_keywords: s.tags.strict_keywords.unwrap_or(false),
                ..openapi::v2::ExtractConfig::default()
            };
            openapi::v2::extract_document(s.data, s.document, s.name, s.src, format, &cfg)
        }
        Interpretation::OpenApi => {
            let cfg = openapi::Config {
                pkg_name: s.package.to_owned(),
                strict_features: s.tags.strict_features.unwrap_or(false),
                strict_keywords: s.tags.strict_keywords.unwrap_or(false),
            };
            openapi::extract_document(s.data, s.document, s.name, s.src, format, &cfg)
        }
        _ => {
            let mut cfg = jsonschema::Config::default();
            s.package.clone_into(&mut cfg.pkg_name);
            s.language_version
                .clone_into(&mut cfg.target_language_version);
            cfg.strict_keywords = s.tags.strict_keywords.unwrap_or(false);
            cfg.strict_features = s.tags.strict_features.unwrap_or(false);
            cfg.open_only_when_explicit = s.tags.open_only_when_explicit.unwrap_or(false);
            jsonschema::extract_document(s.data, s.document, s.name, s.src, format, &cfg)
        }
    };
    r.map_err(|e| e.details().trim_end().to_owned())
}

/// Whether `CUE_EXPERIMENT` enables experiment `name`, as Go's `cueexperiment` reads it
/// (an invalid setting enables none; the command reports it at startup).
pub fn experiment(name: &str) -> bool {
    let env = std::env::var("CUE_EXPERIMENT").unwrap_or_default();
    cuecue_syntax::version::global_experiments(&env).is_ok_and(|e| e.contains(&name))
}

/// Decode embedded JSON Schema and `OpenAPI` files with the same options as the CLI.
pub fn embed_decoder() -> cuecue::EmbedDecoder {
    cuecue::EmbedDecoder::new(embed_schema)
}

/// Decodes `@embed(type=jsonschema|openapi)` files (`path`, relative to the embedding file)
/// to CUE source; errors point into the schema file.
fn embed_schema(
    typ: &str,
    bytes: &[u8],
    path: &str,
) -> std::result::Result<String, cuecue_load::LoadError> {
    use cuecue_encoding::{FileId, json, yaml};
    use cuecue_load::{ErrorPos, LoadError};
    let src = String::from_utf8_lossy(bytes);
    let yaml = cuecue_load::FileKind::of_path(path) == Some(cuecue_load::FileKind::Yaml);
    let data = if yaml {
        yaml::decode(&src, FileId(0))
    } else {
        json::decode(&src, FileId(0))
    }
    .map_err(|e| LoadError::new(e.to_string()))?;
    let format = if yaml {
        jsonschema::Format::Yaml
    } else {
        jsonschema::Format::Json
    };
    let res = match typ {
        "jsonschema" => {
            jsonschema::extract(&data, path, &src, format, &jsonschema::Config::default())
        }
        "openapi" => openapi::extract(&data, path, &src, format, &openapi::Config::default()),
        _ => return Err(LoadError::new(format!("unknown file type {typ:?}"))),
    };
    res.map_err(|e| {
        let d = e.diagnostics.first();
        let pos = d.and_then(|d| {
            let mut it = d.position.rsplitn(3, ':');
            let col = it.next()?.parse().ok()?;
            let line = it.next()?.parse().ok()?;
            Some(ErrorPos {
                path: it.next()?.to_owned(),
                line,
                col,
            })
        });
        LoadError::with_positions(
            d.map_or_else(|| e.to_string(), |d| d.message.clone()),
            pos.into_iter().collect(),
            cuecue_load::ErrorKind::Other,
        )
    })
}

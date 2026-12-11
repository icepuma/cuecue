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

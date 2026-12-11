//! File kinds by extension or `type=` qualifier, after Go's `internal/filetypes`.

/// What a file holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum FileKind {
    Cue,
    Json,
    /// Newline-separated JSON values (`.jsonl`, `.ldjson`, `.ndjson`).
    Jsonl,
    /// YAML, possibly a stream of documents (`.yaml`, `.yml`).
    Yaml,
    Toml,
    /// Plain text, as a CUE string (`.txt`).
    Text,
    /// Raw bytes, as a CUE bytes value (`.wasm`, or `type=binary`).
    Binary,
    /// INI (`.ini`), with a flavor (`ini+flavor=git`) or the generic one.
    Ini(Option<&'static str>),
    /// XML read with the Koala convention (`xml+koala`, `koala`). A plain `.xml` file has no
    /// interpretation: it is [`FileKind::Unsupported`]`("xml")`.
    XmlKoala,
    /// Protocol buffers text format (`.textproto`, `.textpb`), decoded against a schema.
    Textproto,
    /// A known `cue` encoding cuecue does not decode (`.xml`, `.proto`, `.go`).
    Unsupported(&'static str),
}

impl FileKind {
    /// The kind for a file extension including the dot (`.json`).
    pub fn from_extension(ext: &str) -> Option<FileKind> {
        Some(match ext {
            ".cue" => FileKind::Cue,
            ".json" => FileKind::Json,
            ".jsonl" | ".ldjson" | ".ndjson" => FileKind::Jsonl,
            ".yaml" | ".yml" => FileKind::Yaml,
            ".toml" => FileKind::Toml,
            ".txt" => FileKind::Text,
            ".wasm" => FileKind::Binary,
            ".xml" => FileKind::Unsupported("xml"),
            ".ini" => FileKind::Ini(None),
            ".go" => FileKind::Unsupported("go"),
            ".proto" => FileKind::Unsupported("proto"),
            ".textproto" | ".textpb" => FileKind::Textproto,
            _ => return None,
        })
    }

    /// The kind for a qualifier such as `json` in `json: file` or `@embed(type=json)`.
    pub fn from_qualifier(q: &str) -> Option<FileKind> {
        Some(match q {
            "cue" => FileKind::Cue,
            "json" => FileKind::Json,
            "jsonl" => FileKind::Jsonl,
            "yaml" => FileKind::Yaml,
            "toml" => FileKind::Toml,
            "text" => FileKind::Text,
            "binary" => FileKind::Binary,
            "xml" => FileKind::Unsupported("xml"),
            "ini" => FileKind::Ini(None),
            "koala" => FileKind::XmlKoala,
            "proto" => FileKind::Unsupported("proto"),
            "textproto" => FileKind::Textproto,
            _ => return None,
        })
    }

    /// The kind of a path, by its extension.
    pub fn of_path(path: &str) -> Option<FileKind> {
        FileKind::from_extension(&extension(path))
    }

    /// The encoding name `cue` uses in messages (`json`, `yaml`, `text`, ...).
    pub fn encoding(self) -> &'static str {
        match self {
            FileKind::Cue => "cue",
            FileKind::Json => "json",
            FileKind::Jsonl => "jsonl",
            FileKind::Yaml => "yaml",
            FileKind::Toml => "toml",
            FileKind::Text => "text",
            FileKind::Binary => "binary",
            FileKind::Ini(_) => "ini",
            FileKind::XmlKoala => "xml",
            FileKind::Textproto => "textproto",
            FileKind::Unsupported(e) => e,
        }
    }
}

/// The extension of the last path element, with its dot (Go's `filepath.Ext`).
pub(crate) fn extension(path: &str) -> String {
    let base = path.rsplit('/').next().unwrap_or(path);
    // Go's `fileExt`: a dot file such as `.foo` has no extension.
    base.rfind('.')
        .filter(|&i| i > 0)
        .map_or_else(String::new, |i| base[i..].to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds() {
        assert_eq!(FileKind::of_path("a/b.yml"), Some(FileKind::Yaml));
        assert_eq!(FileKind::of_path("a.b/c"), None);
        assert_eq!(FileKind::from_qualifier("binary"), Some(FileKind::Binary));
        assert_eq!(extension("x/.hidden"), "");
        assert_eq!(extension("x/.a.json"), ".json");
    }
}

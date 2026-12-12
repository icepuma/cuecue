//! `encoding/toml`, over the `cuecue-encoding` TOML codec.

use cuecue_encoding::{FileId, toml};
use cuecue_eval::builtin::{CallError, Package, Val};
use cuecue_eval::{Kind, Pos};

use crate::data::{from_data, to_data};
use crate::encoding::json::text;

pub fn package() -> Package {
    Package::new("encoding/toml")
        .func("Marshal", &[Kind::TOP], Kind::STRING, |c| {
            let v = c.arg(0);
            c.check_final(&v)?;
            let d = to_data(c, &v)?;
            let root = d.root().ok_or_else(|| CallError::new("no value"))?;
            toml::encode(root)
                .map(Val::string)
                .map_err(|e| CallError::new(e.message))
        })
        .func("Unmarshal", &[Kind::BYTES], Kind::TOP, |c| {
            let src = text(c, 0)?;
            // Go: `toml.NewDecoder("", ...)`: errors are placed in a file without a name.
            let file = c.source_file("", &src);
            let d = toml::decode(&src, FileId(0)).map_err(|e| {
                let err = CallError::new(e.cue_message(""));
                match e.span {
                    Some(sp) => err.at(Pos {
                        file,
                        offset: sp.start,
                    }),
                    None => err,
                }
            })?;
            match d.root() {
                Some(n) => from_data(c, n, file),
                None => Ok(Val::null()),
            }
        })
}

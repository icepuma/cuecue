//! `encoding/csv`.

use cuecue_encoding::json;
use cuecue_eval::Kind;
use cuecue_eval::builtin::{Call, CallError, Package, Val};
use cuecue_stdlib::encoding::csv as cs;

use crate::arg::{std, string_list};
use crate::data::to_data;

/// A cell: strings as they are, anything else as JSON.
fn cell(c: &mut Call<'_>, v: &Val) -> Result<String, CallError> {
    if c.kind_of(v) == Kind::STRING {
        return c.as_string(v);
    }
    let d = to_data(c, v)?;
    let root = d.root().ok_or_else(|| CallError::new("no value"))?;
    Ok(json::encode(root, "", false))
}

pub fn package() -> Package {
    Package::new("encoding/csv")
        .func("Encode", &[Kind::TOP], Kind::STRING, |c| {
            let mut rows = Vec::new();
            for row in c.list(0)? {
                let cells = c.as_list(&row)?;
                rows.push(
                    cells
                        .iter()
                        .map(|v| cell(c, v))
                        .collect::<Result<Vec<_>, _>>()?,
                );
            }
            Ok(Val::string(cs::encode(rows)))
        })
        .func("Decode", &[Kind::BYTES], Kind::LIST, |c| {
            let recs = cs::decode(&c.bytes(0)?).map_err(std)?;
            let rows = recs.iter().map(|r| string_list(c, r)).collect();
            Ok(c.make_list(rows))
        })
}

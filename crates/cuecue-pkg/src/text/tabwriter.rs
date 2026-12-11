//! `text/tabwriter`.

use cuecue_eval::Kind;
use cuecue_eval::builtin::{CallError, Package, Val};
use cuecue_stdlib::tabwriter as tw;

pub fn package() -> Package {
    Package::new("text/tabwriter").func("Write", &[Kind::TOP], Kind::STRING, |c| {
        let v = c.arg(0);
        let k = c.kind_of(&v);
        if k == Kind::STRING || k == Kind::BYTES {
            return Ok(Val::string(tw::write(&c.as_bytes(&v)?)));
        }
        if k == Kind::LIST {
            let lines = c
                .as_list(&v)?
                .iter()
                .map(|e| c.as_bytes(e))
                .collect::<Result<Vec<_>, _>>()?;
            return Ok(Val::string(tw::write_lines(&lines)));
        }
        Err(CallError::new(format!(
            "tabwriter.Write: unsupported type {}",
            k.name()
        )))
    })
}

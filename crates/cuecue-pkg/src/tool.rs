//! `tool/*`: the task schemas of `cue cmd`.
//!
//! These packages only declare CUE: running a task (`exec.Run`, `file.Read`, `http.Do`, ...) is
//! host I/O, so the evaluator gives them no behaviour. Hosts that run commands implement the
//! tasks by their `$id` (e.g. `"tool/exec.Run"`).

use cuecue_eval::builtin::Package;

/// `tool/cli`.
pub fn cli() -> Package {
    Package::new("tool/cli")
}

/// `tool/exec`.
pub fn exec() -> Package {
    Package::new("tool/exec")
}

/// `tool/file`.
pub fn file() -> Package {
    Package::new("tool/file")
}

/// `tool/http`.
pub fn http() -> Package {
    Package::new("tool/http")
}

/// `tool/os`.
pub fn os() -> Package {
    Package::new("tool/os")
}

//! Formatting directives for CUE values.
use crate::{Context, Value};

mod scalar;

/// A Go fmt directive for a CUE value. The default is `%v`.
#[derive(Clone, Copy, Debug)]
#[expect(clippy::struct_excessive_bools, reason = "independent fmt flags")]
pub struct ValueFormat {
    /// Output verb. Use `c` for docs and `a` for docs, hidden fields and attributes.
    pub verb: char,
    /// Minimum numeric width or number of indentation levels before each line.
    pub width: Option<usize>,
    /// Integer precision or spaces per indentation level.
    pub precision: Option<usize>,
    /// Select defaults or print a numeric sign.
    pub plus: bool,
    /// Reserve a space for a positive sign.
    pub space: bool,
    /// Print a definition or a base prefix.
    pub alternate: bool,
    /// Pad numbers with zeroes.
    pub zero: bool,
    /// Simplify CUE or align numbers to the left.
    pub left: bool,
}

impl Default for ValueFormat {
    fn default() -> Self {
        Self {
            verb: 'v',
            width: None,
            precision: None,
            plus: false,
            space: false,
            alternate: false,
            zero: false,
            left: false,
        }
    }
}

impl Context {
    /// Format a CUE value as in Go's `fmt.Sprint(v)`.
    pub fn format(&mut self, v: Value) -> String {
        if self.rt.is_zero(v.vertex(self.id)) {
            return "<nil>".into();
        }
        self.format_cue(v, ValueFormat::default())
    }

    /// Format a value as in Go's `Value.Format`. The `s` verb can return non-UTF-8 bytes.
    pub fn format_with(&mut self, v: Value, opts: ValueFormat) -> Vec<u8> {
        if self.rt.is_zero(v.vertex(self.id)) {
            return b"<nil>".to_vec();
        }
        self.format_scalar(v, opts)
            .unwrap_or_else(|| self.format_cue(v, opts).into_bytes())
    }
}

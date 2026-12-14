use crate::{Context, Value};

impl Context {
    /// Go's `Value.Len`: count Unicode code points in a string, bytes in a byte
    /// sequence, or elements in a list. A list with an open tail returns an
    /// integer lower bound. Other values return an error value.
    pub fn len(&mut self, v: Value) -> Value {
        v.with_vertex(self.rt.len(v.vertex(self.id)))
    }
}

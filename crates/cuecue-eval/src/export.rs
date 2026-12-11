//! Export to JSON (`cue export --out json`): regular fields only, every value concrete.

use std::fmt::Write as _;
use std::sync::Arc;

use crate::engine::Engine;
use crate::error::{Bottom, ErrCode};
use crate::ir::ArcType;
use crate::kind::DefaultMode;
use crate::label::Label;
use crate::store::VertexId;
use crate::value::Value;

/// An error found while exporting, with the path where it occurred.
#[derive(Clone, Debug)]
pub struct ExportError {
    pub path: Vec<Label>,
    pub err: Arc<Bottom>,
}

struct Exporter<'a> {
    eng: &'a mut Engine,
    out: String,
    errs: Vec<ExportError>,
}

impl Engine {
    /// Exports `v` as compact JSON, or returns every error found.
    pub fn export_json(&mut self, v: VertexId) -> Result<String, Vec<ExportError>> {
        self.finalize(v);
        let path = self.path_of(v);
        let mut x = Exporter {
            eng: self,
            out: String::new(),
            errs: Vec::new(),
        };
        x.vertex(v, &path);
        if x.errs.is_empty() {
            Ok(x.out)
        } else {
            Err(x.errs)
        }
    }
}

impl Exporter<'_> {
    fn err(&mut self, path: &[Label], err: Arc<Bottom>) {
        if self
            .errs
            .iter()
            .any(|e| e.path == path && e.err.msg == err.msg)
        {
            return;
        }
        self.errs.push(ExportError {
            path: path.to_vec(),
            err,
        });
    }

    fn incomplete(&mut self, path: &[Label], v: &Value, w: Option<VertexId>) {
        let s = self.eng.fmt_value(v);
        let mut b = Bottom::incomplete(format!("incomplete value {s}"));
        if let Some(w) = w {
            let w = self.eng.store.deref(w);
            b = b.at_all(&self.eng.store.v(w).pos.clone());
            if b.pos.is_empty() {
                b = b.at_all(&self.eng.conjunct_positions(w));
            }
        }
        self.err(path, b.arc());
    }

    fn vertex(&mut self, v: VertexId, path: &[Label]) {
        self.eng.finalize(v);
        let w = self.eng.store.deref(v);
        let x = self.eng.store.v(w);
        if let Some(e) = x.err.clone() {
            self.err(path, e);
            return;
        }
        if x.is_disjunction {
            let ds = x.disjuncts().to_vec();
            let defaults: Vec<_> = ds.iter().filter(|d| d.mode == DefaultMode::Is).collect();
            if defaults.len() == 1 {
                let d = defaults[0].value.clone();
                self.value(&d, path);
            } else {
                self.incomplete(path, &Value::Vertex(w), Some(w));
            }
            return;
        }
        if x.is_list {
            self.out.push('[');
            let arcs = x.arcs.clone();
            let mut first = true;
            for a in arcs {
                let label = self.eng.store.v(a).label;
                if label.as_index().is_none() {
                    self.other_arc(a, path);
                    continue;
                }
                if !first {
                    self.out.push(',');
                }
                first = false;
                let p = child(path, label);
                self.vertex(a, &p);
            }
            self.out.push(']');
            return;
        }
        if x.is_struct {
            self.out.push('{');
            let arcs = x.arcs.clone();
            let mut first = true;
            for a in arcs {
                let ax = self.eng.store.v(a);
                let (label, at) = (ax.label, ax.arc_type);
                if !label.is_regular() {
                    self.other_arc(a, path);
                    continue;
                }
                let p = child(path, label);
                match at {
                    ArcType::Member => {}
                    ArcType::Required => {
                        let pos = self.eng.conjunct_positions(a);
                        let b =
                            Bottom::incomplete("field is required but not present").at_all(&pos);
                        self.err(&p, b.arc());
                        continue;
                    }
                    _ => continue,
                }
                if !first {
                    self.out.push(',');
                }
                first = false;
                write_string(&mut self.out, &label.name(&self.eng.int));
                self.out.push(':');
                self.vertex(a, &p);
            }
            self.out.push('}');
            return;
        }
        // Definitions and hidden fields of a scalar (embedded scalars) are still checked.
        let arcs = x.arcs.clone();
        for a in arcs {
            self.other_arc(a, path);
        }
        let val = self.eng.value_of(w);
        if matches!(val, Value::Vertex(x) if x == w) {
            self.incomplete(path, &val, Some(w));
        } else {
            self.value(&val, path);
        }
    }

    /// Checks definitions and hidden fields for errors without exporting them.
    fn other_arc(&mut self, a: VertexId, path: &[Label]) {
        if self.eng.store.v(a).arc_type != ArcType::Member {
            return;
        }
        let label = self.eng.store.v(a).label;
        let p = child(path, label);
        self.check(a, &p);
    }

    fn check(&mut self, a: VertexId, path: &[Label]) {
        self.eng.finalize(a);
        let w = self.eng.store.deref(a);
        let x = self.eng.store.v(w);
        if let Some(e) = x.err.clone() {
            if e.code != ErrCode::Incomplete && e.code != ErrCode::Cycle {
                self.err(path, e);
            }
            return;
        }
        let arcs = x.arcs.clone();
        for c in arcs {
            if self.eng.store.v(c).arc_type == ArcType::Member {
                let label = self.eng.store.v(c).label;
                let p = child(path, label);
                self.check(c, &p);
            }
        }
    }

    fn value(&mut self, v: &Value, path: &[Label]) {
        match v {
            Value::Null => self.out.push_str("null"),
            Value::Bool(b) => self.out.push_str(if *b { "true" } else { "false" }),
            Value::Num(n) => {
                let _ = n.write_json(&mut self.out);
            }
            Value::Str(s) => write_string(&mut self.out, s),
            Value::Bytes(b) => {
                let enc = base64(b);
                write_string(&mut self.out, &enc);
            }
            Value::Vertex(w) => self.vertex(*w, path),
            Value::Bottom(b) => self.err(path, b.clone()),
            other => self.incomplete(path, other, None),
        }
    }
}

fn child(path: &[Label], l: Label) -> Vec<Label> {
    let mut p = path.to_vec();
    p.push(l);
    p
}

/// Writes a JSON string literal.
pub(crate) fn write_string(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn base64(b: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::new();
    for ch in b.chunks(3) {
        let n = (u32::from(ch[0]) << 16)
            | (u32::from(*ch.get(1).unwrap_or(&0)) << 8)
            | u32::from(*ch.get(2).unwrap_or(&0));
        for i in 0..4 {
            if i <= ch.len() {
                s.push(T[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                s.push('=');
            }
        }
    }
    s
}

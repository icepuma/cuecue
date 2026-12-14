//! Values decoded from data as expressions: Go's decoders (`json.Unmarshal`, the YAML and
//! TOML decoders) return an AST positioned in the data, which is compiled and evaluated, so
//! errors about its parts report positions in the data and print it as written.

use crate::builtin::{Call, CallError, Val};
use crate::ir::{ArcType, Decl, ExprId, Ir, ListElem, Pos, StructLit};
use crate::label::Label;
use crate::store::ConjExpr;
use crate::value::Value;

/// An expression of decoded data, positioned in it (Go's decoders return such an AST).
#[derive(Clone, Copy, Debug)]
pub struct Lit(ExprId);

impl Call<'_> {
    /// The file of source `src` named `name`, which data is decoded from: positions in it
    /// are reported as `name:line:col`, or `line:col` if the name is empty.
    pub fn source_file(&mut self, name: &str, src: &str) -> u32 {
        self.eng.decoded_file(name, src)
    }

    /// Scalar `v` written at `offset` of `file`.
    ///
    /// # Errors
    ///
    /// `v` is not a scalar.
    pub fn lit(&mut self, v: &Val, file: u32, offset: u32) -> Result<Lit, CallError> {
        let ir =
            v.0.literal_ir()
                .ok_or_else(|| CallError::new("not a scalar"))?;
        Ok(self.add(ir, file, offset))
    }

    /// Compile a decoder's numeric token with its source spelling and position.
    ///
    /// # Errors
    ///
    /// Invalid numbers are reported at the token in the decoded file.
    pub fn lit_number(&mut self, text: &str, file: u32, offset: u32) -> Result<Lit, CallError> {
        let pos = Pos { file, offset };
        let n = crate::num::compile_literal(text).map_err(|e| CallError::new(e).at(pos))?;
        Ok(Lit(self.eng.prog.add_number(n, text, pos)))
    }

    /// The list literal `[items...]` at `offset` of `file`.
    pub fn lit_list(&mut self, items: &[Lit], file: u32, offset: u32) -> Lit {
        let elems = items.iter().map(|l| ListElem::Expr(l.0)).collect();
        let open_data = self.eng.prog.open_lists.contains(&file);
        self.add(
            Ir::List {
                elems,
                rest: None,
                open_data,
            },
            file,
            offset,
        )
    }

    /// The struct literal `{fields...}` at `offset` of `file`, each field `(name, key offset,
    /// value)` with its label at its key's offset (errors about a field, such as `field not
    /// allowed`, report its label); fields of the same name unify.
    pub fn lit_struct(&mut self, fields: &[(String, u32, Lit)], file: u32, offset: u32) -> Lit {
        let decls = fields
            .iter()
            .map(|(k, at, v)| {
                (self.eng.prog.label_pos).insert(v.0, Pos { file, offset: *at });
                Decl::Field {
                    label: Label::string(&mut self.eng.int, k),
                    arc: ArcType::Member,
                    value: v.0,
                }
            })
            .collect();
        let s = self.eng.prog.add_struct(StructLit {
            decls,
            ..StructLit::default()
        });
        self.add(Ir::Struct(s), file, offset)
    }

    /// `x & path.name(args...)` at `offset` of `file`, as the TOML decoder writes a datetime
    /// (`"…" & time.Format(layout)`).
    ///
    /// # Errors
    ///
    /// There is no builtin `path.name`.
    pub fn lit_and_call(
        &mut self,
        x: Lit,
        (path, name): (&str, &str),
        args: &[Lit],
        file: u32,
        offset: u32,
    ) -> Result<Lit, CallError> {
        let f = self
            .eng
            .registry
            .lookup(path, name)
            .ok_or_else(|| CallError::new(format!("no builtin {path}.{name}")))?;
        let func = self.add(Ir::Builtin(f), file, offset);
        let args: Vec<ExprId> = args.iter().map(|l| l.0).collect();
        let labels = vec![None; args.len()];
        let call = self.add(
            Ir::Call {
                func: func.0,
                args,
                labels,
                partial: false,
            },
            file,
            offset,
        );
        Ok(self.add(Ir::Unify(x.0, call.0), file, offset))
    }

    /// The value of `l`.
    pub fn lit_value(&mut self, l: Lit) -> Val {
        Val(Value::Vertex(self.decoded_vertex(l)))
    }

    fn decoded_vertex(&mut self, l: Lit) -> crate::store::VertexId {
        let env = self.eng.root_env();
        let value = self.eng.eval_expr(l.0, env);
        let pos = self.eng.prog.pos(l.0);
        if let Value::Vertex(v) = value {
            return v;
        }
        // adt.ToVertex wraps an already evaluated scalar without
        // scheduling a reference back to its expression.
        let v = self.eng.store.new_vertex(Label::index(0), None);
        let x = self.eng.store.vm(v);
        x.arc_type = ArcType::Member;
        x.status = crate::store::Status::Final;
        x.kind = value.scalar_kind();
        x.scalar = Some(value);
        x.scalar_pos = pos;
        x.pos.push(pos);
        if self.eng.prog.lit_text(l.0).is_some() {
            x.extra().literal = Some(l.0);
        }
        v
    }

    /// Compile a data document as a file with one embedded expression.
    ///
    /// # Errors
    ///
    /// Returns errors in the file before checking the schema.
    pub fn compile_literal(&mut self, l: Lit) -> Result<Val, CallError> {
        let s = self.eng.prog.add_struct(StructLit {
            decls: vec![Decl::Embed(l.0)],
            ..StructLit::default()
        });
        let file = self.eng.prog.add(Ir::Struct(s), Pos::NONE);
        self.eng.prog.file_lits.insert(file);
        let env = self.eng.root_env();
        let v = self.eng.temp_vertex(ConjExpr::Expr(file), env);
        self.eng.compile_data_root(v);
        self.checked_root(v)
    }

    /// Build a separate data root for schema validation (Go's Context.BuildExpr).
    ///
    /// # Errors
    ///
    /// Returns errors in the decoded document before checking the schema.
    pub fn build_literal(&mut self, l: Lit) -> Result<Val, CallError> {
        let v = if matches!(self.eng.prog.ir(l.0), Ir::Struct(_) | Ir::List { .. }) {
            let env = self.eng.root_env();
            let v = self.eng.temp_vertex(ConjExpr::Expr(l.0), env);
            self.eng.build_data_root(v);
            v
        } else {
            self.decoded_vertex(l)
        };
        self.checked_root(v)
    }

    fn checked_root(&self, v: crate::store::VertexId) -> Result<Val, CallError> {
        if let Some((_, b)) = self.eng.fault(v) {
            return Err(CallError::from_bottom(&b));
        }
        Ok(Val(Value::Vertex(v)))
    }

    fn add(&mut self, ir: Ir, file: u32, offset: u32) -> Lit {
        Lit(self.eng.prog.add(ir, Pos { file, offset }))
    }
}

impl Value {
    pub(crate) fn literal_ir(&self) -> Option<Ir> {
        Some(match self {
            Value::Null => Ir::Null,
            Value::Bool(b) => Ir::Bool(*b),
            Value::Num(n) => Ir::Num(n.clone()),
            Value::Str(s) => Ir::Str(s.clone()),
            Value::Bytes(b) => Ir::Bytes(b.clone()),
            _ => return None,
        })
    }
}

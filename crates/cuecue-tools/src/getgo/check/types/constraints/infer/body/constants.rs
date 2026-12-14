//! go/types.declStmt checks each constant before adding the names of the
//! current specification to the block scope.
use super::{Body, Context, Local, Spec, Token};
use crate::getgo::check::{const_specs, types::constraints::constant_type};
use crate::getgo::render::LocalConstant;

impl<'a> Body<'a> {
    pub(super) fn constants(&mut self, c: &mut Context<'a>, specs: &'a [Spec], start: usize) {
        let outer = (c.iota, c.inherited);
        for (iota, (spec, init)) in const_specs(specs).enumerate() {
            c.file.check_arity(spec, Some(init), c.errors);
            let (Spec::Value { names, .. }, Spec::Value { typ, values, .. }) = (spec, init) else {
                continue;
            };
            let top = self.delayed.len();
            c.iota = iota;
            let mut locals = Vec::with_capacity(names.len());
            for (index, id) in names.iter().enumerate() {
                locals.push(Local {
                    kind: "constant",
                    id,
                    typ: None,
                    init: None,
                    used: true,
                    type_spec: None,
                    constant: Some(LocalConstant::default()),
                });
                c.inherited = None;
                if let Some(t) = typ {
                    if !self.operand(c, t, "type") {
                        continue;
                    }
                    let ty = c.ty(t);
                    if ty.invalid_underlying() {
                        continue;
                    }
                    if !constant_type(&ty) {
                        c.error(t.pos(), format!("invalid constant type {}", ty.text()));
                        continue;
                    }
                    // A valid explicit type survives an invalid initializer.
                    locals[index].typ = Some(t);
                }
                let Some(x) = values.get(index) else { continue };
                c.inherited = (x.pos() < id.pos()).then(|| id.pos());
                if self.operand(c, x, "constant")
                    && let Some(arg) = Self::single_value(c, x)
                {
                    let before = c.errors.len();
                    c.init(x, typ.as_ref(), Token::Const, 1);
                    if c.errors.len() == before
                        && let Some(value) = c.e.local_constant(&c.ty(x), arg.untyped, typ.as_ref())
                    {
                        locals[index].typ = Some(typ.as_ref().unwrap_or(arg.ty.x));
                        locals[index].constant = Some(value);
                    }
                }
            }
            (c.iota, c.inherited) = outer;
            self.process_delayed(c, top);
            for local in locals {
                self.declare(c, start, local);
            }
        }
    }
}

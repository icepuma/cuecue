use std::sync::Arc;

use super::Transfer;
use crate::builtin::FuncId;
use crate::error::{Bottom, MessageArg, MessageNode};
use crate::value::{FuncType, Value};

impl Transfer<'_> {
    pub(crate) fn call_id(&mut self, id: u32) -> u32 {
        *self.calls.entry(id).or_insert_with(|| {
            self.dst.next_call += 1;
            self.dst.next_call
        })
    }

    pub(crate) fn func_type(&mut self, t: FuncType) -> FuncType {
        let mapped = FuncType {
            lit: self.expr(t.lit),
            env: self.env(t.env),
        };
        if self.src.defaults_checked.contains(&t) {
            self.dst.defaults_checked.insert(mapped);
        }
        mapped
    }

    pub(crate) fn value(&mut self, mut value: Value) -> Value {
        match &mut value {
            Value::Vertex(id) => *id = self.vertex(*id),
            Value::Bottom(err) => *err = self.bottom(err.clone()),
            Value::Bound(_, inner, src) => {
                *src = self.pos(*src);
                *inner = Arc::new(self.value((**inner).clone()));
            }
            Value::Validator(v) => {
                let v = Arc::make_mut(v);
                v.func = self.builtin(v.func);
                v.close = self.close(v.close);
                if let Some((xs, env)) = &mut v.schemas {
                    for e in xs {
                        *e = self.expr(*e);
                    }
                    *env = self.env(*env);
                }
                v.args = std::mem::take(&mut v.args)
                    .into_iter()
                    .map(|a| self.value(a))
                    .collect();
                v.src = self.pos(v.src);
                for p in &mut v.arg_pos {
                    *p = self.pos(*p);
                }
            }
            Value::Func(id, types) => {
                *id = self.builtin(*id);
                if let Some(types) = types {
                    for t in Arc::make_mut(types) {
                        *t = self.func_type(*t);
                    }
                }
            }
            Value::Fn(f) => {
                let f = Arc::make_mut(f);
                f.head = self.func_type(f.head);
                for t in &mut f.types {
                    *t = self.func_type(*t);
                }
                for (e, env) in f.args.iter_mut().flatten() {
                    *e = self.expr(*e);
                    *env = self.env(*env);
                }
                for id in &mut f.born {
                    *id = self.call_id(*id);
                }
            }
            Value::Top
            | Value::Null
            | Value::Bool(_)
            | Value::Num(_)
            | Value::Str(_)
            | Value::Bytes(_)
            | Value::Basic(_) => {}
        }
        value
    }

    pub(crate) fn bottom(&mut self, mut err: Arc<Bottom>) -> Arc<Bottom> {
        if err.is_placeholder() {
            return err;
        }
        let b = Arc::make_mut(&mut err);
        for p in &mut b.pos {
            *p = self.pos(*p);
        }
        for label in b.path.iter_mut().flatten() {
            *label = self.label(*label);
        }
        for child in &mut b.children {
            *child = crate::grow_stack(|| self.bottom(child.clone()));
        }
        if let Some(d) = &mut b.deferred {
            d.disjunction = d.disjunction.map(|id| self.vertex(id));
            d.lookup_node = d.lookup_node.map(|id| self.vertex(id));
            d.value_wait = d.value_wait.map(|id| self.vertex(id));
            for label in d.relative.iter_mut().flatten() {
                *label = self.label(*label);
            }
            if let Some(msg) = &mut d.message {
                for arg in &mut msg.args {
                    match arg {
                        MessageArg::Vertex(v)
                        | MessageArg::BaseValue { source: v, .. }
                        | MessageArg::Terms(v)
                        | MessageArg::Node(_, MessageNode::Vertex(v)) => *v = self.vertex(*v),
                        MessageArg::Node(_, MessageNode::Expression(e, _)) => *e = self.expr(*e),
                        MessageArg::Node(_, MessageNode::Builtin(f)) => *f = self.builtin(*f),
                        MessageArg::Scalar(_) => {}
                    }
                }
            }
        }
        err
    }

    pub(crate) fn builtin(&mut self, id: FuncId) -> FuncId {
        *self.builtins.entry(id).or_insert_with(|| {
            let f = self.src.registry.func(id).expect("registered builtin");
            self.dst
                .registry
                .find_func(f)
                .unwrap_or_else(|| Arc::make_mut(&mut self.dst.registry).push_func(f.clone()))
        })
    }

    pub(crate) fn builtin_pkg(&mut self, index: usize) -> usize {
        if let Some(&id) = self.builtin_pkgs.get(&index) {
            return id;
        }
        let registry = &self.src.registry;
        let members = registry
            .package_members(index)
            .iter()
            .map(|(name, v)| (name.clone(), self.value(v.clone())))
            .collect();
        let id = Arc::make_mut(&mut self.dst.registry).import_package(registry, index, members);
        self.builtin_pkgs.insert(index, id);
        id
    }
}

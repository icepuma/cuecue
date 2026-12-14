//! Compile JSON data directly into host expressions, without a second syntax tree.
use std::collections::HashMap;

use cuecue_encoding::{Kind, NodeRef};
use cuecue_eval::{HostExpr, Runtime, grow_stack};

use crate::{Context, Error, Value};

impl Context {
    /// Compile one JSON document as data without retaining source positions.
    /// Identical containers share one value. Use [`Context::compile_str`] for
    /// source diagnostics and file loading.
    pub fn compile_json(&mut self, src: &str) -> Result<Value, Error> {
        let src = crate::data::strip_bom(src);
        let data = cuecue_encoding::json::decode(src, cuecue_encoding::FileId(0))
            .map_err(|e| Error::msg(e.message))?;
        let root = data.root().ok_or_else(|| Error::msg("empty JSON"))?;
        let mut compiler = Compiler {
            rt: &mut self.rt,
            src,
            containers: HashMap::new(),
        };
        let expr = compiler.value(root)?;
        Ok(self.id.value(self.rt.host_fill(&[], expr)))
    }
}

struct Compiler<'a, 's> {
    rt: &'a mut Runtime,
    src: &'s str,
    containers: HashMap<&'s str, HostExpr>,
}

impl Compiler<'_, '_> {
    fn value(&mut self, node: NodeRef<'_, '_>) -> Result<HostExpr, Error> {
        match node.kind() {
            Kind::Null => Ok(self.rt.host_null()),
            Kind::Bool(v) => Ok(self.rt.host_bool(*v)),
            Kind::String(s) => Ok(self.rt.host_string(s)),
            Kind::Int(s) | Kind::Float(s) => self
                .rt
                .host_number(s)
                .map_err(|e| Error::msg(e.to_string())),
            Kind::List(_) | Kind::Map(_) => grow_stack(|| self.container(node)),
            _ => Err(Error::msg("invalid JSON value")),
        }
    }

    fn container(&mut self, node: NodeRef<'_, '_>) -> Result<HostExpr, Error> {
        let span = node.span();
        let text = &self.src[span.start as usize..span.end as usize];
        if let Some(&expr) = self.containers.get(text) {
            return Ok(expr);
        }
        let expr = if matches!(node.kind(), Kind::List(_)) {
            let mut items = Vec::with_capacity(node.items().len());
            for item in node.items() {
                items.push(self.value(item)?);
            }
            self.rt.host_list(&items)
        } else {
            let mut fields = Vec::with_capacity(node.entries().len());
            for (key, value) in node.entries() {
                fields.push((key.as_str().expect("JSON key"), self.value(value)?));
            }
            self.rt.host_struct(&fields)
        };
        let shared = self.rt.host_shared(expr);
        self.containers.insert(text, shared);
        Ok(shared)
    }
}

//! CUE code actions. A deferred action carries its request so that resolution
//! can check the current buffer and use its current document version.
use super::{
    braces, organize,
    session::{Session, diff, offset},
};
use serde_json::{Value, json};

const ADD: &str = "refactor.rewrite.convertToStruct";
const REMOVE: &str = "refactor.rewrite.convertFromStruct";
const TOGGLE: &str = "refactor.rewrite.convertToFromStruct";
const IMPORTS: &str = "source.organizeImports";

pub(super) fn newline(src: &str) -> &'static str {
    if src
        .split_once('\n')
        .is_some_and(|(first, _)| first.ends_with('\r'))
    {
        "\r\n"
    } else {
        "\n"
    }
}

impl Session {
    pub(super) fn action_capability(&mut self, caps: &Value) -> Value {
        self.delay_actions = caps["dataSupport"] == true
            && caps["resolveSupport"]["properties"]
                .as_array()
                .is_some_and(|props| props.iter().any(|v| v == "edit"));
        if caps["codeActionLiteralSupport"]["codeActionKind"]["valueSet"]
            .as_array()
            .is_some_and(|kinds| !kinds.is_empty())
        {
            json!({"codeActionKinds":[REMOVE,TOGGLE,ADD],"resolveProvider":true})
        } else {
            json!(true)
        }
    }

    // A selection request needs only the available kinds. Resolve one
    // kind against the latest document and compute just that edit.
    fn available(&self, uri: &str, p: &Value, resolve: Option<&str>) -> Vec<Value> {
        let mut actions = Vec::new();
        let Some(doc) = self.docs.get(uri) else {
            return actions;
        };
        let src = &doc.text;
        let (file, errors, _) = cuecue_tools::SourceFile::parse_partial(src, None);
        let delay = resolve.is_none() && self.delay_actions;
        let edit = |text: String| json!({"documentChanges":[{"textDocument":{"uri":uri,"version":doc.version},"edits":diff(src,&text)}]});
        let mut add = |kind: &str, title: &str, change: &Value| {
            if resolve.is_some_and(|k| k != kind) {
                return;
            }
            let mut action = json!({"kind":kind,"title":title});
            if kind == TOGGLE {
                action["isPreferred"] = json!(true);
            }
            if delay {
                action["data"] = p.clone();
            } else {
                action["edit"] = change.clone();
            }
            actions.push(action);
        };
        if resolve != Some(IMPORTS)
            && let Some(at) = offset(src, &p["range"]["start"])
            && let Some(target) = braces::target(&file, src, at)
        {
            for (kind, title, remove) in [
                (ADD, "Add surrounding struct braces", false),
                (REMOVE, "Remove surrounding struct braces", true),
            ] {
                let preferred = remove == target.can_remove();
                if (remove && !preferred)
                    || resolve.is_some_and(|k| k != kind && !(preferred && k == TOGGLE))
                {
                    continue;
                }
                let change = if delay {
                    Value::Null
                } else if let Some(text) = target.convert(src, remove) {
                    edit(text)
                } else {
                    continue;
                };
                add(kind, title, &change);
                if preferred {
                    add(TOGGLE, "Toggle surrounding struct braces", &change);
                }
            }
        }
        // A partial parse may make a used import look unused.
        if errors.is_empty() && resolve.is_none_or(|k| k == IMPORTS) {
            if delay {
                add(IMPORTS, "Organize Imports", &Value::Null);
            } else if let Some(text) = organize::organize(src, file) {
                add(IMPORTS, "Organize Imports", &edit(text));
            }
        }
        actions
    }

    pub(super) fn actions(&self, uri: &str, p: &Value) -> Value {
        let actions = self.available(uri, p, None);
        if actions.is_empty() {
            Value::Null
        } else {
            Value::Array(actions)
        }
    }

    pub(super) fn resolve_action(&self, action: &Value) -> Option<Value> {
        let p = &action["data"];
        let uri = p["textDocument"]["uri"].as_str()?;
        let kind = action["kind"].as_str()?;
        if !matches!(kind, ADD | REMOVE | TOGGLE | IMPORTS) {
            return None;
        }
        let mut result = action.clone();
        if let Some(mut found) = self.available(uri, p, Some(kind)).pop() {
            result["edit"] = found["edit"].take();
        } else {
            result.as_object_mut()?.remove("edit");
        }
        Some(result)
    }
}

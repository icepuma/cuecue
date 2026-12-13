//! LSP client settings, shared by initialization and configuration replies.
use serde_json::Value;
use std::collections::BTreeSet;
use std::time::Duration;

#[derive(Clone, Copy)]
pub(super) struct Settings {
    pub subdirs: Option<bool>,
    pub verbose: bool,
    pub delay: Duration,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            subdirs: None,
            verbose: false,
            delay: Duration::from_millis(601),
        }
    }
}

fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Bool(_) => "bool",
        Value::Number(_) => "float64",
        Value::String(_) => "string",
        Value::Null => "<nil>",
        Value::Array(_) => "[]interface {}",
        Value::Object(_) => "map[string]interface {}",
    }
}

impl Settings {
    pub(super) fn apply(&mut self, options: &Value) -> Option<String> {
        if options.is_null() {
            return None;
        }
        let Some(map) = options.as_object() else {
            return Some(format!("Invalid options type {}", type_name(options)));
        };
        let mut errors = Vec::new();
        let mut seen = BTreeSet::new();
        for (key, value) in map {
            let name = key.rsplit('.').next().unwrap_or(key);
            let invalid =
                |expected: &str| format!("invalid type {}, expect {expected}", type_name(value));
            let result =
                match name {
                    "subdirWatchPatterns" => value
                        .as_str()
                        .ok_or_else(|| invalid("string"))
                        .and_then(|s| {
                            self.subdirs = match s.to_ascii_lowercase().as_str() {
                                "on" => Some(true),
                                "off" => Some(false),
                                "auto" => None,
                                _ => return Err(format!("invalid option {s:?} for enum")),
                            };
                            Ok(())
                        }),
                    "diagnosticsDelay" => {
                        value
                            .as_str()
                            .ok_or_else(|| invalid("string"))
                            .and_then(|s| {
                                let ns = cuecue_stdlib::time::parse_duration(s).map_err(|e| {
                                    format!("failed to parse duration {s:?}: {}", e.message())
                                })?;
                                self.delay = Duration::from_nanos(ns.max(0).cast_unsigned());
                                Ok(())
                            })
                    }
                    "verboseWorkDoneProgress" => value
                        .as_bool()
                        .ok_or_else(|| invalid("bool"))
                        .map(|v| self.verbose = v),
                    _ => {
                        errors.push(format!("unexpected setting {name:?}"));
                        continue;
                    }
                };
            if let Err(e) = result {
                errors.push(format!("parsing setting {name:?}: {e}"));
            } else if !seen.insert(name) {
                errors.push(format!(
                    "parsing setting {name:?}: duplicate configuration for {name}"
                ));
            }
        }
        errors.sort();
        (!errors.is_empty()).then(|| errors.join("; "))
    }
}

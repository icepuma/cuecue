//! Argument decoding shared by the per-package dispatchers.

use cuecue_stdlib::StdError;
use cuecue_stdlib::encoding;
use serde_json::Value;

pub(crate) type Res = Result<Value, StdError>;

pub(crate) fn bytes(v: &Value) -> Vec<u8> {
    match v {
        Value::String(s) => s.as_bytes().to_vec(),
        Value::Object(o) if o.contains_key("b") => {
            let h = o["b"].as_str().expect("hex");
            encoding::hex::decode(h.as_bytes()).expect("hex")
        }
        _ => panic!("not bytes: {v}"),
    }
}

pub(crate) fn str(v: &Value) -> &str {
    v.as_str().unwrap_or_else(|| panic!("not a string: {v}"))
}

pub(crate) fn int(v: &Value) -> i64 {
    v.as_i64().unwrap_or_else(|| panic!("not an int: {v}"))
}

pub(crate) fn b(x: impl AsRef<[u8]>) -> Value {
    Value::String(encoding::base64::encode(x.as_ref()))
}

pub(crate) fn big(v: &Value) -> dashu_int::IBig {
    v.to_string()
        .parse()
        .unwrap_or_else(|_| panic!("not an int: {v}"))
}

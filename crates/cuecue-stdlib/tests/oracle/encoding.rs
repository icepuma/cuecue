//! `encoding/*` oracle dispatch.

use crate::common::{Res, b, bytes, int, str};
use cuecue_stdlib::{StdError, encoding};
use serde_json::{Value, json};

/// CUE's error for a non-`null` encoding argument, as the evaluator words it.
fn encoding_arg(v: &Value) -> Result<(), StdError> {
    let detail = match v {
        Value::Null => return Ok(()),
        Value::String(s) => format!("cannot use value {} (type string) as null", json!(s)),
        _ => format!("cannot use value {} (type struct) as null", str(&v["cue"])),
    };
    Err(encoding::base64::unsupported_encoding(&detail))
}

/// The CSV cells of a CUE list of lists: strings verbatim, other values as compact JSON.
fn csv_rows(v: &Value) -> Vec<Vec<String>> {
    let rows: Value = serde_json::from_str(str(&v["cue"])).expect("json");
    let cell = |c: &Value| c.as_str().map_or_else(|| c.to_string(), str::to_owned);
    let rows = rows.as_array().expect("rows");
    rows.iter()
        .map(|r| r.as_array().expect("row").iter().map(cell).collect())
        .collect()
}

pub(crate) fn call(name: &str, a: &[Value]) -> Option<Res> {
    Some(match name {
        "base64.EncodedLen" => Ok(json!(encoding::base64::encoded_len(int(&a[1])))),
        "base64.DecodedLen" => Ok(json!(encoding::base64::decoded_len(int(&a[1])))),
        "base64.Encode" => {
            encoding_arg(&a[0]).map(|()| json!(encoding::base64::encode(&bytes(&a[1]))))
        }
        "base64.Decode" => encoding_arg(&a[0])
            .and_then(|()| encoding::base64::decode(str(&a[1]).as_bytes()).map(b)),
        "hex.EncodedLen" => Ok(json!(encoding::hex::encoded_len(int(&a[0])))),
        "hex.DecodedLen" => Ok(json!(encoding::hex::decoded_len(int(&a[0])))),
        "hex.Encode" => Ok(json!(encoding::hex::encode(&bytes(&a[0])))),
        "hex.Decode" => encoding::hex::decode(str(&a[0]).as_bytes()).map(b),
        "hex.Dump" => Ok(json!(encoding::hex::dump(&bytes(&a[0])))),
        "csv.Decode" => encoding::csv::decode(&bytes(&a[0])).map(|r| json!(r)),
        "csv.Encode" => Ok(json!(encoding::csv::encode(csv_rows(&a[0])))),
        _ => return None,
    })
}

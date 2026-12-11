//! `uuid` oracle dispatch.

use crate::common::{Res, big, bytes, str};
use cuecue_stdlib::uuid;
use serde_json::{Value, json};

pub(crate) fn call(name: &str, a: &[Value]) -> Option<Res> {
    let f = name.strip_prefix("uuid.")?;
    Some(match f {
        "Valid" => uuid::valid(str(&a[0])).map(|()| json!(str(&a[0]))),
        "Parse" => uuid::parse(str(&a[0])).map(|s| json!(s)),
        "URN" => uuid::urn(str(&a[0])).map(|s| json!(s)),
        "ToInt" => {
            uuid::to_int(str(&a[0])).map(|i| serde_json::from_str(&i.to_string()).expect("number"))
        }
        "Variant" => uuid::variant(str(&a[0])).map(|v| json!(v)),
        "Version" => uuid::version(str(&a[0])).map(|v| json!(v)),
        "FromInt" => uuid::from_int(&big(&a[0])).map(|s| json!(s)),
        "SHA1" => uuid::sha1(str(&a[0]), &bytes(&a[1])).map(|s| json!(s)),
        "MD5" => uuid::md5(str(&a[0]), &bytes(&a[1])).map(|s| json!(s)),
        _ => return None,
    })
}

#![cfg(feature = "serde")]

use std::collections::BTreeMap;

use cuecue::{Context, Error, Kind, Literal};
use serde::{Serialize, Serializer};

struct Bytes<'a>(&'a [u8]);

impl Serialize for Bytes<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_bytes(self.0)
    }
}

#[test]
fn binary_data_is_distinct_from_lists() -> Result<(), Error> {
    let mut ctx = Context::new();
    let data = [0, 0xff, 0x80];
    let bytes = ctx.encode(&Bytes(&data))?;
    assert!(matches!(ctx.literal(bytes), Some(Literal::Bytes(b)) if b == data));
    let list = ctx.encode(&data)?;
    assert_eq!(ctx.export_json(list)?, "[0,255,128]");
    Ok(())
}

#[test]
fn regular_labels_and_field_order() -> Result<(), Error> {
    #[derive(Serialize)]
    struct Record {
        #[serde(rename = "_hidden")]
        first: Option<u16>,
        #[serde(rename = "#Definition")]
        second: bool,
        map: BTreeMap<u32, char>,
    }
    let mut ctx = Context::new();
    let v = ctx.encode(&Record {
        first: None,
        second: true,
        map: BTreeMap::from([(2, 'b'), (10, 'a')]),
    })?;
    assert_eq!(
        ctx.export_json(v)?,
        r##"{"_hidden":null,"#Definition":true,"map":{"10":"a","2":"b"}}"##
    );
    Ok(())
}

#[test]
fn floats_keep_their_kind_and_source_precision() -> Result<(), Error> {
    let mut ctx = Context::new();
    let one = ctx.encode(&1.0_f64)?;
    assert_eq!(ctx.kind(one), Kind::FLOAT);
    let decimal = ctx.encode(&0.1_f32)?;
    assert_eq!(ctx.export_json(decimal)?, "0.1");
    let zero = ctx.encode(&-0.0_f64)?;
    assert_eq!(ctx.kind(zero), Kind::FLOAT);
    assert_eq!(ctx.float64(zero)?.to_bits(), 0.0_f64.to_bits());
    for x in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert!(ctx.encode(&x).is_err());
    }
    Ok(())
}

#[test]
fn json_numbers_keep_all_digits() -> Result<(), Box<dyn std::error::Error>> {
    let input =
        r#"{"int":340282366920938463463374607431768211456,"decimal":0.1000000000000000001}"#;
    let json: serde_json::Value = serde_json::from_str(input)?;
    let mut ctx = Context::new();
    let v = ctx.encode(&json)?;
    assert_eq!(
        ctx.export_json(v)?,
        r#"{"decimal":0.1000000000000000001,"int":340282366920938463463374607431768211456}"#
    );
    Ok(())
}

#[test]
fn invalid_keys_and_number_tokens_return_errors() {
    #[derive(Serialize)]
    #[serde(rename = "$serde_json::private::Number")]
    struct Invalid {
        #[serde(rename = "$serde_json::private::Number")]
        text: &'static str,
    }
    let mut ctx = Context::new();
    assert!(ctx.encode(&BTreeMap::from([((1, 2), true)])).is_err());
    for text in ["0x42", "1K", "null", "1, b:2"] {
        assert!(ctx.encode(&Invalid { text }).is_err(), "{text}");
    }
}

#[test]
fn nesting_limit_matches_host_conversion() -> Result<(), Error> {
    struct Nested(usize);

    impl Serialize for Nested {
        fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            if self.0 == 0 {
                serializer.serialize_bool(true)
            } else {
                serializer.serialize_some(&Nested(self.0 - 1))
            }
        }
    }

    let mut ctx = Context::new();
    let value = ctx.encode(&Nested(10_000))?;
    assert!(ctx.decode::<bool>(value)?);
    let error = ctx.encode(&Nested(10_001)).expect_err("too deep");
    assert!(error.to_string().contains("nesting depth"));
    Ok(())
}

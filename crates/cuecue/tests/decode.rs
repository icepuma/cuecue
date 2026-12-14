#![cfg(feature = "serde")]

use cuecue::{Context, Error};
use serde::Deserialize;
use std::collections::BTreeMap;

fn decode<T: serde::de::DeserializeOwned>(src: &str) -> Result<T, Error> {
    let mut ctx = Context::new();
    let v = ctx.compile_str("decode.cue", &format!("x: {src}"))?;
    let x = ctx.lookup(v, "x").expect("x");
    ctx.decode(x)
}

#[derive(Debug, Deserialize, PartialEq)]
enum Mode {
    Auto,
    Fixed(u16),
    Range(i32, i32),
    Named { label: String },
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    enabled: bool,
    modes: Vec<Mode>,
    #[serde(rename = "raw-data")]
    raw: [u8; 3],
    absent: Option<String>,
    empty: Option<u32>,
    count: Option<u32>,
}

#[test]
fn nested_fields_defaults_and_variants() -> Result<(), Error> {
    let cfg: Config = decode(
        r#"{
        #Default: true
        _private: "ignored"
        enabled: *#Default | false
        modes: ["Auto", {Fixed: 80}, {Range: [-1, 0]}, {Named: {label: "test"}}]
        "raw-data": '\x00\x80\xff'
        absent?: string
        empty: null
        count: 2 + 3
    }"#,
    )?;
    assert!(cfg.enabled);
    assert_eq!(
        cfg.modes,
        [
            Mode::Auto,
            Mode::Fixed(80),
            Mode::Range(-1, 0),
            Mode::Named {
                label: "test".into()
            },
        ]
    );
    assert_eq!(cfg.raw, [0, 128, 255]);
    assert_eq!(cfg.absent, None);
    assert_eq!(cfg.empty, None);
    assert_eq!(cfg.count, Some(5));
    Ok(())
}

#[test]
fn binary_values_and_sequence_lengths() -> Result<(), Error> {
    assert_eq!(decode::<Vec<u8>>(r"'\x00\xff'")?, [0, 255]);
    assert_eq!(decode::<Vec<u8>>("[1, 2]")?, [1, 2]);
    assert!(decode::<[u8; 1]>("'ab'").is_err());
    assert!(decode::<[u8; 3]>("'ab'").is_err());
    assert!(decode::<(u8, u8)>("[1, 2, 3]").is_err());
    assert!(decode::<Mode>("{Range: [1, 2, 3]}").is_err());
    assert!(decode::<Mode>("{Auto: null, Fixed: 1}").is_err());
    Ok(())
}

#[test]
fn map_keys_are_converted_only_in_key_position() -> Result<(), Error> {
    #[derive(Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd)]
    struct Id(i16);

    let data: BTreeMap<Id, String> = decode(r#"{"-1": "a", "200": "b"}"#)?;
    assert_eq!(data[&Id(-1)], "a");
    assert_eq!(data[&Id(200)], "b");
    assert!(decode::<BTreeMap<u8, i32>>(r#"{"256": 0}"#).is_err());
    assert!(decode::<BTreeMap<String, i32>>(r#"{x: "1"}"#).is_err());
    Ok(())
}

#[test]
fn exact_integer_and_float_ranges() -> Result<(), Error> {
    assert_eq!(decode::<u128>(&u128::MAX.to_string())?, u128::MAX);
    assert_eq!(decode::<i128>(&i128::MIN.to_string())?, i128::MIN);
    assert_eq!(decode::<u64>(&u64::MAX.to_string())?, u64::MAX);
    assert!(decode::<u64>("18446744073709551616").is_err());
    assert!(decode::<u8>("256").is_err());
    assert!(decode::<u8>("-1").is_err());
    assert!(decode::<i64>("1.0").is_err());
    assert_eq!(decode::<f32>("1.25")?.to_bits(), 1.25f32.to_bits());
    assert_eq!(decode::<f64>("42")?.to_bits(), 42f64.to_bits());
    assert!(decode::<f32>("1e40").is_err());
    assert!(decode::<f32>("1e-50").is_err());
    assert!(decode::<f64>("1e400").is_err());
    assert!(decode::<f64>("1e-500").is_err());
    Ok(())
}

#[test]
fn cue_errors_keep_their_paths() {
    let err = decode::<BTreeMap<String, i32>>("{n: int}").expect_err("incomplete");
    assert!(err.is_incomplete());
    assert_eq!(err.diagnostics[0].path, "x.n");
    assert!(decode::<i32>("1 & 2").is_err());
    assert!(decode::<Mode>(r#""Unknown""#).is_err());
}

#[test]
fn float_roundtrip_preserves_extrema_and_signed_zero() -> Result<(), Error> {
    let mut ctx = Context::new();
    for x in [f32::MAX, f32::from_bits(1), -0.0] {
        let v = ctx.encode(&x)?;
        assert_eq!(ctx.decode::<f32>(v)?.to_bits(), x.to_bits());
    }
    for x in [f64::MAX, f64::from_bits(1), -0.0] {
        let v = ctx.encode(&x)?;
        assert_eq!(ctx.decode::<f64>(v)?.to_bits(), x.to_bits());
    }
    Ok(())
}

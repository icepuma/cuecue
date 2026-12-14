//! Validation results from Go CUE v0.18.0.
use cuecue::{Context, Error, ValidateOptions};

#[test]
fn validate_all_option_combinations() -> Result<(), Error> {
    // The column index is the bit mask for Concrete, Final and DisallowCycles.
    // A dot means validation succeeded. An x means Go reported an error.
    for (source, results) in [
        ("x:int", ".x.x.x.x"),
        ("x!:int", ".xxx.xxx"),
        ("x?:int", "........"),
        ("x: *3|int", "........"),
        ("x:x+1", ".xxxxxxx"),
        ("#D:{x!:int}", "........"),
        ("#D:{x:x+1}", "....xxxx"),
        ("_x:_x+1", "....xxxx"),
        ("a:b,b:a", ".x.x.x.x"),
        ("a:b+1,b:a-1", ".xxxxxxx"),
        ("a:1&2", "xxxxxxxx"),
        ("x: [int,...int]", ".x.x.x.x"),
        ("x: [1, ...int]", "........"),
        ("x: {a!:int}|{b!:int}", ".x.x.x.x"),
        ("#D:{a!:int}, x:#D", ".xxx.xxx"),
        ("x: int, y!:int, z:z+1", ".xxxxxxx"),
        ("a: {x: 1, y!: bool}, b: a", ".xxx.xxx"),
        ("x?: {a!:int}", "........"),
        ("x: _|_", "xxxxxxxx"),
        ("x: {a: int}, y: x.a+1", ".x.x.x.x"),
    ] {
        assert_eq!(results.len(), 8);
        for (mask, result) in results.bytes().enumerate() {
            let mut ctx = Context::new();
            let v = ctx.compile_str("in.cue", source)?;
            let options = ValidateOptions {
                concrete: mask & 1 != 0,
                final_data: mask & 2 != 0,
                disallow_cycles: mask & 4 != 0,
            };
            let actual = ctx.validate_with(v, options);
            assert_eq!(
                actual.is_ok(),
                result == b'.',
                "{source} {options:?} {actual:?}"
            );
        }
    }
    Ok(())
}

#[test]
fn validation_modes_preserve_error_paths_and_order() -> Result<(), Error> {
    let mut ctx = Context::new();
    let root = ctx.compile_str("in.cue", "a: {x:int,y!:bool,z:z+1}")?;
    let a = ctx.lookup(root, "a").expect("field a");
    let expected = [
        ("a.x", "incomplete value int"),
        ("a.y", "field is required but not present"),
        ("a.z", "cycle with field: z"),
    ];
    for v in [root, a] {
        ctx.validate(v, false)?;
        for (options, errors) in [
            (
                ValidateOptions {
                    concrete: true,
                    ..Default::default()
                },
                &expected[..],
            ),
            (
                ValidateOptions {
                    final_data: true,
                    ..Default::default()
                },
                &expected[1..],
            ),
            (
                ValidateOptions {
                    disallow_cycles: true,
                    ..Default::default()
                },
                &expected[2..],
            ),
        ] {
            let err = ctx.validate_with(v, options).expect_err("invalid");
            let actual: Vec<_> = err
                .diagnostics
                .iter()
                .map(|d| (d.path.as_str(), d.msg.as_str()))
                .collect();
            assert_eq!(actual, errors, "{options:?}");
        }
    }
    Ok(())
}

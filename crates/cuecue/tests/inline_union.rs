//! Issue 4540. Compare typed sharing with an equivalent but distinct definition.
use cuecue::{Context, Error};
use std::fmt::Write;

#[test]
fn inline_unions_do_not_replay_failed_alternatives() -> Result<(), Error> {
    let mut source = String::from(
        r#"#Task: {cmd: string, deps?: [...#Node]}
#Group: {type: "group"}
#Node: #Task | #Group
tasks: [string]: (#Task | #Group)
tasks: {
    n0: {cmd: "x"}
"#,
    );
    let mut task = String::from(r#"{"cmd":"x"}"#);
    let mut expected = format!(r#"{{"tasks":{{"n0":{task}"#);
    // Distinct definitions require the full cross product, as in CUE v0.18.0.
    // Reusing the same definition needs only the new task's two alternatives.
    let distinct = [(18, 4), (29, 12), (61, 38), (156, 118), (440, 360)];
    for depth in 0..=14 {
        if depth > 0 {
            let prev = depth - 1;
            writeln!(source, r#"n{depth}: {{cmd: "x", deps: [n{prev}]}}"#).expect("write string");
            task = format!(r#"{{"cmd":"x","deps":[{task}]}}"#);
            write!(expected, r#","n{depth}":{task}"#).expect("write string");
        }
        let check = |src: &str, counts| -> Result<(), Error> {
            let mut ctx = Context::new();
            let root = ctx.compile_str("in.cue", src)?;
            assert_eq!(ctx.export_json(root)?, format!("{expected}}}}}"));
            let stats = ctx.stats();
            assert_eq!(
                (stats.unifications, stats.disjuncts),
                counts,
                "depth {depth}: {src}"
            );
            Ok(())
        };
        let generated = format!("{source}}}");
        let src = match depth {
            10 => include_str!("../../../tests/bench/cases/issues/4540-inline-union.medium.txtar"),
            14 => include_str!("../../../tests/bench/cases/issues/4540-inline-union.large.txtar"),
            _ => &generated,
        };
        let input = src
            .split_once("-- in/in.cue --\n")
            .map_or(src, |(_, input)| input);
        let n = i64::try_from(depth).expect("small task count");
        check(input, (15 + 5 * n, 4 + 2 * n))?;
        if let Some(&counts) = distinct.get(depth) {
            let separate = generated.replace(
                "#Node: #Task",
                "#Copy: {cmd: string, deps?: [...#Node]}\n#Node: #Copy",
            );
            check(&separate, counts)?;
        }
    }
    Ok(())
}

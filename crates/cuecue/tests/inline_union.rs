//! Evaluation counts from CUE v0.18.0 for issue 4540.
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
    for (depth, counts) in [(15, 4), (26, 12), (58, 38), (153, 118), (437, 360)]
        .into_iter()
        .enumerate()
    {
        if depth > 0 {
            let prev = depth - 1;
            writeln!(source, r#"n{depth}: {{cmd: "x", deps: [n{prev}]}}"#).expect("write string");
            task = format!(r#"{{"cmd":"x","deps":[{task}]}}"#);
            write!(expected, r#","n{depth}":{task}"#).expect("write string");
        }
        let mut ctx = Context::new();
        let root = ctx.compile_str("in.cue", &format!("{source}}}"))?;
        assert_eq!(ctx.export_json(root)?, format!("{expected}}}}}"));
        let stats = ctx.stats();
        assert_eq!(
            (stats.unifications, stats.disjuncts),
            counts,
            "depth {depth}"
        );
    }
    Ok(())
}

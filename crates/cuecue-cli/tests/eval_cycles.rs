//! Compare how eval prints cycles in disjunctions and in ordinary fields.
#[path = "support/stdin.rs"]
mod stdin;
use std::io;

#[test]
fn eval_prints_the_cycle_of_the_selected_alternative() -> io::Result<()> {
    for source in [
        "a: *(and([1]) == _|_) | 1",
        "a:b: *(close(_) == _|_) | 1",
        "a: [*(and([1]) == _|_) | 1]",
        "_x: *(and([1]) == _|_) | 1\na: _x",
        "a: (and([1]) == _|_) | 1",
        "a: (and([1]) == _|_)",
        "a: a + 1",
    ] {
        for args in [
            &["eval", "-"][..],
            &["eval", "-c", "-"],
            &["eval", "-i", "-"],
            &["eval", "-i", "-c", "-"],
            &["eval", "-c", "-e", "a", "-"],
        ] {
            let go = stdin::run_with_experiment("cue", args, source, "")?;
            let rust = stdin::run_with_experiment(env!("CARGO_BIN_EXE_cuecue"), args, source, "")?;
            assert_eq!(rust, go, "{source} {args:?}");
        }
    }
    Ok(())
}

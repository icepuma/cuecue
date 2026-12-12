use crate::harness::{Outcome, check, i, ok, res, s, same_json};
use cuecue_stdlib::text::regexp as re;
use serde_json::Value;

fn call(f: &str, a: &[Value]) -> Option<Outcome> {
    match f {
        "Find" => res(re::find(s(&a[0]), s(&a[1]))),
        "FindAll" => res(re::find_all(s(&a[0]), s(&a[1]), i(&a[2]))),
        "FindSubmatch" => res(re::find_submatch(s(&a[0]), s(&a[1]))),
        "FindAllSubmatch" => res(re::find_all_submatch(s(&a[0]), s(&a[1]), i(&a[2]))),
        "FindNamedSubmatch" => {
            res(re::find_named_submatch(s(&a[0]), s(&a[1])).map(|m| serde_json::json!(m)))
        }
        "FindAllNamedSubmatch" => {
            res(re::find_all_named_submatch(s(&a[0]), s(&a[1]), i(&a[2]))
                .map(|m| serde_json::json!(m)))
        }
        "ReplaceAll" => res(re::replace_all(s(&a[0]), s(&a[1]), s(&a[2]))),
        "ReplaceAllLiteral" => res(re::replace_all_literal(s(&a[0]), s(&a[1]), s(&a[2]))),
        "Valid" => res(re::valid(s(&a[0]))),
        "Match" => res(re::match_(s(&a[0]), s(&a[1]))),
        "QuoteMeta" => ok(re::quote_meta(s(&a[0]))),
        _ => unreachable!("unknown function {f}"),
    }
}

#[test]
fn regexp_agrees_with_cue() {
    check("regexp", call, same_json);
}

fn err<T>(r: Result<T, cuecue_stdlib::StdError>) -> Option<String> {
    r.err().map(|e| e.to_string())
}

/// Ported from cue-src `pkg/regexp/testdata/gen.txtar`.
#[test]
fn gen_txtar() {
    let no_match = Some("no match".to_owned());
    let pairs = |m: std::collections::BTreeMap<String, &str>| {
        m.into_iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
    };
    assert_eq!(re::find(r"f\w\w", "afoot"), Ok("foo"));
    assert_eq!(err(re::find(r"f\w\w", "bar")), no_match);
    assert_eq!(
        re::find_all(r"f\w\w", "afoot afloat from", 2),
        Ok(vec!["foo", "flo"])
    );
    assert_eq!(err(re::find_all(r"f\w\w", "bla bla", -1)), no_match);
    assert_eq!(
        re::find_submatch(r"f(\w)(\w)", "afloat afoot from"),
        Ok(vec!["flo", "l", "o"])
    );
    assert_eq!(
        re::find_all_submatch(r"f(\w)(\w)", "afloat afoot from", -1),
        Ok(vec![
            vec!["flo", "l", "o"],
            vec!["foo", "o", "o"],
            vec!["fro", "r", "o"]
        ])
    );
    assert_eq!(
        err(re::find_all_submatch(r"f(\w)(\w)", "aglom", -1)),
        no_match
    );
    let named = re::find_named_submatch(r"f(?P<A>\w)(?P<B>\w)", "afloat afoot from");
    assert_eq!(
        named.map(pairs),
        Ok(vec!["A=l".to_owned(), "B=o".to_owned()])
    );
    let all = re::find_all_named_submatch(r"f(?P<A>\w)(?P<B>\w)", "afloat afoot from", -1);
    assert_eq!(
        all.map(|v| v
            .into_iter()
            .map(pairs)
            .collect::<Vec<_>>()
            .concat()
            .join(" "))
            .as_deref(),
        Ok("A=l B=o A=o B=o A=r B=o")
    );
    let opt = re::find_all_named_submatch(r"f(?P<A>optional)?", "fbla", -1);
    assert_eq!(
        opt.map(|v| v.into_iter().map(pairs).collect::<Vec<_>>()),
        Ok(vec![vec!["A=".to_owned()]])
    );
    assert_eq!(
        err(re::find_all_named_submatch(
            r"f(?P<A>\w)(?P<B>\w)",
            "aglom",
            -1
        )),
        no_match
    );
    assert_eq!(re::valid("valid"), Ok(true));
    assert_eq!(
        err(re::valid("invalid)")).as_deref(),
        Some("error parsing regexp: unexpected ): `invalid)`")
    );
    let p = r"f(?P<A>\w)(?P<B>\w)";
    let src = "afloat afoot from";
    assert_eq!(
        re::replace_all(p, src, "-${A}-${B}-").as_deref(),
        Ok("a-l-o-at a-o-o-t -r-o-m")
    );
    assert_eq!(
        re::replace_all(p, src, "-$1-$2-").as_deref(),
        Ok("a-l-o-at a-o-o-t -r-o-m")
    );
    assert_eq!(
        re::replace_all_literal(p, src, "-${A}-${B}-").as_deref(),
        Ok("a-${A}-${B}-at a-${A}-${B}-t -${A}-${B}-m")
    );
    assert_eq!(
        re::replace_all_literal(p, src, "-$1-$2-").as_deref(),
        Ok("a-$1-$2-at a-$1-$2-t -$1-$2-m")
    );
    assert_eq!(
        re::find_named_submatch(r"f\w\w", src).map(|m| m.len()),
        Ok(0)
    );
    assert_eq!(
        re::find_named_submatch(r"f(\w)(\w)", src).map(|m| m.len()),
        Ok(0)
    );
    assert_eq!(
        re::find_all_named_submatch(r"f\w\w", src, -1)
            .map(|v| v.iter().all(std::collections::BTreeMap::is_empty)),
        Ok(true)
    );
}

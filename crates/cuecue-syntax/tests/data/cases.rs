//! Expectations from both modes of CUE v0.18.0. See `gen_upstream.py`.

pub(super) fn cases() -> Vec<(&'static str, &'static str, &'static str)> {
    let data = include_str!("upstream.txtar");
    let mut cases = Vec::new();
    let mut cur: Option<(&str, &str, usize)> = None;
    let mut offset = 0;
    for line in data.split_inclusive('\n') {
        if let Some(h) = line
            .trim_end()
            .strip_prefix("-- ")
            .and_then(|h| h.strip_suffix(" --"))
        {
            if let Some((res, name, start)) = cur.take() {
                cases.push((res, name, &data[start..offset]));
            }
            let (res, name) = h.split_once(' ').expect("header");
            assert!(matches!(res, "ok" | "err" | "loaderr"));
            cur = Some((res, name, offset + line.len()));
        }
        offset += line.len();
    }
    if let Some((res, name, start)) = cur {
        cases.push((res, name, &data[start..]));
    }
    assert_eq!(cases.len(), 2046);
    cases
}

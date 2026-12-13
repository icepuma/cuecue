//! YAML block collections use indentation. Use the decoder's original byte
//! spans so that nested mappings keep their own field scopes.
use super::{Cursor, literal};
use cuecue_encoding::{FileId, Kind, yaml::decode_stream};

pub(super) fn yaml(src: &str, at: usize) -> Option<(Cursor, Vec<String>)> {
    let input = src.trim_start_matches('\u{feff}');
    let bom = src.len() - input.len();
    let at = at.checked_sub(bom)?;
    // Like Go's lenient YAML decoder, retry once up to the token
    // that failed, so incomplete keys leave their siblings visible.
    let stream = match decode_stream(input, FileId(0)) {
        Ok(data) => data,
        Err(e) => {
            let start = e.span?.start as usize;
            if start >= input.len() {
                return None;
            }
            decode_stream(input.get(..start)?, FileId(0)).ok()?
        }
    };
    let mut node = stream
        .documents()
        .filter(|n| n.span().start as usize <= at)
        .last()?;
    let mut root = true;
    loop {
        let span = node.span();
        let start = span.start as usize;
        let end = span.end as usize;
        let contains = |s: cuecue_syntax::Span| (s.start as usize..=s.end as usize).contains(&at);
        if matches!(node.kind(), Kind::List(_)) {
            node = node.items().find(|child| contains(child.span()))?;
            root = false;
            continue;
        }
        if !matches!(node.kind(), Kind::Map(_)) {
            return None;
        }
        let mut cursor = Cursor {
            start: at,
            ..Cursor::default()
        };
        let mut nested = None;
        let flow = input[start..].starts_with('{');
        cursor.suffix = flow && at == start && !root;
        if at >= end && (flow || !root) {
            return None;
        }
        let mut entries = node.entries().peekable();
        while let Some((key, value)) = entries.next() {
            let k = key.span().start as usize;
            if at < k {
                break;
            }
            let name = key.as_str().unwrap_or_default();
            if literal::is_valid_ident(name) && at <= k + name.len() {
                cursor.start = k;
                break;
            }
            if at == k {
                cursor.suffix = true;
                break;
            }
            if contains(key.span()) {
                return None;
            }
            let v = value.span();
            // Go creates an explicit null literal after the separator
            // for a missing scalar. Its CUE span includes all four bytes.
            if v.start == v.end && matches!(value.kind(), Kind::Null) {
                // At the end of a mapping the decoder inserts a space
                // before null. Before a sibling it inserts only null.
                let pos =
                    (v.start as usize + usize::from(entries.peek().is_none())).min(input.len());
                if (pos..=pos + "null".len()).contains(&at) {
                    return None;
                }
                continue;
            }
            if contains(v) {
                if at == v.end as usize
                    && entries
                        .peek()
                        .is_some_and(|(key, _)| key.span().start == v.end)
                {
                    continue;
                }
                nested = Some(value);
                break;
            }
            if at < v.start as usize {
                break;
            }
        }
        if let Some(child) = nested {
            node = child;
            root = false;
            continue;
        }
        cursor.start += bom;
        let fields = node
            .entries()
            .filter_map(|(key, _)| key.as_str().map(str::to_owned))
            .collect();
        return Some((cursor, fields));
    }
}

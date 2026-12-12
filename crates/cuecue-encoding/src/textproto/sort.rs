//! txtpbfmt's `sort` package and the `ast` sort functions: what the sorting and filtering
//! meta comments do to parsed nodes.

use std::cmp::Ordering;

use super::ast::{Node, Value, get_from_path};
use super::parse::{Config, quote_go};

/// txtpbfmt's `config.RootName`.
const ROOT_NAME: &str = "__ROOT__";

/// One of the `ast.NodeLess` functions a config chains.
enum Less {
    Order(String, Vec<String>),
    Name,
    Value(bool),
    Subfield(String, Vec<String>, bool),
}

/// `(field, line, parent)` of fields a `field_sort_order` does not list.
type Unsorted = Vec<(String, i32, String)>;

impl Less {
    fn less(
        &self,
        parent: Option<&Node>,
        a: &Node,
        b: &Node,
        whole: bool,
        un: &mut Unsorted,
    ) -> bool {
        match self {
            Less::Order(name, order) => {
                if !whole {
                    return false;
                }
                let pa = priority(parent, a, name, order, un);
                let pb = priority(parent, b, name, order, un);
                match (pa, pb) {
                    (None, pb) => pb.is_some(),
                    (Some(_), None) => false,
                    (Some(x), Some(y)) => x < y,
                }
            }
            Less::Name => a.name < b.name,
            Less::Value(dns) => {
                if whole {
                    return false;
                }
                let one = |n: &'_ Node| match n.values.as_slice() {
                    [v] => Some(v.value.clone()),
                    _ => None,
                };
                value_less(one(a), one(b), *dns)
            }
            Less::Subfield(field, path, dns) => {
                if whole {
                    return false;
                }
                let get = |n: &Node| -> Option<String> {
                    if !field.is_empty() && n.name != *field {
                        return None;
                    }
                    let ns = get_from_path(n.children.as_deref().unwrap_or(&[]), path);
                    match ns.as_slice() {
                        [x] => match x.values.as_slice() {
                            [v] => Some(v.value.clone()),
                            _ => None,
                        },
                        _ => None,
                    }
                };
                value_less(get(a), get(b), *dns)
            }
        }
    }
}

fn value_less(a: Option<String>, b: Option<String>, dns: bool) -> bool {
    match (a, b) {
        (None, b) => b.is_some(),
        (Some(_), None) => false,
        (Some(x), Some(y)) => {
            if dns {
                dns_projection(&x) < dns_projection(&y)
            } else {
                x < y
            }
        }
    }
}

fn dns_projection(s: &str) -> String {
    let mut parts: Vec<&str> = s.split('.').collect();
    parts.reverse();
    parts.join(".")
}

/// txtpbfmt's `getNodePriorityForByFieldOrder`.
fn priority(
    parent: Option<&Node>,
    n: &Node,
    name: &str,
    order: &[String],
    un: &mut Unsorted,
) -> Option<usize> {
    match parent {
        Some(p) if p.name != name => return None,
        None if name != ROOT_NAME => return None,
        _ => {}
    }
    if n.is_comment_only() {
        return Some(usize::MAX);
    }
    if let Some(i) = order.iter().position(|f| *f == n.name) {
        Some(i + 1)
    } else {
        {
            let parent = parent.map_or(ROOT_NAME, |p| p.name.as_str()).to_owned();
            match un.iter_mut().find(|(f, ..)| *f == n.name) {
                Some(e) => *e = (n.name.clone(), n.start.line, parent),
                None => un.push((n.name.clone(), n.start.line, parent)),
            }
            // Unknown fields get the zero value of Go's map lookup and bubble to the top.
            Some(0)
        }
    }
}

/// txtpbfmt's `nodeSortFunctionConfig` chain: the first less function that orders two nodes.
fn chained_less(
    ls: &[Less],
    parent: Option<&Node>,
    a: &Node,
    b: &Node,
    whole: bool,
    un: &mut Unsorted,
) -> bool {
    // `ast.ChainNodeLess(first, second)`: first(a, b), else unless first(b, a), second(a, b).
    let Some((first, rest)) = ls.split_last() else {
        return false;
    };
    // The chain is built left to right, so the last function is the outermost `second`.
    if rest.is_empty() {
        return first.less(parent, a, b, whole, un);
    }
    if chained_less(rest, parent, a, b, whole, un) {
        return true;
    }
    if chained_less(rest, parent, b, a, whole, un) {
        return false;
    }
    first.less(parent, a, b, whole, un)
}

fn sorters(c: &Config) -> Vec<Less> {
    let mut ls = Vec::new();
    for (name, order) in &c.field_sort_order {
        ls.push(Less::Order(name.clone(), order.clone()));
    }
    if c.sort_fields_by_field_name {
        ls.push(Less::Name);
    }
    if c.sort_repeated_fields_by_content {
        ls.push(Less::Value(c.dns_sort_order));
    }
    for sf in &c.sort_repeated_fields_by_subfield {
        let parts: Vec<&str> = sf.split('.').collect();
        let (field, path) = if parts.len() == 1 {
            (String::new(), vec![parts[0].to_owned()])
        } else {
            (
                parts[0].to_owned(),
                parts[1..].iter().map(|s| (*s).to_owned()).collect(),
            )
        };
        if !path.is_empty() {
            ls.push(Less::Subfield(field, path, c.dns_sort_order));
        }
    }
    ls
}

/// Go's `sort.Stable` with a less function (insertion order kept among equals).
fn stable_sort(ns: &mut [Node], mut less: impl FnMut(&Node, &Node) -> bool) {
    ns.sort_by(|a, b| {
        if less(a, b) {
            Ordering::Less
        } else if less(b, a) {
            Ordering::Greater
        } else {
            Ordering::Equal
        }
    });
}

/// `ast.SortNodes`: the whole slice, then each run of nodes with the same name.
fn sort_nodes(
    parent: Option<&Node>,
    ns: &mut [Node],
    ls: &[Less],
    reverse: bool,
    un: &mut Unsorted,
) {
    let by = |whole: bool, ns: &mut [Node], un: &mut Unsorted| {
        stable_sort(ns, |a, b| {
            if reverse {
                chained_less(ls, parent, b, a, whole, un)
            } else {
                chained_less(ls, parent, a, b, whole, un)
            }
        });
    };
    by(true, ns, un);
    let mut begin = 0;
    while begin < ns.len() {
        let mut end = begin + 1;
        while end < ns.len() && ns[begin].name == ns[end].name {
            end += 1;
        }
        by(false, &mut ns[begin..end], un);
        begin = end;
    }
}

/// txtpbfmt's `sort.Process` with the config's sort, filter and grouping functions.
pub(crate) fn process(parent: Option<&Node>, nodes: &mut [Node], c: &Config) -> Result<(), String> {
    let ls = sorters(c);
    let mut un = Unsorted::new();
    process_with(parent, nodes, &ls, c, &mut un)
}

fn process_with(
    parent: Option<&Node>,
    nodes: &mut [Node],
    ls: &[Less],
    c: &Config,
    un: &mut Unsorted,
) -> Result<(), String> {
    if nodes.is_empty() {
        return Ok(());
    }
    if c.remove_duplicate_values_for_repeated_fields {
        remove_duplicates(nodes);
    }
    for nd in nodes.iter_mut() {
        let mut children = nd.children.take();
        if let Some(cs) = &mut children {
            process_with(Some(nd), cs, ls, c, un)?;
        }
        nd.children = children;
        if c.sort_repeated_fields_by_content && nd.values_as_list {
            sort_values(&mut nd.values, c.reverse_sort);
        }
    }
    if !ls.is_empty() {
        sort_nodes(parent, nodes, ls, c.reverse_sort, un);
        if c.require_field_sort_order_to_match_all_fields_in_node && !un.is_empty() {
            let errs: Vec<String> = un
                .iter()
                .map(|(f, line, p)| {
                    format!(
                        "  line: {line}, parent field: {}, unsorted field: {}",
                        quote_go(p.as_bytes()),
                        quote_go(f.as_bytes())
                    )
                })
                .collect();
            return Err(format!(
                "fields parsed that were not specified in the parser.AddFieldSortOrder() call:\n{}",
                errs.join("\n")
            ));
        }
    }
    if c.use_short_repeated_primitive_fields {
        group_repeated_primitive_fields(nodes);
    }
    Ok(())
}

fn sort_values(values: &mut [Value], reverse: bool) {
    if reverse {
        values.sort_by(|a, b| b.value.cmp(&a.value));
    } else {
        values.sort_by(|a, b| a.value.cmp(&b.value));
    }
}

fn remove_duplicates(nodes: &mut [Node]) {
    let mut seen: Vec<(String, String)> = Vec::new();
    for nd in nodes {
        if let [v] = nd.values.as_slice() {
            let key = (nd.name.clone(), v.value.clone());
            if seen.contains(&key) {
                nd.deleted = true;
            } else {
                seen.push(key);
            }
        }
    }
}

fn is_primitive(n: &Node) -> bool {
    n.children.as_ref().is_none_or(Vec::is_empty) && n.values.len() == 1
}

fn group_repeated_primitive_fields(nodes: &mut [Node]) {
    let mut i = 0;
    while i < nodes.len() {
        if nodes[i].deleted || !is_primitive(&nodes[i]) {
            i += 1;
            continue;
        }
        let mut j = i + 1;
        while j < nodes.len() {
            let n = &nodes[j];
            if n.deleted
                || !is_primitive(n)
                || n.name != nodes[i].name
                || !n.pre_comments.is_empty()
                || !n.post_values_comments.is_empty()
            {
                break;
            }
            j += 1;
        }
        if j > i + 1 {
            nodes[i].values_as_list = true;
            nodes[i].children_same_line = true;
            for k in i + 1..j {
                let vs = nodes[k].values.clone();
                nodes[i].values.extend(vs);
                nodes[k].deleted = true;
            }
        }
        i = j;
    }
}

#[cfg(test)]
mod tests {
    use super::super::parse::parse;

    #[test]
    fn meta_comment_sorting() {
        let n = parse(b"# txtpbfmt: sort_fields_by_field_name\nb: 1\na: 2\na: 1\n").unwrap();
        let names: Vec<_> = n.iter().map(|n| n.name.as_str()).collect();
        assert_eq!(names, ["a", "a", "b"]);
        let n = parse(b"# txtpbfmt: sort_repeated_fields_by_content\nb: 2\nb: 1\n").unwrap();
        let vals: Vec<_> = n.iter().map(|n| n.values[0].value.as_str()).collect();
        assert_eq!(vals, ["1", "2"]);
        assert!(
            parse(b"# txtpbfmt: nope\n")
                .unwrap_err()
                .contains("unrecognized MetaComment")
        );
    }
}

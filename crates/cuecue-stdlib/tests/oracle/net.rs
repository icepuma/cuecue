//! `net` oracle dispatch.

use crate::common::{Res, big, bytes, str};
use cuecue_stdlib::net::{self, IpArg};
use serde_json::{Value, json};

fn with_ip<T>(v: &Value, f: impl FnOnce(IpArg<'_>) -> T) -> T {
    match v {
        Value::Array(a) => {
            let l: Vec<i64> = a.iter().map(|x| x.as_i64().expect("int")).collect();
            f(IpArg::List(&l))
        }
        _ => f(IpArg::Text(&bytes(v))),
    }
}

fn pred(v: &Value, p: fn(&net::Addr) -> bool) -> Res {
    with_ip(v, net::ip).map(|a| json!(p(&a)))
}

pub(crate) fn call(name: &str, a: &[Value]) -> Option<Res> {
    let f = name.strip_prefix("net.")?;
    Some(match f {
        "IPv4" => pred(&a[0], net::Addr::is4),
        "IPv6" => pred(&a[0], net::Addr::is6),
        "IP" => pred(&a[0], |_| true),
        "LoopbackIP" => pred(&a[0], net::Addr::is_loopback),
        "MulticastIP" => pred(&a[0], net::Addr::is_multicast),
        "InterfaceLocalMulticastIP" => pred(&a[0], net::Addr::is_interface_local_multicast),
        "LinkLocalMulticastIP" => pred(&a[0], net::Addr::is_link_local_multicast),
        "LinkLocalUnicastIP" => pred(&a[0], net::Addr::is_link_local_unicast),
        "GlobalUnicastIP" => pred(&a[0], net::Addr::is_global_unicast),
        "UnspecifiedIP" => pred(&a[0], net::Addr::is_unspecified),
        "ToIP4" => with_ip(&a[0], net::to_ip4).map(|b| json!(b)),
        "ToIP16" => with_ip(&a[0], net::ip).map(|ip| json!(ip.as16())),
        "IPString" => with_ip(&a[0], net::ip).map(|ip| json!(ip.to_string())),
        "ParseIP" => net::parse_ip(str(&a[0])).map(|b| json!(b)),
        "IPCIDR" => net::parse_prefix(&bytes(&a[0])).map(|_| json!(true)),
        "ParseCIDR" => net::parse_cidr(str(&a[0])).map(|p| {
            let mut o = json!({
                "prefix_mask": p.prefix_mask,
                "prefix_len": p.prefix_len,
                "prefix_addr": p.prefix_addr,
            });
            if let Some(b) = p.broadcast_addr {
                o["broadcast_addr"] = json!(b);
            }
            o
        }),
        "InCIDR" => with_ip(&a[0], net::ip)
            .and_then(|ip| net::parse_prefix(&bytes(&a[1])).map(|p| json!(p.contains(&ip)))),
        "CompareIP" => with_ip(&a[0], net::ip)
            .and_then(|x| with_ip(&a[1], net::ip).map(|y| json!(x.compare(&y) as i8))),
        "AddIP" => with_ip(&a[0], |ip| net::add_ip(ip, &big(&a[1]))).map(|s| json!(s)),
        "AddIPCIDR" => net::add_ip_cidr(&bytes(&a[0]), &big(&a[1])).map(|s| json!(s)),
        "SplitHostPort" => net::split_host_port(str(&a[0])).map(|hp| json!(hp)),
        "JoinHostPort" => {
            let host = match &a[0] {
                Value::Array(_) => {
                    if let Ok(ip) = with_ip(&a[0], net::ip) {
                        ip.to_string()
                    } else {
                        let list: Vec<String> = a[0]
                            .as_array()
                            .expect("list")
                            .iter()
                            .map(Value::to_string)
                            .collect();
                        let msg = format!("invalid host [{}]", list.join(", "));
                        return Some(Err(cuecue_stdlib::StdError::new(msg)));
                    }
                }
                h => String::from_utf8(bytes(h)).expect("utf8"),
            };
            let port = match &a[1] {
                Value::Number(n) => n.to_string(),
                p => String::from_utf8(bytes(p)).expect("utf8"),
            };
            Ok(json!(net::join_host_port(&host, &port)))
        }
        "FQDN" => Ok(json!(net::fqdn(str(&a[0])))),
        "URL" => net::url(str(&a[0])).map(|v| json!(v)),
        "AbsURL" => net::abs_url(str(&a[0])).map(|v| json!(v)),
        "PathEscape" => Ok(json!(net::path_escape(str(&a[0])))),
        "QueryEscape" => Ok(json!(net::query_escape(str(&a[0])))),
        "PathUnescape" => net::path_unescape(str(&a[0])).map(|s| json!(s)),
        "QueryUnescape" => net::query_unescape(str(&a[0])).map(|s| json!(s)),
        _ => return None,
    })
}

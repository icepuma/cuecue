//! `net`.

use cuecue_eval::Kind;
use cuecue_eval::builtin::{Call, CallError, Const, Package, Val};
use cuecue_stdlib::net::{self as n, Addr, IpArg, Prefix};

use crate::arg::{big, cue_text, std, string_list, vstd};

const S: Kind = Kind::STRING;
const T: Kind = Kind::TOP;

type R = Result<Val, CallError>;

/// An `#IP` argument: its text or its bytes.
enum Ip {
    Text(Vec<u8>),
    List(Vec<i64>),
}

impl Ip {
    fn arg(&self) -> IpArg<'_> {
        match self {
            Ip::Text(t) => IpArg::Text(t),
            Ip::List(l) => IpArg::List(l),
        }
    }
}

fn ip_value(c: &mut Call<'_>, v: &Val, what: &str) -> Result<Ip, CallError> {
    let k = c.kind_of(v);
    if k == Kind::STRING || k == Kind::BYTES {
        return Ok(Ip::Text(c.as_bytes(v)?));
    }
    if k == Kind::LIST && what == "IP address" {
        let l = c.as_list(v)?;
        return Ok(Ip::List(
            l.iter().map(|e| c.as_int(e)).collect::<Result<_, _>>()?,
        ));
    }
    if !c.is_concrete(v) {
        let mut e = c.as_bytes(v).err().unwrap_or_else(|| CallError::new(""));
        e.incomplete = true;
        return Err(e);
    }
    Err(CallError::new(format!(
        "invalid type {} for {what}",
        k.name()
    )))
}

fn addr(c: &mut Call<'_>, i: usize) -> Result<Addr, CallError> {
    let v = c.arg(i);
    let ip = ip_value(c, &v, "IP address")?;
    n::ip(ip.arg()).map_err(std)
}

fn prefix(c: &mut Call<'_>, i: usize) -> Result<Prefix, CallError> {
    let v = c.arg(i);
    let Ip::Text(t) = ip_value(c, &v, "IP CIDR")? else {
        return Err(CallError::new("invalid type list for IP CIDR"));
    };
    n::parse_prefix(&t).map_err(std)
}

/// A validator's error, reported without the `error in call to` prefix (see `vstd`).
fn raw(e: CallError) -> CallError {
    CallError { raw: true, ..e }
}

fn ip_check(c: &mut Call<'_>, f: fn(&Addr) -> bool) -> R {
    Ok(Val::bool(f(&addr(c, 0).map_err(raw)?)))
}

fn byte_list(c: &mut Call<'_>, b: &[u8]) -> Val {
    let v = b.iter().map(|&x| Val::int(i64::from(x))).collect();
    c.make_list(v)
}

/// A host or port of `JoinHostPort`.
fn host_port_text(c: &mut Call<'_>, v: &Val, host: bool) -> Result<String, CallError> {
    let k = c.kind_of(v);
    if host && k == Kind::LIST {
        let ip = ip_value(c, v, "IP address")?;
        return match n::ip(ip.arg()) {
            Ok(a) => Ok(a.to_string()),
            Err(_) => Err(CallError::new(format!("invalid host {}", cue_text(c, v)))),
        };
    }
    if k == Kind::BYTES {
        return Ok(String::from_utf8_lossy(&c.as_bytes(v)?).into_owned());
    }
    if host || k == Kind::STRING {
        return c.as_string(v);
    }
    Ok(c.as_int(v)?.to_string())
}

pub fn package() -> Package {
    Package::new("net")
        .func("SplitHostPort", &[S], Kind::LIST, |c| {
            let s = c.string(0)?;
            let hp = n::split_host_port(&s).map_err(std)?;
            Ok(string_list(c, &hp))
        })
        .func("JoinHostPort", &[T, T], S, |c| {
            let (h, p) = (c.arg(0), c.arg(1));
            let h = host_port_text(c, &h, true)?;
            let p = host_port_text(c, &p, false)?;
            Ok(Val::string(n::join_host_port(&h, &p)))
        })
        .validator("FQDN", &[S], |c| Ok(Val::bool(n::fqdn(&c.string(0)?))))
        .constant("IPv4len", Const::Int(4))
        .constant("IPv6len", Const::Int(16))
        .func("ParseIP", &[S], Kind::LIST, |c| {
            let b = n::parse_ip(&c.string(0)?).map_err(std)?;
            Ok(byte_list(c, &b))
        })
        .validator("IPv4", &[T], |c| ip_check(c, Addr::is4))
        .validator("IPv6", &[T], |c| ip_check(c, Addr::is6))
        .validator("IP", &[T], |c| ip_check(c, |_| true))
        .validator("IPCIDR", &[T], |c| {
            prefix(c, 0).map(|_| Val::bool(true)).map_err(raw)
        })
        .validator("LoopbackIP", &[T], |c| ip_check(c, Addr::is_loopback))
        .validator("MulticastIP", &[T], |c| ip_check(c, Addr::is_multicast))
        .validator("InterfaceLocalMulticastIP", &[T], |c| {
            ip_check(c, Addr::is_interface_local_multicast)
        })
        .validator("LinkLocalMulticastIP", &[T], |c| {
            ip_check(c, Addr::is_link_local_multicast)
        })
        .validator("LinkLocalUnicastIP", &[T], |c| {
            ip_check(c, Addr::is_link_local_unicast)
        })
        .validator("GlobalUnicastIP", &[T], |c| {
            ip_check(c, Addr::is_global_unicast)
        })
        .validator("UnspecifiedIP", &[T], |c| ip_check(c, Addr::is_unspecified))
        .func("ToIP4", &[T], Kind::LIST, |c| {
            let v = c.arg(0);
            let ip = ip_value(c, &v, "IP address")?;
            let b = n::to_ip4(ip.arg()).map_err(std)?;
            Ok(byte_list(c, &b))
        })
        .func("ToIP16", &[T], Kind::LIST, |c| {
            let a = addr(c, 0)?;
            Ok(byte_list(c, &a.as16()))
        })
        .func("IPString", &[T], S, |c| {
            Ok(Val::string(addr(c, 0)?.to_string()))
        })
        .func("AddIP", &[T, Kind::INT], S, |c| {
            let v = c.arg(0);
            let ip = ip_value(c, &v, "IP address")?;
            let off = big(c, 1)?;
            Ok(Val::string(n::add_ip(ip.arg(), &off).map_err(std)?))
        })
        .func("AddIPCIDR", &[T, Kind::INT], S, |c| {
            let v = c.arg(0);
            let Ip::Text(t) = ip_value(c, &v, "IP CIDR")? else {
                return Err(CallError::new("invalid type list for IP CIDR"));
            };
            let off = big(c, 1)?;
            Ok(Val::string(n::add_ip_cidr(&t, &off).map_err(std)?))
        })
        .func("ParseCIDR", &[S], Kind::STRUCT, |c| {
            let p = n::parse_cidr(&c.string(0)?).map_err(std)?;
            let mut f = vec![
                ("prefix_mask".to_owned(), Val::string(&p.prefix_mask)),
                ("prefix_len".to_owned(), Val::int(i64::from(p.prefix_len))),
                ("prefix_addr".to_owned(), Val::string(&p.prefix_addr)),
            ];
            if let Some(b) = p.broadcast_addr {
                f.push(("broadcast_addr".to_owned(), Val::string(b)));
            }
            Ok(c.make_struct(f))
        })
        .validator("InCIDR", &[T, T], |c| {
            let a = addr(c, 0)?;
            Ok(Val::bool(prefix(c, 1)?.contains(&a)))
        })
        .func("CompareIP", &[T, T], Kind::INT, |c| {
            let (a, b) = (addr(c, 0)?, addr(c, 1)?);
            Ok(Val::int(a.compare(&b) as i64))
        })
        .func("PathEscape", &[S], S, |c| {
            Ok(Val::string(n::path_escape(&c.string(0)?)))
        })
        .func("PathUnescape", &[S], S, |c| {
            Ok(Val::string(n::path_unescape(&c.string(0)?).map_err(std)?))
        })
        .func("QueryEscape", &[S], S, |c| {
            Ok(Val::string(n::query_escape(&c.string(0)?)))
        })
        .func("QueryUnescape", &[S], S, |c| {
            Ok(Val::string(n::query_unescape(&c.string(0)?).map_err(std)?))
        })
        .validator("URL", &[S], |c| {
            Ok(Val::bool(n::url(&c.string(0)?).map_err(vstd)?))
        })
        .validator("AbsURL", &[S], |c| {
            Ok(Val::bool(n::abs_url(&c.string(0)?).map_err(vstd)?))
        })
        .cue("#IP: string | bytes | [...int]\n#CIDR: string | bytes\n")
}

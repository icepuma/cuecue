"""Oracle cases per package: functions returning a list of (fn, args); see gen.py."""
import random


def B(b):
    return {"b": bytes(b).hex()}


def rnd(alphabet, n, maxlen, seed):
    r = random.Random(seed)
    return ["".join(r.choice(alphabet) for _ in range(r.randint(0, maxlen))) for _ in range(n)]


def encoding_cases():
    c = []
    for n in [0, 1, 2, 3, 4, 5, 100, -1, -2, -3, -4, -5, 9223372036854775805, 9223372036854775807]:
        c += [("base64.EncodedLen", [None, n]), ("base64.DecodedLen", [None, n])]
        c += [("hex.EncodedLen", [n]), ("hex.DecodedLen", [n])]
    for s in ["", "f", "fo", "foo", "foob", "fooba", "foobar", "héllo wörld", "\x00\xff"]:
        c += [("base64.Encode", [None, s]), ("hex.Encode", [s]), ("hex.Dump", [s])]
    for b in [b"", bytes(range(256)), bytes([255, 254, 0, 1]), b"0123456789abcdefg", bytes(range(32))]:
        c += [("base64.Encode", [None, B(b)]), ("hex.Encode", [B(b)]), ("hex.Dump", [B(b)])]
    c += [("base64.Encode", ["x", "a"]), ("base64.Decode", [{"cue": "{}"}, "YQ=="])]
    b64 = ["", "Zg==", "Zm8=", "Zm9v", "Zm9vYg==", "Zm9vYmE=", "Zm9vYmFy", "Zg", "Zg=", "Zm9", "Z",
           "Zg==\n", "\nZg==", "Zm\r\n9v", "Zg==Zg==", "Zh==", "Zm9=", "Zm8==", "====", "Z===", "Zg=\n=",
           "Zg=\n", "Zg==x", "Zm9v\n\n", "Zm9vYmFy!", "Zm9v YmFy", "Zm9vYmFyZm9vYmFy", "Zm9vYmFyZm9vYmF=",
           "-_8=", "+/8=", "Zm9vYmFyZm9v\nYmFy", "QUJD\r", "Zg==\r\n", "Z=g="]
    b64 += rnd("ABZaz09+/=\n\r!-", 150, 13, 7)
    for s in b64:
        c.append(("base64.Decode", [None, s]))
    hx = ["", "00", "0", "abc", "AbCdEf", "0g", "g0", "zz", "0x", "a", "ag", "ga", "é0", "0é", "\x00\x00",
          "abcdefé", "abcdef\x7f", "abc ", " ab", "0 ", "­1", "ÿ0"]
    hx += rnd("0aF9gG \x01é", 80, 7, 8)
    for s in hx:
        c.append(("hex.Decode", [s]))
    csvs = ["", "a", "a,b,c", "a,b\nc,d\n", "a,b\r\nc,d\r\n", "a,b\nc", "\"a\"", "\"a\"\"b\",c",
            "\"a\nb\",c\n1,2", "a\"b,c", "\"a\"b,c", "\"abc", "a,\"b\nc", "\n\na,b\n\n\nc,d", " a , b ",
            "a,b,\n1,2,", ",", ",,\n,,", "a\rb,c", "a,b\r", "\"a,b\"", "\"\"", "\"\",\"\"", "x\n\"a\nb\n\"c",
            "a,b\nc,d,e\n", "\"a\"\"\n\"\"b\"", "a;b", "\"a\"\r\n\"b\"", "a,b\n\"c\nd\"x", "a\n\"b\nc\"\n\"d",
            "é,ü\nß,\"ö\"", "\"a\" ,b", "a, \"b\""]
    csvs += rnd("ab,\"\n\r ", 120, 10, 9)
    for s in csvs:
        c.append(("csv.Decode", [s]))
    c.append(("csv.Decode", [B(b"a,b\nc,d")]))
    for rows in [[], [[]], [["a", "b"], ["c"]], [["a,b", "c\"d", "e\nf", "g\rh"]], [[" a", "\tb", "\\.", "", "x "]],
                 [[" x", " y", "　z", "\u0085w"]], [[1, 2.5, True, None]], [[[1, 2], {"a": 1}]],
                 [["", ""], [""]], [["é", "a\"\"b"]]]:
        c.append(("csv.Encode", [{"cue": encode_rows(rows)}]))
    return c


def encode_rows(rows):
    import json
    return json.dumps(rows, ensure_ascii=False)


def crypto_cases():
    c = []
    datas = ["", "a", "abc", "The quick brown fox jumps over the lazy dog", "x" * 200, B(bytes(range(256)))]
    for d in datas:
        c += [("md5.Sum", [d]), ("sha1.Sum", [d]), ("sha256.Sum256", [d]), ("sha256.Sum224", [d]),
              ("sha512.Sum512", [d]), ("sha512.Sum384", [d]), ("sha512.Sum512_224", [d]), ("sha512.Sum512_256", [d])]
    for h in ["MD5", "SHA1", "SHA224", "SHA256", "SHA384", "SHA512", "SHA512_224", "SHA512_256", "sha256", "SHA3", ""]:
        for key in ["", "key", "k" * 64, "k" * 129]:
            c.append(("hmac.Sign", [h, key, "The quick brown fox"]))
    # RFC 8032 test vector 1 & 2.
    pk1 = bytes.fromhex("d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a")
    sig1 = bytes.fromhex("e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e065224901555fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b")
    pk2 = bytes.fromhex("3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c")
    sig2 = bytes.fromhex("92a009a9f0d4cab8720e820b5f642540a2b27b5416503f8fb3762223ebdb69da085ac1e43e15996e458f3613d0f11d8c387b2eaeb4302aeeb00d291612bb0c00")
    bad = bytearray(sig1)
    bad[5] ^= 1
    big_s = sig1[:32] + bytes.fromhex("edd3f55c1a631258d69cf7a2def9de1400000000000000000000000000000010")
    c += [("ed25519.Valid", [B(pk1), "", B(sig1)]), ("ed25519.Valid", [B(pk1), "x", B(sig1)]),
          ("ed25519.Valid", [B(pk2), B(b"\x72"), B(sig2)]), ("ed25519.Valid", [B(pk1), "", B(bad)]),
          ("ed25519.Valid", [B(pk1), "", B(sig1[:63])]), ("ed25519.Valid", [B(pk1[:31]), "", B(sig1)]),
          ("ed25519.Valid", [B(pk1), "", B(big_s)]), ("ed25519.Valid", [B(b"\xff" * 32), "", B(sig1)]),
          ("ed25519.Valid", [B(bytes(32)), "", B(bytes(64))]), ("ed25519.Valid", [B(bytes([1] + [0] * 31)), "", B(bytes([1] + [0] * 63))])]
    return c


IPS = ["1.2.3.4", "0.0.0.0", "255.255.255.255", "127.0.0.1", "127.255.0.9", "224.0.0.1", "224.0.1.1", "239.1.2.3",
       "169.254.1.1", "10.0.0.1", "192.168.1.1", "8.8.8.8", "::", "::1", "::2", "ff01::1", "ff02::1", "ff05::2", "ff11::1",
       "ff12::1", "fe80::1", "fe80::1%eth0", "febf::1", "fec0::1", "2001:db8::1", "::ffff:1.2.3.4", "::ffff:127.0.0.1",
       "::ffff:224.0.0.5", "::ffff:169.254.0.1", "::ffff:0.0.0.0", "::ffff:255.255.255.255", "::ffff:0:0", "::%x", "::1%lo",
       "1:2:3:4:5:6:7:8", "1::", "1:0:0:2::3", "1:0:0:2:0:0:0:3", "0:0:1::", "1:0::0:1", "a:b:c:d:e:f:1.2.3.4", "::1.2.3.4",
       "2001:DB8::A", "fF02::0001", "1.2.3", "1.2.3.4.5", "01.2.3.4", "1.2.3.04", "0.0.0.00", "256.1.1.1", "1..2.3",
       ".1.2.3", "1.2.3.", "1.2.3.a", "1.2.3.4 ", " 1.2.3.4", "", "abc", "%eth0", "1:2", ":1", "1:", ":::", "1:::2",
       "1::2::3", "12345::", "1:2:3:4:5:6:7:8:9", "1:2:3:4:5:6:7::8", "::1.2.3", "::1.2.3.4.5", "1:2:3:4:5:6:1.2.3.4",
       "1:2:3:4:5:6:7:1.2.3.4", "::ffff:1.2.3.4%z", "fe80::1%", "x::1", "1:2:3:4:5:6:7:", "::g", "1::2:", "é", "1.2.3.é",
       "::ffff:01.2.3.4", "0x1.2.3.4", "1:2:3:4:5:6:7:8%a%b", "[::1]", "1.2.3.4/8"]
PREFIXES = ["10.1.2.3/8", "10.0.0.0/8", "1.2.3.4/32", "1.2.3.4/0", "1.2.3.4/33", "1.2.3.4/-1", "1.2.3.4/+8", "1.2.3.4/08",
            "1.2.3.4/", "1.2.3.4", "1.2.3.4/8/8", "::1/128", "::/0", "2001:db8::1/32", "2001:db8::1/129", "fe80::1%x/64",
            "::ffff:1.2.3.4/96", "::ffff:1.2.3.4/120", "1.2.3/8", "1.2.3.4/9999999999999999999", "/8", "1.2.3.4/a",
            "10.10.10.10/31", "192.168.1.130/25", "172.16.5.4/12", "2001:db8:1:2:3:4:5:6/64", "1.2.3.4/1 ", "é/8"]


def net_cases():
    c = []
    for ip in IPS:
        for f in ["IPv4", "IPv6", "IP", "LoopbackIP", "MulticastIP", "InterfaceLocalMulticastIP", "LinkLocalMulticastIP",
                  "LinkLocalUnicastIP", "GlobalUnicastIP", "UnspecifiedIP", "ToIP4", "ToIP16", "IPString"]:
            c.append(("net." + f, [ip]))
        c.append(("net.ParseIP", [ip]))
    for lst in [[1, 2, 3, 4], [0, 0, 0, 0], [127, 0, 0, 1], [1, 2, 3], [1, 2, 3, 256], [1, 2, 3, -1], list(range(16)),
                [0] * 15 + [1], [0] * 10 + [255, 255, 1, 2, 3, 4], [], [255] * 16]:
        for f in ["IPv4", "IPv6", "IP", "LoopbackIP", "ToIP4", "ToIP16", "IPString", "GlobalUnicastIP"]:
            c.append(("net." + f, [lst]))
    c.append(("net.IPv4", [B(b"1.2.3.4")]))
    c.append(("net.IPString", [B(b"\xff1.2")]))
    c.append(("net.IPString", [B(b"1.2\xff")]))
    for p in PREFIXES:
        c += [("net.IPCIDR", [p]), ("net.ParseCIDR", [p])]
    c.append(("net.IPCIDR", [B(b"10.0.0.0/8")]))
    # Quoted with Go's `strconv.IsPrint` tables: U+0378 is unassigned, U+00E9 printable.
    c += [("net.ParseCIDR", ["1.2.3.4/\u0378"]), ("net.ParseCIDR", ["1.2.3.4/\u00e9"])]
    for ip, p in [("10.1.2.3", "10.0.0.0/8"), ("11.1.2.3", "10.0.0.0/8"), ("10.1.2.3", "10.1.2.3/32"),
                  ("1.2.3.4", "0.0.0.0/0"), ("::ffff:10.1.2.3", "10.0.0.0/8"), ("10.1.2.3", "::ffff:10.0.0.0/104"),
                  ("2001:db8::5", "2001:db8::/32"), ("2001:db9::5", "2001:db8::/32"), ("fe80::1%eth0", "fe80::/10"),
                  ("fe80::1", "fe80::/10"), ("10.1.2.3", "bad"), ("bad", "10.0.0.0/8"), ([10, 1, 2, 3], "10.0.0.0/8"),
                  ("::", "::/0"), ("1.2.3.4", "1.2.3.5/31")]:
        c.append(("net.InCIDR", [ip, p]))
    pairs = ["1.2.3.4", "1.2.3.5", "::1", "::2", "::ffff:1.2.3.4", "fe80::1%a", "fe80::1%b", "fe80::1", "bad"]
    for x in pairs:
        for y in pairs:
            c.append(("net.CompareIP", [x, y]))
    for ip in ["1.2.3.4", "255.255.255.255", "0.0.0.0", "::", "::1", "ffff:ffff:ffff:ffff:ffff:ffff:ffff:ffff",
               "::ffff:1.2.3.4", "fe80::1%eth0", "10.1.2.3/8", "2001:db8::/32", "1.2.3.4/32", [1, 2, 3, 4], "bad", "::ffff:255.255.255.255"]:
        for off in [0, 1, -1, 255, 256, -4, 2 ** 32, 2 ** 32 - 1, -(2 ** 40), 2 ** 128, 2 ** 128 - 1, 2 ** 64 + 7]:
            c.append(("net.AddIP", [ip, off]))
    for p in ["10.0.0.0/8", "10.1.2.3/8", "10.0.0.0/32", "0.0.0.0/0", "192.168.0.0/24", "2001:db8::/32", "::/0",
              "::ffff:10.0.0.0/104", "1.2.3.4", "fe80::/64"]:
        for off in [0, 1, -1, 2, 245, 246, 2 ** 24, -11, 2 ** 64]:
            c.append(("net.AddIPCIDR", [p, off]))
    for hp in ["host:80", "host:", ":80", "[::1]:80", "[::1]", "::1", "host", "[host]:80", "[a:b]:c:d", "[a]b:80",
               "a]:80", "[a:80", "a[b:80", "[a]]:80", "[[a]:80", "h:p:q", "[::1%eth0]:443", "", ":", "[]:"]:
        c.append(("net.SplitHostPort", [hp]))
    for h, p in [("host", "80"), ("::1", "80"), ("host", 80), ("h", -1), ([1, 2, 3, 4], 8080), ([0] * 15 + [1], "x"),
                 (B(b"h"), B(b"p")), ("", ""), ([1, 2, 3], 1), ("fe80::1%z", "")]:
        c.append(("net.JoinHostPort", [h, p]))
    fq = ["example.com", "example.com.", "example.com..", ".", "", "..", "a", "a.b", "-a.com", "a-.com", "a--b.com",
          "ab--c.com", "xn--bcher-kva.ch", "XN--BCHER-KVA.CH", "xn--bcher-kva-.ch", "xn--.com", "xn--abc", "xn--abc-",
          "xn---abc", "xn--zz", "Example.COM", "a_b.com", "a b.com", "a!b", "123.com", "1.2.3.4", "a" * 63 + ".com",
          "a" * 64 + ".com", ".".join(["a" * 63] * 3) + "." + "a" * 61, ".".join(["a" * 63] * 3) + "." + "a" * 62,
          ".".join(["a" * 63] * 3) + "." + "a" * 61 + ".", "bücher.ch", "a.-b", "a..b", ".a", "xn--mnchen-3ya.de",
          "xn--n3h.com", "xn--ls8h.la", "xn--a.com", "xn--ab--c.com", "xn--4ca.com", "xn--tda.com", "xn--0ca.com",
          "xn--8ca.com", "xn--1ug.com", "xn--wgv71a119e.jp", "xn--a-ecp.ru", "zz--x.com", "xn--bcher-kva.xn--bcher-kva"]
    # Go's idna tables, NFC check and ContextJ rules: e+U+0301 (not NFC), a leading combining
    # mark, ZWNJ after a virama (allowed) and between letters (not), unassigned U+0378, and a
    # 59-byte ACE label that decodes to a long Unicode label.
    fq += ["xn--ex-8tb.com", "xn--a-wbb.com", "xn--11b2ezcs70k.in", "xn--ab-j1t.com", "xn--a-pib.com",
           "xn--9ca68h.com", "xn--" + "a" * 55 + "-xbb.com"]
    for s in fq:
        c.append(("net.FQDN", [s]))
    urls = ["http://example.com", "https://user:pass@host:8080/p/a/t/h?query=string#hash", "/relative/path", "relative",
            "", "*", "mailto:x@y.z", "http://[::1]:80/", "http://[::1%25eth0]/", "http://[fe80::1%25en0]:8080/",
            "http://[1.2.3.4]/", "http://[::1/", "http://[::1]x/", "http://a[b]/", "http://host:port/", "http://host:80:90/",
            "foo://host:80:90/", "http://h:/", "http://%41:8080/", "http://%zz/", "http://a%2/", "/%zz", "/a%", "?a=%zz",
            "#%zz", "http://x/#a%2", "http://x\x00/", "http://x\x7f", ":foo", "1http://x", "a:b", "a:b/c", "./a:b",
            "a/b:c", "//host/path", "///path", "http:///path", "http://user@host", "http://us%er@host", "http://us er@host",
            "http://user:p@ss@host", "http://a b.com/", "http://a<b.com/", "http://[::1]:8a/", "http://[fe80::1%25%41]/",
            "http://[fe80::1%25%2]/", "http://[fe80::1%25 ]/", "http://[::ffff:1.2.3.4]/", "HTTP://X/", "x+y-z.w://a",
            "http://a/b c", "http://a/b?c d#e f", "http://é.com/", "http://x/é", "http://%30/", "http://%C3%A9/",
            "http://[::1]:/", "http://h?x", "http://h#x", "a?b:c", "foo?", "http://x:8080?"]
    for u in urls:
        c += [("net.URL", [u]), ("net.AbsURL", [u])]
    esc = ["", "abc", "a b", "a+b", "a/b?c=d&e#f", "é", "~-._", "!$&'()*+,;=:@", "%", "a%20b", "\x00\x7f", "100%"]
    for s in esc:
        c += [("net.PathEscape", [s]), ("net.QueryEscape", [s])]
    unesc = ["", "abc", "a+b", "a%20b", "a%2", "%", "%zz", "%e2%82%ac", "%E2%82%AC", "%2B", "a%2Fb", "%00", "%g0",
             "x%41", "%4", "%41%42%43"]
    for s in unesc:
        c += [("net.PathUnescape", [s]), ("net.QueryUnescape", [s])]
    return c


def uuid_cases():
    c = []
    us = ["6ba7b810-9dad-11d1-80b4-00c04fd430c8", "6BA7B810-9DAD-11D1-80B4-00C04FD430C8", "00000000-0000-0000-0000-000000000000",
          "urn:uuid:6ba7b810-9dad-11d1-80b4-00c04fd430c8", "URN:UUID:6ba7b810-9dad-11d1-80b4-00c04fd430c8",
          "urx:uuid:6ba7b810-9dad-11d1-80b4-00c04fd430c8", "{6ba7b810-9dad-11d1-80b4-00c04fd430c8}",
          "(6ba7b810-9dad-11d1-80b4-00c04fd430c8)", "6ba7b8109dad11d180b400c04fd430c8", "6ba7b8109dad11d180b400c04fd430cg",
          "6ba7b810-9dad-11d1-80b4-00c04fd430c", "6ba7b810-9dad-11d1-80b4-00c04fd430c88", "6ba7b810x9dad-11d1-80b4-00c04fd430c8",
          "6ba7b810-9dad-11d1-80b4-00c04fd430cz", "", "x", "g" * 32, "ffffffff-ffff-ffff-ffff-ffffffffffff",
          "123e4567-e89b-12d3-a456-426614174000", "123e4567-e89b-42d3-c456-426614174000", "123e4567-e89b-52d3-e456-426614174000",
          "123e4567-e89b-32d3-0456-426614174000", "123e4567-e89b-f2d3-d456-426614174000", "ééé:uuid:6ba7b810-9dad-11d1-80b4-00c04fd4",
          "{6ba7b810-9dad-11d1-80b4-00c04fd430c8", "6ba7b810-9dad-11d1-80b4+00c04fd430c8"]
    for u in us:
        for f in ["Valid", "Parse", "URN", "ToInt", "Variant", "Version"]:
            c.append(("uuid." + f, [u]))
    for i in [0, 1, 255, 2 ** 64, 2 ** 128 - 1, 2 ** 128, -1, -(2 ** 100), 2 ** 200, 0x6ba7b8109dad11d180b400c04fd430c8]:
        c.append(("uuid.FromInt", [i]))
    for ns in ["6ba7b810-9dad-11d1-80b4-00c04fd430c8", "6ba7b811-9dad-11d1-80b4-00c04fd430c8", "bad",
               "00000000-0000-0000-0000-000000000000"]:
        for d in ["", "example.com", "https://cuelang.org", B(b"\x00\xff")]:
            c += [("uuid.SHA1", [ns, d]), ("uuid.MD5", [ns, d])]
    return c


def F(x):
    return {"cue": repr(float(x)) if not isinstance(x, str) else x}


FLOAT_FNS = ["Acosh", "Asin", "Acos", "Asinh", "Atan", "Atanh", "Erf", "Erfc", "Erfinv", "Erfcinv", "Expm1", "Gamma",
             "J0", "Y0", "J1", "Y1", "Log1p", "Logb", "Ilogb", "Cos", "Sin", "Sinh", "Cosh", "Sqrt", "Tan", "Tanh"]


def float_inputs(seed):
    xs = [0.0, 0.5, 1.0, -1.0, 2.0, 10.0, 1e-10, 1e10, 3.14159, 100.0, -0.75, 1e300, 0.1, 0.9, 1.5, 5e-324, 700.0,
          -700.0, 710.0, 30.0, -30.0, 0.99999, -0.99999, 1e-300, 2.5e-8, 1e16, 1e22, 6.0, 7.5, 25.5, 171.5, -2.5,
          -170.5, 0.25, 1.25, 3.0, 4.71238898038469, 1.5707963267948966, 1e5, 123456.789, 2.0 ** 52, -1e-5]
    r = random.Random(seed)
    xs += [r.uniform(-1, 1) for _ in range(25)] + [r.uniform(-50, 50) for _ in range(25)]
    xs += [r.uniform(0, 3) * 10 ** r.randint(-20, 20) * r.choice([1, -1]) for _ in range(25)]
    return xs


def math_cases():
    c = []
    for i, f in enumerate(FLOAT_FNS):
        for x in float_inputs(100 + i):
            c.append(("math." + f, [F(x)]))
    r = random.Random(5)
    pairs = [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (-1.0, 0.0), (3.0, 4.0), (1e300, 1e300), (5.5, 2.0), (-5.5, 2.0),
             (5.5, -2.0), (1e20, 3.0), (7.0, 7.0), (2.5, 0.5), (1e-310, 3.0)]
    pairs += [(r.uniform(-100, 100), r.uniform(-100, 100)) for _ in range(40)]
    for f in ["Atan2", "Hypot", "Mod", "Remainder"]:
        for x, y in pairs:
            c.append(("math." + f, [F(x), F(y)]))
    for n in [0, 1, 2, 5, -1, -3, 30]:
        for x in [0.5, 1.0, 2.5, 10.0, 0.0, 100.0, -3.0, 1e-5, 33.3]:
            c += [("math.Jn", [n, F(x)]), ("math.Yn", [n, F(x)])]
    for fr, e in [(1.0, 0), (1.0, 10), (0.75, -3), (1.0, -1074), (1.0, -1075), (1.0, 1023), (0.5, 1024), (3.0, -1060),
                  (-1.5, 7), (0.0, 5), (1.0, -1080), (1.7976931348623157e308, -2000)]:
        c.append(("math.Ldexp", [F(fr), e]))
    for x, y in [(1, 1), (2, 3), (3, 5), (5, 3), (-1, 7), (6, 9), (2, 15), (1001, 9907), (-20, 11), (3, 4), (3, -5),
                 (0, 1), (10 ** 30 + 1, 10 ** 30 + 7), (19, 45), (-3, -5)]:
        c.append(("math.Jacobi", [x, y]))
    return c


def bits_cases():
    c = []
    xs = [0, 1, -1, 2, -2, 5, -5, 255, -256, 2 ** 64 - 1, 2 ** 64, -(2 ** 64), 2 ** 100 + 12345, -(2 ** 100) - 3, 0x5555, -0x5555]
    for x in xs:
        c += [("bits.OnesCount", [x]), ("bits.Len", [x])]
        for n in [0, 1, 3, 64, 65, 130]:
            c += [("bits.Lsh", [x, n]), ("bits.Rsh", [x, n]), ("bits.At", [x, n])]
        for y in xs[::3]:
            for f in ["And", "Or", "Xor", "Clear"]:
                c.append(("bits." + f, [x, y]))
        for i in [0, 1, 7, 64, 100]:
            for b in [0, 1]:
                c.append(("bits.Set", [x, i, b]))
    c += [("bits.At", [5, 2 ** 31]), ("bits.At", [5, 2 ** 31 - 1]), ("bits.Set", [5, -1, 1]), ("bits.Set", [5, 1, 2]),
          ("bits.At", [-5, 2 ** 31 - 1]), ("bits.Lsh", [1, -1]), ("bits.Rsh", [1, -1]), ("bits.At", [1, -1])]
    return c


CASES = {"math": math_cases, "bits": bits_cases, "uuid": uuid_cases, "net": net_cases, "encoding": encoding_cases, "crypto": crypto_cases}

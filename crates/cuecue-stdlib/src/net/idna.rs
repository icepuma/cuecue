//! The part of Go's `golang.org/x/net/idna` (v0.63.0, Unicode 17 tables) behind `net.FQDN`:
//! `ToASCII` under `idna.New(idna.MapForLookup(), idna.VerifyDNSLength(true))`, plus the NFC
//! check from `golang.org/x/text/unicode/norm` (`IsNormalString`) it relies on.
//!
//! Only whether `ToASCII` fails is ported; `net.FQDN` discards the result and the error.

mod tables;

/// `idnaProfile.ToASCII(s) == nil` for ASCII `s` (Go's `Profile.process` with `toASCII`).
pub(super) fn lookup_to_ascii_ok(s: &str) -> bool {
    debug_assert!(s.is_ascii(), "net.FQDN only passes ASCII");
    // `validateAndMap` over ASCII: the only mapped ASCII runes are the upper-case letters, which
    // UTS #46 maps to lower case; nothing needs normalising.
    let s = s.to_ascii_lowercase();
    if s.is_empty() {
        return false;
    }
    let mut labels: Vec<String> = Vec::new();
    // Whether `labelIter.set` replaced a label: the result is then rebuilt from the labels.
    let mut replaced = false;
    for label in Labels::new(&s) {
        if label.is_empty() {
            return false;
        }
        if let Some(enc) = label.strip_prefix(ACE_PREFIX) {
            let Some(u) = decode(enc) else {
                return false;
            };
            if !u.is_empty() && u.is_ascii() {
                return false;
            }
            if !validate_from_punycode(&u) || !validate_label(&u) {
                return false;
            }
            labels.push(u);
            replaced = true;
        } else {
            if !validate_label(label) {
                return false;
            }
            labels.push(label.to_owned());
        }
    }
    for label in &mut labels {
        if !label.is_ascii() {
            let Some(a) = encode(label) else {
                return false;
            };
            *label = a;
        }
        if label.is_empty() || label.len() > 63 {
            return false;
        }
    }
    // `labelIter.result`: `strings.Split` of the input with the labels put back (keeping a
    // skipped trailing empty label), or the input itself.
    let result = if replaced {
        let mut parts: Vec<&str> = s.split('.').collect();
        for (part, label) in parts.iter_mut().zip(&labels) {
            *part = label;
        }
        parts.join(".")
    } else {
        s
    };
    // Unicode 16 rejects a remaining root dot; then at most 253 bytes.
    !result.ends_with('.') && result.len() <= 253
}

const ACE_PREFIX: &str = "xn--";

/// Go's `labelIter` before any `set`: the labels of `s`, skipping a last empty label.
struct Labels<'a> {
    s: &'a str,
    start: usize,
}

impl<'a> Labels<'a> {
    fn new(s: &'a str) -> Self {
        Self { s, start: 0 }
    }
}

impl<'a> Iterator for Labels<'a> {
    type Item = &'a str;

    fn next(&mut self) -> Option<&'a str> {
        if self.start >= self.s.len() {
            return None;
        }
        let rest = &self.s[self.start..];
        let end = rest.find('.').map_or(self.s.len(), |p| self.start + p);
        let label = &self.s[self.start..end];
        self.start = end + 1;
        if self.start == self.s.len() - 1 && self.s.as_bytes()[self.start] == b'.' {
            self.start = self.s.len();
        }
        Some(label)
    }
}

// Go's IDNA categories (`trieval.go`).
const DISALLOWED_STD3_MAPPED: u8 = 2;
const DEVIATION: u8 = 3;
const VALID: u8 = 0x08;
const VALID_NV8: u8 = 0x18;
const VALID_XV8: u8 = 0x28;
const DISALLOWED: u8 = 0x40;
const DISALLOWED_STD3_VALID: u8 = 0x80;

// Join types (`trieval.go`).
const JOINING_L: u8 = 1;
const JOINING_D: u8 = 2;
const JOINING_T: u8 = 3;
const JOINING_R: u8 = 4;
const JOIN_ZWJ: u8 = 5;
const JOIN_ZWNJ: u8 = 6;
const JOIN_VIRAMA: u8 = 7;

/// A rune's IDNA `info`: its category and, for unmapped runes, Go's bits 12..8 (attributes and
/// joining type) shifted down.
#[derive(Clone, Copy)]
struct Info {
    category: u8,
    attrs: u8,
}

impl Info {
    fn of(c: char) -> Self {
        let c = u32::from(c);
        let i = tables::IDNA.partition_point(|&(_, hi, _, _)| hi < c);
        match tables::IDNA.get(i) {
            Some(&(lo, _, category, attrs)) if lo <= c => Self { category, attrs },
            _ => Self {
                category: DISALLOWED,
                attrs: 0,
            },
        }
    }

    fn is_mapped(self) -> bool {
        self.category & 0x3 != 0
    }

    fn join_type(self) -> u8 {
        if self.is_mapped() {
            0
        } else {
            self.attrs & 0x7
        }
    }

    /// `c&(modifier|catSmallMask) == modifier`.
    fn is_modifier(self) -> bool {
        !self.is_mapped() && self.attrs & 0x10 != 0
    }

    /// `c&(attributesMask|catSmallMask) == viramaModifier`.
    fn is_virama_modifier(self) -> bool {
        !self.is_mapped() && self.attrs & 0x18 == 0x18
    }
}

/// Go's `Profile.simplify` with `useSTD3Rules` and without `transitional`.
fn simplify(cat: u8) -> u8 {
    match cat {
        DISALLOWED_STD3_MAPPED | DISALLOWED_STD3_VALID => DISALLOWED,
        DEVIATION | VALID_NV8 | VALID_XV8 => VALID,
        _ => cat,
    }
}

/// Go's `validateFromPunycode`.
fn validate_from_punycode(s: &str) -> bool {
    norm::is_nfc(s) && s.chars().all(|c| simplify(Info::of(c).category) == VALID)
}

/// Go's `allowedSTD3`.
fn allowed_std3(c: char) -> bool {
    !c.is_ascii() || c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '.'
}

/// Go's `Profile.validateLabel` with `verifyDNSLength`, `checkHyphens`, `validateLabels` and
/// `checkJoiners` set.
fn validate_label(s: &str) -> bool {
    let b = s.as_bytes();
    let (Some(&first), Some(&last)) = (b.first(), b.last()) else {
        return false;
    };
    if (b.len() > 4 && &b[2..4] == b"--") || first == b'-' || last == b'-' {
        return false;
    }
    if !s
        .chars()
        .all(|c| simplify(Info::of(c).category) == VALID && (!c.is_ascii() || allowed_std3(c)))
    {
        return false;
    }
    let mut chars = s.chars();
    let Some(c0) = chars.next() else {
        return false;
    };
    if Info::of(c0).is_modifier() {
        return false;
    }
    if !s.contains(['\u{200c}', '\u{200d}']) {
        return true;
    }
    let mut st = START;
    for c in s.chars() {
        let x = Info::of(c);
        let jt = match c {
            '\u{200d}' => JOIN_ZWJ,
            '\u{200c}' => JOIN_ZWNJ,
            _ => x.join_type(),
        };
        st = JOIN_STATES[usize::from(st)][usize::from(jt)];
        if x.is_virama_modifier() {
            st = JOIN_STATES[usize::from(st)][usize::from(JOIN_VIRAMA)];
        }
    }
    st != FAIL && st != AFTER
}

const START: u8 = 0;
const VIRAMA: u8 = 1;
const BEFORE: u8 = 2;
const BEFORE_VIRAMA: u8 = 3;
const AFTER: u8 = 4;
const FAIL: u8 = 5;

/// Go's `joinStates`, indexed by state and join type (0 for none).
const JOIN_STATES: [[u8; 8]; 6] = {
    let mut t = [[START; 8]; 6];
    t[START as usize][JOINING_L as usize] = BEFORE;
    t[START as usize][JOINING_D as usize] = BEFORE;
    t[START as usize][JOIN_ZWNJ as usize] = FAIL;
    t[START as usize][JOIN_ZWJ as usize] = FAIL;
    t[START as usize][JOIN_VIRAMA as usize] = VIRAMA;
    t[VIRAMA as usize][JOINING_L as usize] = BEFORE;
    t[VIRAMA as usize][JOINING_D as usize] = BEFORE;
    t[BEFORE as usize][JOINING_L as usize] = BEFORE;
    t[BEFORE as usize][JOINING_D as usize] = BEFORE;
    t[BEFORE as usize][JOINING_T as usize] = BEFORE;
    t[BEFORE as usize][JOIN_ZWNJ as usize] = AFTER;
    t[BEFORE as usize][JOIN_ZWJ as usize] = FAIL;
    t[BEFORE as usize][JOIN_VIRAMA as usize] = BEFORE_VIRAMA;
    t[BEFORE_VIRAMA as usize][JOINING_L as usize] = BEFORE;
    t[BEFORE_VIRAMA as usize][JOINING_D as usize] = BEFORE;
    t[BEFORE_VIRAMA as usize][JOINING_T as usize] = BEFORE;
    t[AFTER as usize][JOINING_L as usize] = FAIL;
    t[AFTER as usize][JOINING_D as usize] = BEFORE;
    t[AFTER as usize][JOINING_T as usize] = AFTER;
    t[AFTER as usize][JOINING_R as usize] = START;
    t[AFTER as usize][JOIN_ZWNJ as usize] = FAIL;
    t[AFTER as usize][JOIN_ZWJ as usize] = FAIL;
    t[AFTER as usize][JOIN_VIRAMA as usize] = AFTER;
    t[FAIL as usize] = [FAIL; 8];
    t
};

const BASE: i32 = 36;
const DAMP: i32 = 700;
const INITIAL_BIAS: i32 = 72;
const INITIAL_N: i32 = 128;
const SKEW: i32 = 38;
const TMAX: i32 = 26;
const TMIN: i32 = 1;

/// Go's `madd`: `a + b*c`, or `None` past `math.MaxInt32`.
fn madd(a: i32, b: i32, c: i32) -> Option<i32> {
    let p = i64::from(b) * i64::from(c);
    if p > i64::from(i32::MAX) - i64::from(a) {
        return None;
    }
    i32::try_from(i64::from(a) + p).ok()
}

fn threshold(k: i32, bias: i32) -> i32 {
    if k <= bias {
        TMIN
    } else if k >= bias + TMAX {
        TMAX
    } else {
        k - bias
    }
}

/// Go's punycode `decode`; `string(output)` turns surrogates into U+FFFD.
#[allow(clippy::many_single_char_names)] // mirrors Go
fn decode(enc: &str) -> Option<String> {
    if enc.is_empty() {
        return Some(String::new());
    }
    let e = enc.as_bytes();
    let mut pos = enc.rfind('-').map_or(0, |p| p + 1);
    if pos == 1 {
        return None;
    }
    if pos == e.len() {
        return Some(enc[..e.len() - 1].to_owned());
    }
    let mut out: Vec<i32> = if pos == 0 {
        Vec::new()
    } else {
        enc[..pos - 1]
            .chars()
            .map(|c| u32::from(c).cast_signed())
            .collect()
    };
    let (mut i, mut n, mut bias) = (0i32, INITIAL_N, INITIAL_BIAS);
    while pos < e.len() {
        let (old_i, mut w) = (i, 1i32);
        let mut k = BASE;
        loop {
            let digit = decode_digit(*e.get(pos)?)?;
            pos += 1;
            i = madd(i, digit, w)?;
            let t = threshold(k, bias);
            if digit < t {
                break;
            }
            w = madd(0, w, BASE - t)?;
            k += BASE;
        }
        if out.len() >= 1024 {
            return None;
        }
        let x = i32::try_from(out.len() + 1).ok()?;
        bias = adapt(i - old_i, x, old_i == 0);
        n = n.checked_add(i / x)?;
        i %= x;
        if !(0..=0x10_FFFF).contains(&n) {
            return None;
        }
        out.insert(usize::try_from(i).ok()?, n);
        i += 1;
    }
    Some(
        out.into_iter()
            .map(|r| char::from_u32(r.cast_unsigned()).unwrap_or('\u{fffd}'))
            .collect(),
    )
}

/// Go's punycode `encode` with the `xn--` prefix.
#[allow(clippy::many_single_char_names)] // mirrors Go
fn encode(s: &str) -> Option<String> {
    let mut out = String::from(ACE_PREFIX);
    let (mut delta, mut n, mut bias) = (0i32, INITIAL_N, INITIAL_BIAS);
    let (mut b, mut remaining) = (0i32, 0i32);
    for r in s.chars() {
        if r == '\u{fffd}' {
            return None;
        }
        if r.is_ascii() {
            b += 1;
            out.push(r);
        } else {
            remaining += 1;
        }
    }
    let mut h = b;
    if b > 0 {
        out.push('-');
    }
    let runes: Vec<i32> = s.chars().map(|c| u32::from(c).cast_signed()).collect();
    while remaining != 0 {
        let m = runes
            .iter()
            .copied()
            .filter(|&r| r >= n)
            .min()
            .unwrap_or(i32::MAX);
        delta = madd(delta, m - n, h + 1)?;
        n = m;
        for &r in &runes {
            if r < n {
                delta = delta.checked_add(1)?;
                continue;
            }
            if r > n {
                continue;
            }
            let mut q = delta;
            let mut k = BASE;
            loop {
                let t = threshold(k, bias);
                if q < t {
                    break;
                }
                out.push(encode_digit(t + (q - t) % (BASE - t)));
                q = (q - t) / (BASE - t);
                k += BASE;
            }
            out.push(encode_digit(q));
            bias = adapt(delta, h + 1, h == b);
            delta = 0;
            h += 1;
            remaining -= 1;
        }
        delta += 1;
        n += 1;
    }
    Some(out)
}

fn decode_digit(x: u8) -> Option<i32> {
    match x {
        b'0'..=b'9' => Some(i32::from(x - b'0') + 26),
        b'A'..=b'Z' => Some(i32::from(x - b'A')),
        b'a'..=b'z' => Some(i32::from(x - b'a')),
        _ => None,
    }
}

fn encode_digit(d: i32) -> char {
    let d = u8::try_from(d).unwrap_or(u8::MAX);
    match d {
        0..26 => char::from(b'a' + d),
        26..36 => char::from(b'0' + d - 26),
        _ => unreachable!("idna: internal error in punycode encoding"),
    }
}

fn adapt(delta: i32, num_points: i32, first: bool) -> i32 {
    let mut delta = if first { delta / DAMP } else { delta / 2 };
    delta += delta / num_points;
    let mut k = 0;
    while delta > ((BASE - TMIN) * TMAX) / 2 {
        delta /= BASE - TMIN;
        k += BASE;
    }
    k + (BASE - TMIN + 1) * delta / (delta + SKEW)
}

/// Go's `norm.NFC.IsNormalString`, over runes rather than UTF-8 bytes (equivalent for valid
/// UTF-8, which is all `decode` produces).
mod norm {
    use super::tables::{NFC, NFC_DECOMP, RECOMP};

    const MAX_NON_STARTERS: u8 = 30;

    /// Go's `Properties` (without `pos` and `size`, as entries are runes, and the unused `tccc`).
    #[derive(Clone, Copy, Default)]
    struct Props {
        ccc: u8,
        n_lead: u8,
        flags: u8,
        decomp: Option<&'static str>,
    }

    impl Props {
        fn of(c: char) -> Self {
            let c = u32::from(c);
            let i = NFC.partition_point(|&(_, hi, _, _)| hi < c);
            match NFC.get(i) {
                Some(&(lo, _, [ccc, _tccc, n_lead, flags], d)) if lo <= c => Self {
                    ccc,
                    n_lead,
                    flags,
                    decomp: NFC_DECOMP.get(usize::from(d)).copied(),
                },
                _ => Self::default(),
            }
        }

        fn boundary_before(self) -> bool {
            self.ccc == 0 && !self.combines_backward()
        }
        fn is_yes_c(self) -> bool {
            self.flags & 0x10 == 0
        }
        fn combines_backward(self) -> bool {
            self.flags & 0x8 != 0
        }
        fn has_decomposition(self) -> bool {
            self.flags & 0x4 != 0
        }
        fn n_trailing_non_starters(self) -> u8 {
            self.flags & 0x03
        }
    }

    #[derive(PartialEq)]
    enum Ss {
        Success,
        Starter,
        Overflow,
    }

    /// Go's `streamSafe.next`.
    fn ss_next(ss: &mut u8, p: Props) -> Ss {
        let n = p.n_lead;
        *ss += n;
        if *ss > MAX_NON_STARTERS {
            *ss = 0;
            return Ss::Overflow;
        }
        if n == 0 {
            *ss = p.n_trailing_non_starters();
            return Ss::Starter;
        }
        Ss::Success
    }

    /// Go's `formInfo.quickSpan` for NFC at EOF: `(n, ok)`.
    fn quick_span(s: &[char], mut i: usize) -> (usize, bool) {
        let mut last_cc = 0u8;
        let mut ss = 0u8;
        let mut last_seg_start = i;
        let n = s.len();
        while i < n {
            let j = i + s[i..].iter().take_while(|c| c.is_ascii()).count();
            if i != j {
                i = j;
                last_seg_start = i - 1;
                last_cc = 0;
                ss = 0;
                continue;
            }
            let info = Props::of(s[i]);
            match ss_next(&mut ss, info) {
                Ss::Starter => last_seg_start = i,
                Ss::Overflow => return (last_seg_start, false),
                Ss::Success => {
                    if last_cc > info.ccc {
                        return (last_seg_start, false);
                    }
                }
            }
            if !info.is_yes_c() {
                break;
            }
            last_cc = info.ccc;
            i += 1;
        }
        if i == n {
            (n, true)
        } else {
            (last_seg_start, false)
        }
    }

    /// Go's `reorderBuffer` with the `IsNormalString` flusher, which compares the composed
    /// runes with the source from `bp` on.
    struct Rb<'a> {
        src: &'a [char],
        runes: Vec<(char, Props)>,
        ss: u8,
        bp: usize,
    }

    impl Rb<'_> {
        fn do_flush(&mut self) -> bool {
            self.compose();
            let mut ok = true;
            for &(c, _) in &self.runes {
                if self.src.get(self.bp) != Some(&c) {
                    ok = false;
                    break;
                }
                self.bp += 1;
            }
            self.runes.clear();
            ok
        }

        fn insert_ordered(&mut self, c: char, info: Props) {
            let mut n = self.runes.len();
            if info.ccc > 0 {
                while n > 0 && self.runes[n - 1].1.ccc > info.ccc {
                    n -= 1;
                }
            }
            self.runes.insert(n, (c, info));
        }

        /// `insertFlush`; `false` for `iShortDst`.
        fn insert_flush(&mut self, c: char, info: Props) -> bool {
            if is_hangul(c) {
                self.decompose_hangul(c);
                return true;
            }
            if info.has_decomposition() {
                return self.insert_decomposed(info.decomp.unwrap_or(""));
            }
            self.insert_ordered(c, info);
            true
        }

        fn insert_decomposed(&mut self, d: &str) -> bool {
            for c in d.chars() {
                let info = Props::of(c);
                if info.boundary_before() && !self.runes.is_empty() && !self.do_flush() {
                    return false;
                }
                self.insert_ordered(c, info);
            }
            true
        }

        fn insert_cgj(&mut self) {
            self.insert_ordered('\u{34f}', Props::default());
        }

        fn decompose_hangul(&mut self, c: char) {
            let r = u32::from(c) - HANGUL_BASE;
            let x = r % JAMO_T_COUNT;
            let r = r / JAMO_T_COUNT;
            self.append_rune(JAMO_L_BASE + r / JAMO_V_COUNT);
            self.append_rune(JAMO_V_BASE + r % JAMO_V_COUNT);
            if x != 0 {
                self.append_rune(JAMO_T_BASE + x);
            }
        }

        fn append_rune(&mut self, r: u32) {
            let c = char::from_u32(r).unwrap_or('\u{fffd}');
            self.runes.push((c, Props::default()));
        }

        fn assign_rune(&mut self, pos: usize, r: u32) {
            let c = char::from_u32(r).unwrap_or('\u{fffd}');
            self.runes[pos] = (c, Props::default());
        }

        #[allow(clippy::many_single_char_names)] // mirrors Go
        fn combine_hangul(&mut self, mut s: usize, mut i: usize, mut k: usize) {
            let bn = self.runes.len();
            while i < bn {
                let ccc_b = self.runes[k - 1].1.ccc;
                let ccc_c = self.runes[i].1.ccc;
                if ccc_b == 0 {
                    s = k - 1;
                }
                if s != k - 1 && ccc_b >= ccc_c {
                    self.runes[k] = self.runes[i];
                    k += 1;
                } else {
                    let l = u32::from(self.runes[s].0);
                    let v = u32::from(self.runes[i].0);
                    if (JAMO_L_BASE..JAMO_L_END).contains(&l)
                        && (JAMO_V_BASE..JAMO_V_END).contains(&v)
                    {
                        self.assign_rune(
                            s,
                            HANGUL_BASE
                                + (l - JAMO_L_BASE) * JAMO_VT_COUNT
                                + (v - JAMO_V_BASE) * JAMO_T_COUNT,
                        );
                    } else if (HANGUL_BASE..HANGUL_END).contains(&l)
                        && JAMO_T_BASE < v
                        && v < JAMO_T_END
                        && (l - HANGUL_BASE).is_multiple_of(JAMO_T_COUNT)
                    {
                        self.assign_rune(s, l + v - JAMO_T_BASE);
                    } else {
                        if self.runes[i].1.combines_backward()
                            && let Some(c) = combine(l, v)
                        {
                            self.assign_rune(s, c);
                            i += 1;
                            continue;
                        }
                        self.runes[k] = self.runes[i];
                        k += 1;
                    }
                }
                i += 1;
            }
            self.runes.truncate(k);
        }

        fn compose(&mut self) {
            let bn = self.runes.len();
            if bn == 0 {
                return;
            }
            let mut k = 1;
            let mut s = 0;
            let mut i = 1;
            while i < bn {
                if is_jamo_vt(self.runes[i].0) {
                    self.combine_hangul(s, i, k);
                    return;
                }
                let ii = self.runes[i].1;
                let ccc_b = self.runes[k - 1].1.ccc;
                let ccc_c = ii.ccc;
                let mut blocked = false;
                if ccc_b == 0 {
                    s = k - 1;
                } else {
                    blocked = s != k - 1 && ccc_b >= ccc_c;
                }
                if ii.combines_backward()
                    && !blocked
                    && let Some(c) = combine(u32::from(self.runes[s].0), u32::from(self.runes[i].0))
                {
                    self.assign_rune(s, c);
                    i += 1;
                    continue;
                }
                self.runes[k] = self.runes[i];
                k += 1;
                i += 1;
            }
            self.runes.truncate(k);
        }
    }

    /// Go's `decomposeSegment` at EOF; `None` for a negative (error) result.
    fn decompose_segment(rb: &mut Rb<'_>, mut sp: usize) -> Option<usize> {
        let mut info = Props::of(rb.src[sp]);
        let flush = match ss_next(&mut rb.ss, info) {
            Ss::Starter => !rb.runes.is_empty(),
            Ss::Overflow => {
                rb.insert_cgj();
                true
            }
            Ss::Success => false,
        };
        if !flush {
            if !rb.insert_flush(rb.src[sp], info) {
                return None;
            }
            loop {
                sp += 1;
                if sp >= rb.src.len() {
                    break;
                }
                info = Props::of(rb.src[sp]);
                match ss_next(&mut rb.ss, info) {
                    Ss::Starter => break,
                    Ss::Overflow => {
                        rb.insert_cgj();
                        break;
                    }
                    Ss::Success => {}
                }
                if !rb.insert_flush(rb.src[sp], info) {
                    return None;
                }
            }
        }
        rb.do_flush().then_some(sp)
    }

    /// Go's `Form.IsNormalString` for NFC.
    pub(super) fn is_nfc(s: &str) -> bool {
        let src: Vec<char> = s.chars().collect();
        let (bp, ok) = quick_span(&src, 0);
        if ok {
            return true;
        }
        let mut rb = Rb {
            src: &src,
            runes: Vec::new(),
            ss: 0,
            bp,
        };
        let mut bp = bp;
        while bp < src.len() {
            rb.bp = bp;
            let Some(next) = decompose_segment(&mut rb, bp) else {
                return false;
            };
            bp = quick_span(&src, next).0;
        }
        true
    }

    fn combine(a: u32, b: u32) -> Option<u32> {
        RECOMP
            .binary_search_by(|&(x, y, _)| (x, y).cmp(&(a, b)))
            .ok()
            .map(|i| RECOMP[i].2)
    }

    const HANGUL_BASE: u32 = 0xAC00;
    const HANGUL_END: u32 = HANGUL_BASE + JAMO_LVT_COUNT;
    const JAMO_L_BASE: u32 = 0x1100;
    const JAMO_L_END: u32 = 0x1113;
    const JAMO_V_BASE: u32 = 0x1161;
    const JAMO_V_END: u32 = 0x1176;
    const JAMO_T_BASE: u32 = 0x11A7;
    const JAMO_T_END: u32 = 0x11C3;
    const JAMO_T_COUNT: u32 = 28;
    const JAMO_V_COUNT: u32 = 21;
    const JAMO_VT_COUNT: u32 = 21 * 28;
    const JAMO_LVT_COUNT: u32 = 19 * 21 * 28;

    fn is_hangul(c: char) -> bool {
        (HANGUL_BASE..HANGUL_END).contains(&u32::from(c))
    }

    /// Go's `isJamoVT`: the UTF-8 lead bytes `E1 84..87`, i.e. U+1100..U+11FF.
    fn is_jamo_vt(c: char) -> bool {
        (0x1100..=0x11FF).contains(&u32::from(c))
    }
}

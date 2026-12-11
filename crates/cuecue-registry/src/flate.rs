//! Go 1.27's `compress/flate` compressor at level 5, the level `archive/zip` deflates with, so
//! that module zips (and so their digests) are byte-identical to the ones Go `cue` builds.
//!
//! Only what level 5 reaches is ported: `deflate.go`'s `deflateFast` step, `level5.go`,
//! `deflatefast.go`, `token.go`, `huffman_code.go` and `huffman_bit_writer.go`. Go buffers its
//! output in 6-byte groups; the bit stream is the same however it is cut, so bytes go straight
//! to a `Vec`.

#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::cast_lossless,
    clippy::cast_precision_loss,
    clippy::too_many_lines,
    clippy::unreadable_literal,
    clippy::excessive_precision,
    // Go's names and shapes, kept so the port reads against the source.
    clippy::many_single_char_names,
    clippy::similar_names,
    clippy::items_after_statements,
    clippy::struct_field_names,
    clippy::explicit_counter_loop,
    clippy::verbose_bit_mask
)]

/// Deflates `data` as `flate.NewWriter(w, 5)` followed by `Write(data)` and `Close()` does.
pub(crate) fn deflate(data: &[u8]) -> Vec<u8> {
    let mut c = Compressor::new();
    let mut b = data;
    while !b.is_empty() {
        if c.window_end as usize == c.window.len() {
            c.deflate_fast();
        }
        let n = b.len().min(c.window.len() - c.window_end as usize);
        let we = c.window_end as usize;
        c.window[we..we + n].copy_from_slice(&b[..n]);
        c.window_end += n as i32;
        b = &b[n..];
    }
    // `compressor.close`.
    c.sync = true;
    c.deflate_fast();
    c.w.write_stored_header(0, true);
    c.w.flush();
    c.w.o.out
}

// ---- deflate.go ----

const MAX_MATCH_LENGTH: i32 = 258;
const MAX_STORE_BLOCK_SIZE: usize = 65535;

struct Compressor {
    w: HuffmanBitWriter,
    window: Vec<u8>,
    window_end: i32,
    tokens: Tokens,
    fast: FastEncL5,
    sync: bool,
}

impl Compressor {
    fn new() -> Self {
        let mut w = HuffmanBitWriter::new();
        w.log_new_table_penalty = 7;
        Self {
            w,
            window: vec![0; MAX_STORE_BLOCK_SIZE],
            window_end: 0,
            tokens: Tokens::new(),
            fast: FastEncL5::new(),
            sync: false,
        }
    }

    fn write_stored_block(&mut self, end: usize) {
        self.w.write_stored_header(end, false);
        self.w.o.write_bytes(&self.window[..end]);
    }

    /// `deflateFast`.
    fn deflate_fast(&mut self) {
        let we = self.window_end;
        if (we as usize) < self.window.len() {
            if !self.sync {
                return;
            }
            if we < 128 {
                if we == 0 {
                    return;
                }
                if we <= 32 {
                    self.write_stored_block(we as usize);
                } else {
                    self.w
                        .write_block_huff(false, &self.window[..we as usize], true);
                }
                self.tokens.reset();
                self.window_end = 0;
                self.fast.fg.reset();
                return;
            }
        }
        let input = &self.window[..we as usize];
        self.fast.encode(&mut self.tokens, input);
        if self.tokens.n == 0 {
            self.write_stored_block(we as usize);
        } else if i32::from(self.tokens.n) > we - (we >> 4) {
            self.w.write_block_huff(false, input, self.sync);
        } else {
            self.w
                .write_block_dynamic(&mut self.tokens, false, input, self.sync);
        }
        self.tokens.reset();
        self.window_end = 0;
    }
}

// ---- deflatefast.go ----

const TABLE_BITS: u8 = 15;
const TABLE_SIZE: usize = 1 << TABLE_BITS;
const HASH_LONG_BYTES: u8 = 7;
const BASE_MATCH_OFFSET: i32 = 1;
const BASE_MATCH_LENGTH: i32 = 3;
const MAX_MATCH_OFFSET: i32 = 1 << 15;
const ALLOC_HISTORY: usize = MAX_STORE_BLOCK_SIZE * 5;
const BUFFER_RESET: i32 =
    ((1i64 << 31) - ALLOC_HISTORY as i64 - MAX_STORE_BLOCK_SIZE as i64 - 1) as i32;

/// `fastGen`: the history the fast encoders match against. Go's `cap(hist)` is either 0 or
/// `allocHistory`, which `allocated` stands for.
struct FastGen {
    hist: Vec<u8>,
    allocated: bool,
    cur: i32,
}

impl FastGen {
    fn add_block(&mut self, src: &[u8]) -> i32 {
        let cap = if self.allocated { ALLOC_HISTORY } else { 0 };
        if self.hist.len() + src.len() > cap {
            if self.allocated {
                let offset = self.hist.len() - MAX_MATCH_OFFSET as usize;
                self.hist
                    .copy_within(offset..offset + MAX_MATCH_OFFSET as usize, 0);
                self.cur += offset as i32;
                self.hist.truncate(MAX_MATCH_OFFSET as usize);
            } else {
                self.hist = Vec::with_capacity(ALLOC_HISTORY);
                self.allocated = true;
            }
        }
        let s = self.hist.len() as i32;
        self.hist.extend_from_slice(src);
        s
    }

    fn reset(&mut self) {
        if !self.allocated {
            self.hist = Vec::with_capacity(ALLOC_HISTORY);
            self.allocated = true;
        }
        if self.cur <= BUFFER_RESET {
            self.cur += MAX_MATCH_OFFSET + self.hist.len() as i32;
        }
        self.hist.clear();
    }
}

const PRIME4_BYTES: u32 = 2_654_435_761;
const PRIME7_BYTES: u64 = 58_295_818_150_454_627;

/// `hashLen` for the 4- and 7-byte hashes level 5 uses.
fn hash_len(u: u64, b: u8, n: u8) -> usize {
    if n == 7 {
        ((u << (64 - 56)).wrapping_mul(PRIME7_BYTES) >> (64 - b)) as usize
    } else {
        ((u as u32).wrapping_mul(PRIME4_BYTES) >> (32 - b)) as usize
    }
}

fn load32(b: &[u8], i: i32) -> u32 {
    let i = i as usize;
    u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]])
}

fn load64(b: &[u8], i: i32) -> u64 {
    let i = i as usize;
    let mut a = [0u8; 8];
    a.copy_from_slice(&b[i..i + 8]);
    u64::from_le_bytes(a)
}

/// `matchLen`: the length of the common prefix of `a` and `b`, at most `a.len()`.
fn match_len(a: &[u8], b: &[u8]) -> i32 {
    a.iter().zip(b).take_while(|(x, y)| x == y).count() as i32
}

fn match_len_limited(s: i32, t: i32, src: &[u8]) -> i32 {
    let (s, t) = (s as usize, t as usize);
    let a = &src[s..(s + MAX_MATCH_LENGTH as usize - 4).min(src.len())];
    match_len(a, &src[t..])
}

fn match_len_long(s: i32, t: i32, src: &[u8]) -> i32 {
    match_len(&src[s as usize..], &src[t as usize..])
}

// ---- level5.go ----

/// `tableEntryPrev` as `(cur, prev)` offsets.
type EntryPrev = (i32, i32);

struct FastEncL5 {
    fg: FastGen,
    table: Vec<i32>,
    b_table: Vec<EntryPrev>,
}

fn push(e: &mut EntryPrev, v: i32) {
    e.1 = e.0;
    e.0 = v;
}

impl FastEncL5 {
    fn new() -> Self {
        Self {
            fg: FastGen {
                hist: Vec::new(),
                allocated: false,
                cur: MAX_STORE_BLOCK_SIZE as i32,
            },
            table: vec![0; TABLE_SIZE],
            b_table: vec![(0, 0); TABLE_SIZE],
        }
    }

    fn encode(&mut self, dst: &mut Tokens, src: &[u8]) {
        const INPUT_MARGIN: i32 = 12 - 1;
        const MIN_NON_LITERAL_BLOCK_SIZE: usize = 1 + 1 + INPUT_MARGIN as usize;
        const SHORT: u8 = 4;
        const LONG: u8 = HASH_LONG_BYTES;
        const MMO: i32 = MAX_MATCH_OFFSET;
        while self.fg.cur >= BUFFER_RESET {
            if self.fg.hist.is_empty() {
                self.table.fill(0);
                self.b_table.fill((0, 0));
                self.fg.cur = MMO;
                break;
            }
            let cur = self.fg.cur;
            let min_off = cur + self.fg.hist.len() as i32 - MMO;
            for v in &mut self.table {
                *v = if *v <= min_off { 0 } else { *v - cur + MMO };
            }
            for v in &mut self.b_table {
                if v.0 <= min_off {
                    *v = (0, 0);
                } else {
                    v.0 = v.0 - cur + MMO;
                    v.1 = if v.1 <= min_off { 0 } else { v.1 - cur + MMO };
                }
            }
            self.fg.cur = MMO;
        }
        let mut s = self.fg.add_block(src);
        if src.len() < MIN_NON_LITERAL_BLOCK_SIZE {
            dst.n = src.len() as u16;
            return;
        }
        let Self { fg, table, b_table } = self;
        let src = fg.hist.as_slice();
        let cur = fg.cur;
        let mut next_emit = s;
        let s_limit = src.len() as i32 - INPUT_MARGIN;
        let mut cv = load64(src, s);
        'outer: loop {
            const SKIP_LOG: i32 = 6;
            const DO_EVERY: i32 = 1;
            let mut next_s = s;
            let mut l: i32 = 0;
            let mut t: i32;
            loop {
                let mut next_hash_s = hash_len(cv, TABLE_BITS, SHORT);
                let mut next_hash_l = hash_len(cv, TABLE_BITS, LONG);
                s = next_s;
                next_s = s + DO_EVERY + ((s - next_emit) >> SKIP_LOG);
                if next_s > s_limit {
                    break 'outer;
                }
                let s_candidate = table[next_hash_s];
                let mut l_candidate = b_table[next_hash_l];
                let next = load64(src, next_s);
                let entry = s + cur;
                table[next_hash_s] = entry;
                push(&mut b_table[next_hash_l], entry);
                next_hash_s = hash_len(next, TABLE_BITS, SHORT);
                next_hash_l = hash_len(next, TABLE_BITS, LONG);

                t = l_candidate.0 - cur;
                if s - t < MMO {
                    if cv as u32 == load32(src, t) {
                        table[next_hash_s] = next_s + cur;
                        push(&mut b_table[next_hash_l], next_s + cur);
                        let t2 = l_candidate.1 - cur;
                        if s - t2 < MMO && cv as u32 == load32(src, t2) {
                            l = match_len_limited(s + 4, t + 4, src) + 4;
                            let ml1 = match_len_limited(s + 4, t2 + 4, src) + 4;
                            if ml1 > l {
                                t = t2;
                                l = ml1;
                                break;
                            }
                        }
                        break;
                    }
                    t = l_candidate.1 - cur;
                    if s - t < MMO && cv as u32 == load32(src, t) {
                        table[next_hash_s] = next_s + cur;
                        push(&mut b_table[next_hash_l], next_s + cur);
                        break;
                    }
                }
                t = s_candidate - cur;
                if s - t < MMO && cv as u32 == load32(src, t) {
                    l = match_len_limited(s + 4, t + 4, src) + 4;
                    l_candidate = b_table[next_hash_l];
                    table[next_hash_s] = next_s + cur;
                    push(&mut b_table[next_hash_l], next_s + cur);
                    let mut t2 = l_candidate.0 - cur;
                    if next_s - t2 < MMO {
                        if load32(src, t2) == next as u32 {
                            let ml = match_len_limited(next_s + 4, t2 + 4, src) + 4;
                            if ml > l {
                                t = t2;
                                s = next_s;
                                l = ml;
                                break;
                            }
                        }
                        t2 = l_candidate.1 - cur;
                        if next_s - t2 < MMO && load32(src, t2) == next as u32 {
                            let ml = match_len_limited(next_s + 4, t2 + 4, src) + 4;
                            if ml > l {
                                t = t2;
                                s = next_s;
                                l = ml;
                                break;
                            }
                        }
                    }
                    break;
                }
                cv = next;
            }

            if l == 0 {
                l = match_len_long(s + 4, t + 4, src) + 4;
            } else if l == MAX_MATCH_LENGTH {
                l += match_len_long(s + l, t + l, src);
            }

            let s_at = s + l;
            if l < 30 && s_at < s_limit {
                const SKIP_BEGINNING: i32 = 2;
                let e_long = b_table[hash_len(load64(src, s_at), TABLE_BITS, LONG)].0;
                let t2 = e_long - cur - l + SKIP_BEGINNING;
                let s2 = s + SKIP_BEGINNING;
                let off = s2 - t2;
                if t2 >= 0 && off < MMO && off > 0 {
                    let l2 = match_len_long(s2, t2, src);
                    if l2 > l {
                        t = t2;
                        l = l2;
                        s = s2;
                    }
                }
            }

            while t > 0 && s > next_emit && src[(t - 1) as usize] == src[(s - 1) as usize] {
                s -= 1;
                t -= 1;
                l += 1;
            }
            if next_emit < s {
                dst.emit_literals(&src[next_emit as usize..s as usize]);
            }

            dst.add_match_long(l, (s - t - BASE_MATCH_OFFSET) as u32);
            s += l;
            next_emit = s;
            if next_s >= s {
                s = next_s + 1;
            }
            if s >= s_limit {
                break 'outer;
            }

            const HASH_EVERY: i32 = 3;
            let mut i = s - l + 1;
            if i < s - 1 {
                let mut cv = load64(src, i);
                let mut t = i + cur;
                table[hash_len(cv, TABLE_BITS, SHORT)] = t;
                push(&mut b_table[hash_len(cv, TABLE_BITS, LONG)], t);
                cv >>= 8;
                t += 1;
                push(&mut b_table[hash_len(cv, TABLE_BITS, LONG)], t);
                cv >>= 8;
                t += 1;
                table[hash_len(cv, TABLE_BITS, SHORT)] = t;
                i += 4;
                while i < s - 1 {
                    let cv = load64(src, i);
                    let t = i + cur;
                    push(&mut b_table[hash_len(cv, TABLE_BITS, LONG)], t);
                    table[hash_len(cv >> 8, TABLE_BITS, SHORT)] = t + 1;
                    i += HASH_EVERY;
                }
            }

            let x = load64(src, s - 1);
            let o = cur + s - 1;
            table[hash_len(x, TABLE_BITS, SHORT)] = o;
            push(&mut b_table[hash_len(x, TABLE_BITS, LONG)], o);
            cv = x >> 8;
        }
        // emitRemainder
        if (next_emit as usize) < src.len() {
            if dst.n == 0 {
                return;
            }
            dst.emit_literals(&src[next_emit as usize..]);
        }
    }
}

// ---- token.go ----

const LENGTH_SHIFT: u32 = 22;
const OFFSET_MASK: u32 = (1 << LENGTH_SHIFT) - 1;
const MATCH_TYPE: u32 = 1 << 30;
const MATCH_OFFSET_ONLY_MASK: u32 = 0xffff;

static LENGTH_CODES: [u8; 256] = {
    let mut t = [0u8; 256];
    let mut i = 0;
    while i < 256 {
        t[i] = length_code_of(i as u32);
        i += 1;
    }
    t
};

/// The length code (0-based, from 257) of match length `len + 3`, as `lengthCodes` tabulates.
const fn length_code_of(len: u32) -> u8 {
    let mut code = 28;
    while code > 0 && (LENGTH_BASE[code] as u32) > len {
        code -= 1;
    }
    code as u8
}

/// `offsetCode`.
fn offset_code(off: u32) -> u32 {
    if off < 256 {
        OFFSET_CODES[off as usize]
    } else {
        OFFSET_CODES[(off >> 7) as u8 as usize] + 14
    }
}

/// `offsetCodes`: the offset code of offsets below 256.
static OFFSET_CODES: [u32; 256] = {
    let mut t = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut code = 0;
        // `offsetBase` of codes 0..16.
        let base: [u32; 16] = [0, 1, 2, 3, 4, 6, 8, 12, 16, 24, 32, 48, 64, 96, 128, 192];
        while code < 15 && base[code + 1] <= i as u32 {
            code += 1;
        }
        t[i] = code as u32;
        i += 1;
    }
    t
};

/// `tokens`: a block's tokens with their histograms.
struct Tokens {
    extra_hist: [u16; 32],
    off_hist: [u16; 32],
    lit_hist: [u16; 256],
    n: u16,
    tokens: Vec<u32>,
}

impl Tokens {
    fn new() -> Self {
        Self {
            extra_hist: [0; 32],
            off_hist: [0; 32],
            lit_hist: [0; 256],
            n: 0,
            tokens: vec![0; 1 << 16],
        }
    }

    fn reset(&mut self) {
        if self.n == 0 {
            return;
        }
        self.n = 0;
        self.lit_hist = [0; 256];
        self.extra_hist = [0; 32];
        self.off_hist = [0; 32];
    }

    fn emit_literals(&mut self, lit: &[u8]) {
        for &v in lit {
            self.tokens[self.n as usize] = u32::from(v);
            self.lit_hist[v as usize] = self.lit_hist[v as usize].wrapping_add(1);
            self.n = self.n.wrapping_add(1);
        }
    }

    fn add_match_long(&mut self, mut xlength: i32, xoffset: u32) {
        let oc = offset_code(xoffset);
        let xoffset = xoffset | oc << 16;
        while xlength > 0 {
            let mut xl = xlength;
            if xl > 258 {
                xl = if xl > 258 + BASE_MATCH_LENGTH {
                    258
                } else {
                    258 - BASE_MATCH_LENGTH
                };
            }
            xlength -= xl;
            xl -= BASE_MATCH_LENGTH;
            let lc = LENGTH_CODES[xl as u8 as usize] as usize + 1;
            self.extra_hist[lc] = self.extra_hist[lc].wrapping_add(1);
            self.off_hist[(oc & 31) as usize] = self.off_hist[(oc & 31) as usize].wrapping_add(1);
            self.tokens[self.n as usize] = MATCH_TYPE | (xl as u32) << LENGTH_SHIFT | xoffset;
            self.n = self.n.wrapping_add(1);
        }
    }

    fn add_eob(&mut self) {
        self.tokens[self.n as usize] = END_BLOCK_MARKER as u32;
        self.extra_hist[0] = self.extra_hist[0].wrapping_add(1);
        self.n = self.n.wrapping_add(1);
    }

    /// `EstimatedBits`.
    fn estimated_bits(&self) -> i32 {
        let mut shannon = 0f32;
        let mut bits = 0i32;
        let mut n_matches = 0i32;
        let total = i32::from(self.n);
        if total > 0 {
            let inv_total = 1.0 / total as f32;
            for &v in &self.lit_hist {
                if v > 0 {
                    let n = f32::from(v);
                    shannon = fmadd32(shannon, (-m_fast_log2(n * inv_total)).clamp(1.0, 15.0), n);
                }
            }
            shannon += 15.0;
            for (i, &v) in self.extra_hist[1..LITERAL_COUNT - 256].iter().enumerate() {
                if v > 0 {
                    let n = f32::from(v);
                    shannon = fmadd32(shannon, (-m_fast_log2(n * inv_total)).clamp(1.0, 15.0), n);
                    bits += i32::from(LENGTH_EXTRA_BITS[i & 31]) * i32::from(v);
                    n_matches += i32::from(v);
                }
            }
        }
        if n_matches > 0 {
            let inv_total = 1.0 / n_matches as f32;
            for (i, &v) in self.off_hist[..OFFSET_CODE_COUNT].iter().enumerate() {
                if v > 0 {
                    let n = f32::from(v);
                    shannon = fmadd32(shannon, (-m_fast_log2(n * inv_total)).clamp(1.0, 15.0), n);
                    bits += i32::from(OFFSET_EXTRA_BITS[i & 31]) * i32::from(v);
                }
            }
        }
        shannon as i32 + bits
    }
}

// Go's compiler fuses a floating-point add or subtract of a product into one instruction,
// rounding once, on the architectures that have one (arm64, ppc64, s390x, riscv64, loong64;
// not amd64 by default). Go's own output therefore depends on the architecture; follow it.
#[cfg(any(
    target_arch = "aarch64",
    target_arch = "powerpc64",
    target_arch = "s390x",
    target_arch = "riscv64",
    target_arch = "loongarch64"
))]
const FUSED: bool = true;
#[cfg(not(any(
    target_arch = "aarch64",
    target_arch = "powerpc64",
    target_arch = "s390x",
    target_arch = "riscv64",
    target_arch = "loongarch64"
)))]
const FUSED: bool = false;

/// `a + x*y`, as Go compiles it.
fn fmadd32(a: f32, x: f32, y: f32) -> f32 {
    if FUSED { x.mul_add(y, a) } else { a + x * y }
}

/// `a + x*y`, as Go compiles it.
fn fmadd64(a: f64, x: f64, y: f64) -> f64 {
    if FUSED { x.mul_add(y, a) } else { a + x * y }
}

/// `mFastLog2`.
fn m_fast_log2(val: f32) -> f32 {
    let mut ux = val.to_bits() as i32;
    let mut log2 = (((ux >> 23) & 255) - 128) as f32;
    ux &= -0x7f80_0001;
    ux = ux.wrapping_add(127 << 23);
    let mant = f32::from_bits(ux as u32);
    // ((-0.34484843)*mant+2.02466578)*mant - 0.67487759
    let inner = fmadd32(2.024_665_78, -0.344_848_43, mant);
    let outer = if FUSED {
        inner.mul_add(mant, -0.674_877_59)
    } else {
        inner * mant - 0.674_877_59
    };
    log2 += outer;
    log2
}

// ---- huffman_code.go ----

const LITERAL_COUNT: usize = 286;

#[derive(Clone, Copy, Default)]
struct LiteralNode {
    literal: u16,
    freq: u16,
}

/// `hcode`: the length in the low byte, the (bit-reversed) code above it.
fn hlen(h: u32) -> u8 {
    h as u8
}

fn hcode64(h: u32) -> u64 {
    u64::from(h >> 8)
}

fn newhcode(code: u16, length: u8) -> u32 {
    u32::from(length) | u32::from(code) << 8
}

fn reverse_bits(x: u16, b: u8) -> u16 {
    (x << ((16 - b) & 15)).reverse_bits()
}

struct HuffmanEncoder {
    codes: Vec<u32>,
    bit_count: [i32; 17],
    freqcache: Vec<LiteralNode>,
}

#[derive(Clone, Copy, Default)]
struct LevelInfo {
    level: i32,
    last_freq: i32,
    next_char_freq: i32,
    next_pair_freq: i32,
    needed: i32,
}

impl HuffmanEncoder {
    fn new(size: usize) -> Self {
        Self {
            codes: vec![0; size],
            bit_count: [0; 17],
            freqcache: vec![LiteralNode::default(); LITERAL_COUNT + 1],
        }
    }

    fn fixed_literal() -> Self {
        let mut h = Self::new(LITERAL_COUNT);
        for ch in 0..LITERAL_COUNT as u16 {
            let (bits, size) = match ch {
                0..144 => (ch + 48, 8),
                144..256 => (ch + 400 - 144, 9),
                256..280 => (ch - 256, 7),
                _ => (ch + 192 - 280, 8),
            };
            h.codes[ch as usize] = newhcode(reverse_bits(bits, size), size);
        }
        h
    }

    fn fixed_offset() -> Self {
        let mut h = Self::new(30);
        for ch in 0..30u16 {
            h.codes[ch as usize] = newhcode(reverse_bits(ch, 5), 5);
        }
        h
    }

    /// `bitLength`.
    fn bit_length(&self, freq: &[u16]) -> i32 {
        let mut total = 0;
        for (i, &f) in freq.iter().enumerate() {
            if f != 0 {
                total += i32::from(f) * i32::from(hlen(self.codes[i]));
            }
        }
        total
    }

    /// `canEncodeLen`.
    fn can_encode_len(&self, freq: &[u16]) -> i32 {
        let mut total = 0;
        for (i, &f) in freq.iter().enumerate() {
            if f != 0 {
                let code = self.codes[i];
                if code == 0 {
                    return i32::MAX;
                }
                total += i32::from(f) * i32::from(hlen(code));
            }
        }
        total
    }

    /// `bitCounts` over `freqcache[..n]`; returns `maxBits`, the bit counts being in
    /// `bit_count[..=maxBits]`.
    fn bit_counts(&mut self, n: usize, mut max_bits: i32) -> usize {
        const MAX_BITS_LIMIT: usize = 16;
        let list = &mut self.freqcache;
        let n32 = n as i32;
        list[n] = LiteralNode {
            literal: u16::MAX,
            freq: u16::MAX,
        };
        if max_bits > n32 - 1 {
            max_bits = n32 - 1;
        }
        let mut levels = [LevelInfo::default(); MAX_BITS_LIMIT];
        let mut leaf_counts = [[0i32; MAX_BITS_LIMIT]; MAX_BITS_LIMIT];
        for level in 1..=max_bits as usize {
            levels[level] = LevelInfo {
                level: level as i32,
                last_freq: i32::from(list[1].freq),
                next_char_freq: i32::from(list[2].freq),
                next_pair_freq: i32::from(list[0].freq) + i32::from(list[1].freq),
                needed: 0,
            };
            leaf_counts[level][level] = 2;
            if level == 1 {
                levels[level].next_pair_freq = i32::MAX;
            }
        }
        levels[max_bits as usize].needed = 2 * n32 - 4;
        let mut level = max_bits as usize;
        while level < 16 {
            if levels[level].next_pair_freq == i32::MAX && levels[level].next_char_freq == i32::MAX
            {
                levels[level].needed = 0;
                levels[level + 1].next_pair_freq = i32::MAX;
                level += 1;
                continue;
            }
            let prev_freq = levels[level].last_freq;
            if levels[level].next_char_freq < levels[level].next_pair_freq {
                let nn = leaf_counts[level][level] + 1;
                levels[level].last_freq = levels[level].next_char_freq;
                leaf_counts[level][level] = nn;
                let e = list[nn as usize];
                levels[level].next_char_freq = if e.literal < u16::MAX {
                    i32::from(e.freq)
                } else {
                    i32::MAX
                };
            } else {
                levels[level].last_freq = levels[level].next_pair_freq;
                let save = leaf_counts[level][level];
                leaf_counts[level] = leaf_counts[level - 1];
                leaf_counts[level][level] = save;
                levels[(levels[level].level - 1) as usize].needed = 2;
            }
            levels[level].needed -= 1;
            if levels[level].needed == 0 {
                if levels[level].level == max_bits {
                    break;
                }
                levels[(levels[level].level + 1) as usize].next_pair_freq =
                    prev_freq.wrapping_add(levels[level].last_freq);
                level += 1;
            } else {
                while levels[level - 1].needed > 0 {
                    level -= 1;
                }
            }
        }
        assert_eq!(
            leaf_counts[max_bits as usize][max_bits as usize], n32,
            "leafCounts[maxBits][maxBits] != n"
        );
        let counts = leaf_counts[max_bits as usize];
        let mut bits = 1;
        for level in (1..=max_bits as usize).rev() {
            self.bit_count[bits] = counts[level] - counts[level - 1];
            bits += 1;
        }
        max_bits as usize
    }

    /// `assignEncodingAndSize` over `freqcache[..count]`.
    fn assign_encoding_and_size(&mut self, max_bits: usize, count: usize) {
        let mut code: u16 = 0;
        let mut end = count;
        for n in 0..=max_bits {
            let bits = self.bit_count[n];
            code <<= 1;
            if n == 0 || bits == 0 {
                continue;
            }
            let chunk = &mut self.freqcache[end - bits as usize..end];
            chunk.sort_unstable_by_key(|x| x.literal);
            for node in chunk.iter() {
                self.codes[node.literal as usize] = newhcode(reverse_bits(code, n as u8), n as u8);
                code = code.wrapping_add(1);
            }
            end -= bits as usize;
        }
    }

    /// `generate`.
    fn generate(&mut self, freq: &[u16], max_bits: i32) {
        let mut count = 0;
        for (i, &f) in freq.iter().enumerate() {
            if f != 0 {
                self.freqcache[count] = LiteralNode {
                    literal: i as u16,
                    freq: f,
                };
                count += 1;
            } else {
                self.codes[i] = 0;
            }
        }
        self.freqcache[count] = LiteralNode::default();
        if count <= 2 {
            for i in 0..count {
                let lit = self.freqcache[i].literal as usize;
                self.codes[lit] = newhcode(i as u16, 1);
            }
            return;
        }
        self.freqcache[..count]
            .sort_unstable_by_key(|x| (i32::from(x.freq) << 10) + i32::from(x.literal));
        let max_bits = self.bit_counts(count, max_bits);
        self.assign_encoding_and_size(max_bits, count);
    }
}

// ---- huffman_bit_writer.go ----

const OFFSET_CODE_COUNT: usize = 30;
const END_BLOCK_MARKER: usize = 256;
const LENGTH_CODES_START: usize = 257;
const CODEGEN_CODE_COUNT: usize = 19;
const BAD_CODE: u8 = 255;
const MAX_PREDEFINED_TOKENS: u16 = 250;
const LENGTH_EXTRA_BITS_MIN_CODE: u8 = 8;
const OFFSET_EXTRA_BITS_MIN_CODE: u32 = 4;

static LENGTH_EXTRA_BITS: [u8; 32] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0, 0, 0, 0,
];

const LENGTH_BASE: [u8; 32] = [
    0, 1, 2, 3, 4, 5, 6, 7, 8, 10, 12, 14, 16, 20, 24, 28, 32, 40, 48, 56, 64, 80, 96, 112, 128,
    160, 192, 224, 255, 0, 0, 0,
];

static OFFSET_EXTRA_BITS: [i8; 32] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13, 14, 14,
];

static OFFSET_COMBINED: [u32; 32] = [
    0x0, 0x0, 0x0, 0x0, 0x401, 0x601, 0x802, 0xc02, 0x1003, 0x1803, 0x2004, 0x3004, 0x4005, 0x6005,
    0x8006, 0xc006, 0x10007, 0x18007, 0x20008, 0x30008, 0x40009, 0x60009, 0x8000a, 0xc000a,
    0x10000b, 0x18000b, 0x20000c, 0x30000c, 0x40000d, 0x60000d, 0x0, 0x0,
];

static CODEGEN_ORDER: [usize; 19] = [
    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
];

/// The bit stream: `huffmanBitWriter`'s `bits`, `nbits` and output.
struct BitOut {
    out: Vec<u8>,
    bits: u64,
    nbits: u8,
}

impl BitOut {
    /// `writeBits` / `writeCode`.
    fn put(&mut self, v: u64, nb: u8) {
        self.bits |= v << (self.nbits & 63);
        self.nbits += nb;
        if self.nbits >= 48 {
            self.out.extend_from_slice(&self.bits.to_le_bytes()[..6]);
            self.bits >>= 48;
            self.nbits -= 48;
        }
    }

    fn code(&mut self, c: u32) {
        self.put(hcode64(c), hlen(c));
    }

    /// The pending bits, padded to a byte (`flush` without the end-of-block code).
    fn drain(&mut self) {
        while self.nbits != 0 {
            self.out.push(self.bits as u8);
            self.bits >>= 8;
            self.nbits = self.nbits.saturating_sub(8);
        }
        self.bits = 0;
    }

    /// `writeBytes`.
    fn write_bytes(&mut self, bytes: &[u8]) {
        assert!(self.nbits & 7 == 0, "writeBytes with unfinished bits");
        while self.nbits != 0 {
            self.out.push(self.bits as u8);
            self.bits >>= 8;
            self.nbits -= 8;
        }
        self.out.extend_from_slice(bytes);
    }

    /// `writeTokens`.
    fn write_tokens(&mut self, tokens: &[u32], len_codes: &[u32], off_codes: &[u32]) {
        let mut tokens = tokens;
        let mut defer_eob = false;
        if tokens.last() == Some(&(END_BLOCK_MARKER as u32)) {
            tokens = &tokens[..tokens.len() - 1];
            defer_eob = true;
        }
        for &t in tokens {
            if t < 256 {
                self.code(len_codes[t as usize]);
                continue;
            }
            let length = (t >> LENGTH_SHIFT) as u8;
            let len_code = LENGTH_CODES[length as usize] & 31;
            self.code(len_codes[LENGTH_CODES_START + len_code as usize]);
            if len_code >= LENGTH_EXTRA_BITS_MIN_CODE {
                let extra = length - LENGTH_BASE[len_code as usize];
                self.put(u64::from(extra), LENGTH_EXTRA_BITS[len_code as usize]);
            }
            let offset = t & OFFSET_MASK;
            let off_code = (offset >> 16) & 31;
            self.code(off_codes[off_code as usize]);
            if off_code >= OFFSET_EXTRA_BITS_MIN_CODE {
                let comb = OFFSET_COMBINED[off_code as usize];
                self.put(
                    u64::from(offset.wrapping_sub(comb >> 8) & MATCH_OFFSET_ONLY_MASK),
                    comb as u8,
                );
            }
        }
        if defer_eob {
            self.code(len_codes[END_BLOCK_MARKER]);
        }
    }
}

struct HuffmanBitWriter {
    o: BitOut,
    wrote_huffman: bool,
    literal_encoding: HuffmanEncoder,
    tmp_lit_encoding: HuffmanEncoder,
    offset_encoding: HuffmanEncoder,
    codegen_encoding: HuffmanEncoder,
    fixed_literal: HuffmanEncoder,
    fixed_offset: HuffmanEncoder,
    huff_offset: HuffmanEncoder,
    prev_header: i32,
    log_new_table_penalty: u32,
    literal_freq: [u16; LENGTH_CODES_START + 32],
    offset_freq: [u16; 32],
    codegen_freq: [u16; CODEGEN_CODE_COUNT],
    codegen: [u8; LITERAL_COUNT + OFFSET_CODE_COUNT + 1],
}

/// `generateCodegen`: the run-length encoded code lengths of `lit[..num_literals]` and
/// `off[..num_offsets]`, with their frequencies.
fn generate_codegen(
    codegen: &mut [u8],
    codegen_freq: &mut [u16; CODEGEN_CODE_COUNT],
    num_literals: usize,
    num_offsets: usize,
    lit: &[u32],
    off: &[u32],
) {
    *codegen_freq = [0; CODEGEN_CODE_COUNT];
    for i in 0..num_literals {
        codegen[i] = hlen(lit[i]);
    }
    for i in 0..num_offsets {
        codegen[num_literals + i] = hlen(off[i]);
    }
    codegen[num_literals + num_offsets] = BAD_CODE;
    let mut size = codegen[0];
    let mut count: i32 = 1;
    let mut out = 0;
    let mut in_index = 1;
    while size != BAD_CODE {
        let next_size = codegen[in_index];
        in_index += 1;
        if next_size == size {
            count += 1;
            continue;
        }
        if size == 0 {
            while count >= 11 {
                let n = count.min(138);
                codegen[out] = 18;
                codegen[out + 1] = (n - 11) as u8;
                out += 2;
                codegen_freq[18] += 1;
                count -= n;
            }
            if count >= 3 {
                codegen[out] = 17;
                codegen[out + 1] = (count - 3) as u8;
                out += 2;
                codegen_freq[17] += 1;
                count = 0;
            }
        } else {
            codegen[out] = size;
            out += 1;
            codegen_freq[size as usize] += 1;
            count -= 1;
            while count >= 3 {
                let n = count.min(6);
                codegen[out] = 16;
                codegen[out + 1] = (n - 3) as u8;
                out += 2;
                codegen_freq[16] += 1;
                count -= n;
            }
        }
        count -= 1;
        while count >= 0 {
            codegen[out] = size;
            out += 1;
            codegen_freq[size as usize] += 1;
            count -= 1;
        }
        size = next_size;
        count = 1;
    }
    codegen[out] = BAD_CODE;
}

impl HuffmanBitWriter {
    fn new() -> Self {
        let mut huff_offset = HuffmanEncoder::new(OFFSET_CODE_COUNT);
        let mut freq = [0u16; OFFSET_CODE_COUNT];
        freq[0] = 1;
        huff_offset.generate(&freq, 15);
        Self {
            o: BitOut {
                out: Vec::new(),
                bits: 0,
                nbits: 0,
            },
            wrote_huffman: false,
            literal_encoding: HuffmanEncoder::new(LITERAL_COUNT),
            tmp_lit_encoding: HuffmanEncoder::new(LITERAL_COUNT),
            offset_encoding: HuffmanEncoder::new(OFFSET_CODE_COUNT),
            codegen_encoding: HuffmanEncoder::new(CODEGEN_CODE_COUNT),
            fixed_literal: HuffmanEncoder::fixed_literal(),
            fixed_offset: HuffmanEncoder::fixed_offset(),
            huff_offset,
            prev_header: 0,
            log_new_table_penalty: 0,
            literal_freq: [0; LENGTH_CODES_START + 32],
            offset_freq: [0; 32],
            codegen_freq: [0; CODEGEN_CODE_COUNT],
            codegen: [0; LITERAL_COUNT + OFFSET_CODE_COUNT + 1],
        }
    }

    fn write_eob(&mut self) {
        self.o.code(self.literal_encoding.codes[END_BLOCK_MARKER]);
    }

    /// `canReuse`.
    fn can_reuse(&self, t: &Tokens) -> bool {
        let unencodable =
            |hist: &[u16], codes: &[u32]| hist.iter().zip(codes).any(|(&v, &c)| v != 0 && c == 0);
        !(unencodable(
            &t.off_hist[..OFFSET_CODE_COUNT],
            &self.offset_encoding.codes,
        ) || unencodable(
            &t.extra_hist[..LITERAL_COUNT - 256],
            &self.literal_encoding.codes[256..LITERAL_COUNT],
        ) || unencodable(&t.lit_hist, &self.literal_encoding.codes[..256]))
    }

    /// `flush`.
    fn flush(&mut self) {
        if self.prev_header > 0 {
            self.write_eob();
            self.prev_header = 0;
        }
        self.o.drain();
    }

    fn codegens(&self) -> usize {
        let mut n = self.codegen_freq.len();
        while n > 4 && self.codegen_freq[CODEGEN_ORDER[n - 1]] == 0 {
            n -= 1;
        }
        n
    }

    /// `headerSize`.
    fn header_size(&self) -> (i32, usize) {
        let n = self.codegens();
        let f = |i: usize| i32::from(self.codegen_freq[i]);
        (
            3 + 5
                + 5
                + 4
                + 3 * n as i32
                + self.codegen_encoding.bit_length(&self.codegen_freq)
                + f(16) * 2
                + f(17) * 3
                + f(18) * 7,
            n,
        )
    }

    fn dynamic_reuse_size(&self) -> i32 {
        self.literal_encoding.bit_length(&self.literal_freq)
            + self.offset_encoding.bit_length(&self.offset_freq)
    }

    fn dynamic_size(&self, extra_bits: i32) -> (i32, usize) {
        let (header, n) = self.header_size();
        (header + self.dynamic_reuse_size() + extra_bits, n)
    }

    fn extra_bit_size(&self) -> i32 {
        let mut total = 0;
        for (i, &n) in self.literal_freq[257..LITERAL_COUNT].iter().enumerate() {
            total += i32::from(n) * i32::from(LENGTH_EXTRA_BITS[i & 31]);
        }
        for (i, &n) in self.offset_freq[..OFFSET_CODE_COUNT].iter().enumerate() {
            total += i32::from(n) * i32::from(OFFSET_EXTRA_BITS[i & 31]);
        }
        total
    }

    fn fixed_size(&self, extra_bits: i32) -> i32 {
        3 + self.fixed_literal.bit_length(&self.literal_freq)
            + self.fixed_offset.bit_length(&self.offset_freq)
            + extra_bits
    }

    /// `storedSize` of a non-nil input.
    fn stored_size(input: &[u8]) -> (i32, bool) {
        if input.len() <= MAX_STORE_BLOCK_SIZE {
            (((input.len() + 5) * 8) as i32, true)
        } else {
            (0, false)
        }
    }

    fn write_dynamic_header(
        &mut self,
        num_literals: usize,
        num_offsets: usize,
        num_codegens: usize,
        is_eof: bool,
    ) {
        self.o.put(if is_eof { 5 } else { 4 }, 3);
        self.o.put((num_literals - 257) as u64, 5);
        self.o.put((num_offsets - 1) as u64, 5);
        self.o.put((num_codegens - 4) as u64, 4);
        for &ord in &CODEGEN_ORDER[..num_codegens] {
            self.o
                .put(u64::from(hlen(self.codegen_encoding.codes[ord])), 3);
        }
        let mut i = 0;
        loop {
            let code_word = self.codegen[i];
            i += 1;
            if code_word == BAD_CODE {
                break;
            }
            self.o.code(self.codegen_encoding.codes[code_word as usize]);
            let extra = match code_word {
                16 => 2,
                17 => 3,
                18 => 7,
                _ => continue,
            };
            self.o.put(u64::from(self.codegen[i]), extra);
            i += 1;
        }
    }

    /// `writeStoredHeader`.
    fn write_stored_header(&mut self, length: usize, is_eof: bool) {
        if self.prev_header > 0 {
            self.write_eob();
            self.prev_header = 0;
        }
        if length == 0 && is_eof {
            self.write_fixed_header(is_eof);
            self.o.put(0, 7);
            self.flush();
            return;
        }
        self.o.put(u64::from(is_eof), 3);
        self.flush();
        self.o.put(length as u64, 16);
        self.o.put(u64::from(!(length as u16)), 16);
    }

    fn write_stored(&mut self, input: &[u8], eof: bool) {
        self.write_stored_header(input.len(), eof);
        self.o.write_bytes(input);
    }

    /// `writeFixedHeader`.
    fn write_fixed_header(&mut self, is_eof: bool) {
        if self.prev_header > 0 {
            self.write_eob();
            self.prev_header = 0;
        }
        self.o.put(if is_eof { 3 } else { 2 }, 3);
    }

    fn write_fixed_block(&mut self, tokens: &mut Tokens, eof: bool, sync: bool) {
        self.write_fixed_header(eof);
        if !sync {
            tokens.add_eob();
        }
        self.o.write_tokens(
            &tokens.tokens[..tokens.n as usize],
            &self.fixed_literal.codes,
            &self.fixed_offset.codes,
        );
    }

    /// `writeBlockDynamic`.
    fn write_block_dynamic(&mut self, tokens: &mut Tokens, eof: bool, input: &[u8], sync: bool) {
        let sync = sync || eof;
        if sync {
            tokens.add_eob();
        } else {
            tokens.extra_hist[0] = 1;
        }
        if (self.wrote_huffman || eof) && self.prev_header > 0 {
            self.write_eob();
            self.prev_header = 0;
            self.wrote_huffman = false;
        }
        if self.prev_header > 0 && !self.can_reuse(tokens) {
            self.write_eob();
            self.prev_header = 0;
        }
        let (num_literals, num_offsets) = self.index_tokens(tokens);
        let mut extra_bits = 0;
        let (ssize, storable) = Self::stored_size(input);
        if storable || self.prev_header > 0 {
            extra_bits = self.extra_bit_size();
        }
        if self.prev_header > 0 {
            let size;
            let mut new_size = self.prev_header + tokens.estimated_bits();
            new_size += i32::from(hlen(self.literal_encoding.codes[END_BLOCK_MARKER]))
                + (new_size >> self.log_new_table_penalty);
            let reuse_size = self.dynamic_reuse_size() + extra_bits;
            if new_size < reuse_size {
                self.write_eob();
                size = new_size;
                self.prev_header = 0;
            } else {
                size = reuse_size;
            }
            if tokens.n < MAX_PREDEFINED_TOKENS {
                let pre_size = self.fixed_size(extra_bits) + 7;
                if pre_size < size {
                    if storable && ssize <= size {
                        self.write_stored(input, eof);
                        return;
                    }
                    self.write_fixed_block(tokens, eof, sync);
                    return;
                }
            }
            if storable && ssize <= size {
                self.write_stored(input, eof);
                return;
            }
        }
        if self.prev_header == 0 {
            self.literal_freq[END_BLOCK_MARKER] = 1;
            self.literal_encoding
                .generate(&self.literal_freq[..LITERAL_COUNT], 15);
            self.offset_encoding
                .generate(&self.offset_freq[..OFFSET_CODE_COUNT], 15);
            generate_codegen(
                &mut self.codegen,
                &mut self.codegen_freq,
                num_literals,
                num_offsets,
                &self.literal_encoding.codes,
                &self.offset_encoding.codes,
            );
            self.codegen_encoding.generate(&self.codegen_freq, 7);
            let (size, num_codegens) = self.dynamic_size(extra_bits);
            if tokens.n < MAX_PREDEFINED_TOKENS {
                let pre_size = self.fixed_size(extra_bits);
                if pre_size <= size {
                    if storable && ssize <= pre_size {
                        self.write_stored(input, eof);
                        return;
                    }
                    self.write_fixed_block(tokens, eof, sync);
                    return;
                }
            }
            if storable && ssize <= size {
                self.write_stored(input, eof);
                return;
            }
            self.write_dynamic_header(num_literals, num_offsets, num_codegens, eof);
            if !sync {
                self.prev_header = self.header_size().0;
            }
            self.wrote_huffman = false;
        }
        if sync {
            self.prev_header = 0;
        }
        self.o.write_tokens(
            &tokens.tokens[..tokens.n as usize],
            &self.literal_encoding.codes,
            &self.offset_encoding.codes,
        );
    }

    /// `indexTokens`.
    fn index_tokens(&mut self, t: &Tokens) -> (usize, usize) {
        self.literal_freq[..256].copy_from_slice(&t.lit_hist);
        self.literal_freq[256..288].copy_from_slice(&t.extra_hist);
        self.offset_freq = t.off_hist;
        if t.n == 0 {
            return (0, 0);
        }
        let mut num_literals = self.literal_freq.len();
        while self.literal_freq[num_literals - 1] == 0 {
            num_literals -= 1;
        }
        let mut num_offsets = self.offset_freq.len();
        while num_offsets > 0 && self.offset_freq[num_offsets - 1] == 0 {
            num_offsets -= 1;
        }
        if num_offsets == 0 {
            self.offset_freq[0] = 1;
            num_offsets = 1;
        }
        (num_literals, num_offsets)
    }

    /// `writeBlockHuff`.
    fn write_block_huff(&mut self, eof: bool, input: &[u8], sync: bool) {
        const NUM_LITERALS: usize = END_BLOCK_MARKER + 1;
        const GUESS_HEADER_SIZE_BITS: i32 = 70 * 8;
        self.literal_freq = [0; LENGTH_CODES_START + 32];
        if !self.wrote_huffman {
            self.offset_freq = [0; 32];
        }
        for &b in input {
            self.literal_freq[b as usize] = self.literal_freq[b as usize].wrapping_add(1);
        }
        let (ssize, storable) = Self::stored_size(input);
        if storable && input.len() > 1024 {
            let mut abs = 0f64;
            let avg = input.len() as f64 / 256.0;
            let max = (input.len() * 2) as f64;
            for &v in &self.literal_freq[..256] {
                let diff = f64::from(v) - avg;
                abs = fmadd64(abs, diff, diff);
                if abs >= max {
                    break;
                }
            }
            if abs < max {
                self.write_stored(input, eof);
                return;
            }
        }
        self.literal_freq[END_BLOCK_MARKER] = 1;
        self.tmp_lit_encoding
            .generate(&self.literal_freq[..NUM_LITERALS], 15);
        let mut est_bits = self
            .tmp_lit_encoding
            .can_encode_len(&self.literal_freq[..NUM_LITERALS]);
        if est_bits < i32::MAX {
            est_bits += self.prev_header;
            if self.prev_header == 0 {
                est_bits += GUESS_HEADER_SIZE_BITS;
            }
            est_bits += est_bits >> self.log_new_table_penalty;
        }
        if storable && ssize <= est_bits {
            self.write_stored(input, eof);
            return;
        }
        if self.prev_header > 0 {
            let reuse_size = self
                .literal_encoding
                .can_encode_len(&self.literal_freq[..256]);
            if est_bits < reuse_size {
                self.write_eob();
                self.prev_header = 0;
            }
        }
        if self.prev_header == 0 {
            std::mem::swap(&mut self.literal_encoding, &mut self.tmp_lit_encoding);
            generate_codegen(
                &mut self.codegen,
                &mut self.codegen_freq,
                NUM_LITERALS,
                1,
                &self.literal_encoding.codes,
                &self.huff_offset.codes,
            );
            self.codegen_encoding.generate(&self.codegen_freq, 7);
            let num_codegens = self.codegens();
            self.write_dynamic_header(NUM_LITERALS, 1, num_codegens, eof);
            self.wrote_huffman = true;
            self.prev_header = self.header_size().0;
        }
        for &b in input {
            self.o.code(self.literal_encoding.codes[b as usize]);
        }
        if eof || sync {
            self.write_eob();
            self.prev_header = 0;
            self.wrote_huffman = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read as _;

    fn inflate(b: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        flate2::read::DeflateDecoder::new(b)
            .read_to_end(&mut out)
            .expect("valid deflate stream");
        out
    }

    #[test]
    fn tables_match_go() {
        // Spot checks against Go's literal `lengthCodes` and `offsetCodes` tables.
        assert_eq!(&LENGTH_CODES[..12], &[0, 1, 2, 3, 4, 5, 6, 7, 8, 8, 9, 9]);
        assert_eq!(LENGTH_CODES[254], 27);
        assert_eq!(LENGTH_CODES[255], 28);
        assert_eq!(&OFFSET_CODES[..9], &[0, 1, 2, 3, 4, 4, 5, 5, 6]);
        assert_eq!(OFFSET_CODES[255], 15);
        assert_eq!(offset_code(32767), 29);
    }

    #[test]
    fn round_trips() {
        let mut rng = 0x2545_f491_4f6c_dd1d_u64;
        let mut next = || {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng
        };
        let words = [
            &b"package foo\n"[..],
            b"x: 1\n",
            b"import \"strings\"\n",
            b"{\n\t",
            b"}\n",
            b"abcdefgh",
        ];
        for len in [0, 1, 31, 33, 127, 128, 1000, 70_000, 200_000, 400_000] {
            let mut text = Vec::new();
            let mut random = Vec::new();
            while text.len() < len {
                text.extend_from_slice(words[(next() % words.len() as u64) as usize]);
                random.push(next() as u8);
            }
            text.truncate(len);
            for data in [&text, &random] {
                assert_eq!(inflate(&deflate(data)), *data, "len {len}");
            }
        }
    }
}

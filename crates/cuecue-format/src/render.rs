//! Renders a [`Doc`] to text: a port of Go's `internal/pretty/render.go`.

use crate::doc::{Cells, D, Doc, DocId, Docs, HARD, SPACE, StoredRow};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    Break,
    Flat,
}

#[derive(Clone, Copy)]
struct Walk {
    mode: Mode,
    inf: bool,
    noop: bool,
}

impl Walk {
    fn enter_noop(&mut self) {
        if self.mode == Mode::Break {
            self.noop = true;
        }
    }

    fn group_runs_fit_test(&mut self) -> bool {
        if self.noop {
            self.noop = false;
            return false;
        }
        self.mode == Mode::Break
    }

    fn enter_finite(&mut self) {
        self.mode = Mode::Break;
        self.inf = false;
    }

    fn branch(self, broken: Doc, flat: Doc) -> Doc {
        if self.mode == Mode::Break {
            broken
        } else {
            flat
        }
    }
}

#[derive(Clone, Copy)]
struct Frame {
    indent: usize,
    w: Walk,
    doc: Doc,
}

#[derive(Clone, Copy, Default)]
struct CellInfo {
    width: usize,
    can_break: bool,
}

/// Measured cells of a row, inline (rows have at most [`Cells::CAP`] cells).
#[derive(Clone, Copy, Default)]
struct CellInfos {
    buf: [CellInfo; Cells::CAP],
    len: u8,
}

impl CellInfos {
    fn push(&mut self, c: CellInfo) {
        self.buf[self.len as usize] = c;
        self.len += 1;
    }
}

impl std::ops::Deref for CellInfos {
    type Target = [CellInfo];
    fn deref(&self) -> &[CellInfo] {
        &self.buf[..self.len as usize]
    }
}

#[derive(Clone, Copy, Default)]
struct RowInfo {
    broken: bool,
    cells: CellInfos,
    raw_width: usize,
    raw_can_break: bool,
}

/// Rendering configuration (Go's `pretty.Config`).
pub(crate) struct Config<'s> {
    pub(crate) indent: &'s str,
    pub(crate) indent_width: usize,
    pub(crate) width: usize,
    pub(crate) prefix: &'s str,
}

struct Renderer<'d, 's> {
    docs: &'d Docs,
    cfg: &'d Config<'s>,
    prefix_width: usize,
    out: &'d mut String,
    col: usize,
    last_indent: usize,
    stack: Vec<Frame>,
    /// Scratch stack for [`measure`], reused across calls.
    mstack: Vec<(Doc, Walk)>,
    /// Scratch for `render_table`/`render_segment`, reused across tables.
    info: Vec<RowInfo>,
    col_count: Vec<usize>,
    col_max: Vec<usize>,
}

/// Go's `Config.Render`, appending to `out`.
pub(crate) fn render(docs: &Docs, cfg: &Config<'_>, doc: Doc, out: &mut String) {
    let base = out.len();
    let mut r = Renderer {
        docs,
        cfg,
        prefix_width: cfg.prefix.chars().count(),
        out,
        col: 0,
        last_indent: 0,
        stack: Vec::with_capacity(64),
        mstack: Vec::with_capacity(64),
        info: Vec::new(),
        col_count: Vec::new(),
        col_max: Vec::new(),
    };
    if !cfg.prefix.is_empty() {
        r.out.push_str(cfg.prefix);
        r.col = r.prefix_width;
    }
    r.render_in_mode(0, Mode::Break, false, doc);
    let tail = cfg.prefix.len() + 1;
    if !cfg.prefix.is_empty()
        && out.len() >= base + tail
        && out[out.len() - tail..].starts_with('\n')
        && out.ends_with(cfg.prefix)
    {
        out.truncate(out.len() - cfg.prefix.len());
    }
}

impl Renderer<'_, '_> {
    fn render_in_mode(&mut self, indent: usize, mode: Mode, inf: bool, doc: Doc) {
        crate::grow(|| self.render_in_mode_inner(indent, mode, inf, doc));
    }

    fn render_in_mode_inner(&mut self, indent: usize, mode: Mode, inf: bool, doc: Doc) {
        if doc.is_none() {
            return;
        }
        let base = self.stack.len();
        self.stack.push(Frame {
            indent,
            w: Walk {
                mode,
                inf,
                noop: false,
            },
            doc,
        });
        while self.stack.len() > base {
            let Some(mut f) = self.stack.pop() else { break };
            // Single-child nodes and a `Cat`'s left side continue with `f` in place rather
            // than round-tripping through the stack.
            while let Some(id) = f.doc {
                match self.docs.get(id) {
                    D::Str(t) => {
                        self.out.push_str(self.docs.str(t));
                        self.col += t.width as usize;
                        break;
                    }
                    D::Soft(t) => {
                        if f.w.mode == Mode::Flat {
                            self.out.push_str(self.docs.str(t));
                            self.col += t.width as usize;
                        } else {
                            self.newline(f.indent);
                        }
                        break;
                    }
                    D::Hard => {
                        self.newline(f.indent);
                        break;
                    }
                    D::Bare => {
                        self.out.push('\n');
                        self.col = 0;
                        break;
                    }
                    D::Cat(l, r) => {
                        self.stack.push(Frame { doc: Some(r), ..f });
                        f.doc = Some(l);
                    }
                    D::Nest(c) => {
                        f.indent += 1;
                        f.doc = Some(c);
                    }
                    D::Group(c) => {
                        if f.w.group_runs_fit_test() && (f.w.inf || self.cfg.width > self.col) {
                            let remaining = if f.w.inf {
                                0
                            } else {
                                self.cfg.width - self.col
                            };
                            let (w, broken, _) = measure(
                                self.docs,
                                Some(c),
                                Mode::Flat,
                                remaining,
                                &mut self.mstack,
                            );
                            if !broken && (f.w.inf || w <= remaining) {
                                f.w.mode = Mode::Flat;
                            }
                        }
                        f.doc = Some(c);
                    }
                    D::NextGroupNoop(c) => {
                        f.w.enter_noop();
                        f.doc = Some(c);
                    }
                    D::Infinite(c) => {
                        f.w.inf = true;
                        f.doc = Some(c);
                    }
                    D::Finite(c) => {
                        f.w.enter_finite();
                        f.doc = Some(c);
                    }
                    D::Switch { broken, flat } => f.doc = f.w.branch(broken, flat),
                    D::Table { start, len } => {
                        self.render_table(f, start, len);
                        break;
                    }
                    D::BodyShape { body, trailing } => {
                        self.render_body_shape(f, body, trailing);
                        break;
                    }
                }
            }
        }
    }

    fn render_body_shape(&mut self, mut f: Frame, body: DocId, trailing: Doc) {
        if f.w.mode == Mode::Flat {
            f.doc = Some(body);
            self.stack.push(f);
            return;
        }
        let outer = f.indent;
        let new_indent = outer + 1;
        let avail = self
            .cfg
            .width
            .saturating_sub(new_indent * self.cfg.indent_width)
            .max(1);
        let (w, broken, _) = measure(self.docs, Some(body), Mode::Flat, avail, &mut self.mstack);
        if broken || w > avail {
            f.w.mode = Mode::Break;
            f.doc = Some(body);
            self.stack.push(f);
            return;
        }
        self.stack.push(Frame {
            indent: outer,
            doc: Some(HARD),
            ..f
        });
        if trailing.is_some() {
            let mut c = f;
            c.indent = new_indent;
            c.w.mode = Mode::Flat;
            c.doc = trailing;
            self.stack.push(c);
        }
        let mut b = f;
        b.indent = new_indent;
        b.w.mode = Mode::Flat;
        b.doc = Some(body);
        self.stack.push(b);
        self.stack.push(Frame {
            indent: new_indent,
            doc: Some(HARD),
            ..f
        });
    }

    fn render_table(&mut self, f: Frame, start: u32, len: u32) {
        let rows = self.docs.rows(start, len);
        if f.w.mode == Mode::Flat {
            for (i, row) in rows.iter().enumerate() {
                if i > 0 {
                    self.render_in_mode(f.indent, Mode::Flat, f.w.inf, row.sep);
                }
                if row.raw.is_some() {
                    self.render_in_mode(f.indent, Mode::Flat, f.w.inf, row.raw);
                    continue;
                }
                for (j, &cell) in self.docs.row_cells(row).iter().enumerate() {
                    if j > 0 {
                        self.out.push(' ');
                        self.col += 1;
                    }
                    self.render_in_mode(f.indent, Mode::Flat, f.w.inf, cell);
                }
            }
            return;
        }
        let avail = self
            .cfg
            .width
            .saturating_sub(f.indent * self.cfg.indent_width)
            .max(1);
        let mut rows = rows;
        let mut first = true;
        let mut info = std::mem::take(&mut self.info);
        while !rows.is_empty() {
            // Rows are measured lazily (a segment is usually far shorter than the table):
            // `longest_aligned_prefix` overwrites `info[i]` before reading it, reusing the
            // entries (and their cell buffers) left by earlier segments and tables.
            let n = self.longest_aligned_prefix(rows, avail, f.w.inf, first, &mut info);
            self.render_segment(f.indent, f.w.inf, &rows[..n], &info, !first);
            first = false;
            rows = &rows[n..];
        }
        self.info = info;
    }

    #[allow(clippy::too_many_lines)]
    fn render_segment(
        &mut self,
        indent: usize,
        inf: bool,
        rows: &[StoredRow],
        info: &[RowInfo],
        emit_first_sep: bool,
    ) {
        let docs = self.docs;
        let num_cols = rows
            .iter()
            .filter(|r| r.raw.is_none())
            .map(|r| r.cells.1 as usize)
            .max()
            .unwrap_or(0);
        let mut col_count = std::mem::take(&mut self.col_count);
        let mut col_max = std::mem::take(&mut self.col_max);
        col_count.clear();
        col_count.resize(num_cols, 0);
        col_max.clear();
        col_max.resize(num_cols, 0);
        for (i, row) in rows.iter().enumerate() {
            if row.raw.is_some() {
                continue;
            }
            let cells = docs.row_cells(row);
            for (c, cell) in cells.iter().enumerate() {
                if cell.is_some() {
                    col_count[c] += 1;
                }
            }
            for (c, w) in row_col_widths(cells, &info[i]) {
                col_max[c] = col_max[c].max(w);
            }
        }
        let mut avail = 0;
        let mut use_merged = false;
        if !inf {
            let mut aligned = 0;
            for c in 0..num_cols {
                if c > 0 && (col_max[c] > 0 || col_count[c] > 0) {
                    aligned += 1;
                }
                aligned += col_max[c];
            }
            avail = self
                .cfg
                .width
                .saturating_sub(indent * self.cfg.indent_width)
                .max(1);
            use_merged = aligned > avail;
        }
        for (i, row) in rows.iter().enumerate() {
            if i > 0 || emit_first_sep {
                self.render_in_mode(indent, Mode::Break, inf, row.sep);
            }
            if row.raw.is_some() {
                self.render_in_mode(indent, Mode::Break, inf, row.raw);
                continue;
            }
            if row.doc_comment.is_some() {
                self.render_in_mode(indent, Mode::Break, inf, row.doc_comment);
            }
            let cells = docs.row_cells(row);
            let last_non_nil = cells.iter().rposition(Option::is_some);
            self.last_indent = indent;
            if use_merged && row.merged_first_cell.is_some() {
                self.render_in_mode(indent, Mode::Break, inf, row.merged_first_cell);
                for (c, &cell) in cells.iter().enumerate().skip(2) {
                    if cell.is_none() || (col_max[c] == 0 && col_count[c] == 0) {
                        continue;
                    }
                    if Some(c) > last_non_nil {
                        break;
                    }
                    self.out.push(' ');
                    self.col += 1;
                    self.render_in_mode(indent, Mode::Break, inf, cell);
                }
                continue;
            }
            let ri = &info[i];
            let break_row = !inf
                && !ri.broken
                && row.allow_row_break
                && row.merged_first_cell.is_none()
                && ri.cells.len() >= 2
                && !ri.cells[1].can_break
                && row_flat_width(ri) > avail;
            let mut first_col = true;
            for (c, &cell) in cells.iter().enumerate() {
                if col_max[c] == 0 && col_count[c] == 0 {
                    continue;
                }
                if last_non_nil.is_none_or(|l| c > l) {
                    break;
                }
                let mut cell_indent = indent;
                if break_row && c == 1 {
                    let bi = self.last_indent + 1;
                    self.newline(bi);
                    cell_indent = bi;
                } else if !first_col {
                    self.out.push(' ');
                    self.col += 1;
                    cell_indent = cell_indent.max(self.last_indent);
                }
                first_col = false;
                let col_start = self.col;
                self.render_in_mode(cell_indent, Mode::Break, inf, cell);
                if Some(c) == last_non_nil || (c == 0 && break_row) {
                    continue;
                }
                let padding_needed = col_count[c + 1..].iter().any(|&n| n > 1);
                if !padding_needed {
                    continue;
                }
                if self.col >= col_start {
                    let actual = self.col - col_start;
                    if col_max[c] > actual {
                        let pad = col_max[c] - actual;
                        for _ in 0..pad {
                            self.out.push(' ');
                        }
                        self.col += pad;
                    }
                }
            }
        }
        self.col_count = col_count;
        self.col_max = col_max;
    }

    fn longest_aligned_prefix(
        &mut self,
        rows: &[StoredRow],
        avail: usize,
        inf: bool,
        first: bool,
        info: &mut Vec<RowInfo>,
    ) -> usize {
        let docs = self.docs;
        if rows.is_empty() {
            return 0;
        }
        let mut st = std::mem::take(&mut self.mstack);
        let mut col_max = std::mem::take(&mut self.col_max);
        col_max.clear();
        let n = Self::aligned_prefix(docs, rows, avail, inf, first, info, &mut st, &mut col_max);
        self.mstack = st;
        self.col_max = col_max;
        n
    }

    #[allow(clippy::too_many_arguments)]
    fn aligned_prefix(
        docs: &Docs,
        rows: &[StoredRow],
        avail: usize,
        inf: bool,
        first: bool,
        info: &mut Vec<RowInfo>,
        st: &mut Vec<(Doc, Walk)>,
        col_max: &mut Vec<usize>,
    ) -> usize {
        let shares_line = |i: usize| (i > 0 || !first) && !docs.can_break(rows[i].sep);
        let mut measure_row = |i: usize, info: &mut Vec<RowInfo>| {
            if info.len() <= i {
                info.resize(i + 1, RowInfo::default());
            }
            let row = &rows[i];
            let mut cs = CellInfos::default();
            if row.raw.is_some() {
                let (w, broken, cb) = measure(docs, row.raw, Mode::Break, 0, st);
                info[i] = RowInfo {
                    broken,
                    raw_width: w,
                    raw_can_break: cb,
                    cells: cs,
                };
                return;
            }
            let mut broken = false;
            for &d in docs.row_cells(row) {
                let (w, rb, cb) = measure(docs, d, Mode::Break, 0, st);
                if rb {
                    broken = true;
                    break;
                }
                cs.push(CellInfo {
                    width: w,
                    can_break: cb,
                });
            }
            info[i] = RowInfo {
                broken,
                cells: cs,
                ..RowInfo::default()
            };
        };
        let row_fits = |j: usize, col_max: &[usize], info: &[RowInfo]| {
            let ri = &info[j];
            let r = &rows[j];
            if r.raw.is_some() {
                return !ri.raw_can_break || ri.raw_width <= avail;
            }
            let mut start = 0usize;
            for (c, ci) in ri.cells.iter().enumerate() {
                if c > 0 {
                    start += col_max.get(c - 1).copied().unwrap_or(0) + 1;
                }
                if ci.can_break && ci.width as i128 > avail as i128 - start as i128 {
                    return false;
                }
            }
            inf || !r.allow_row_break
                || r.merged_first_cell.is_some()
                || ri.cells.len() < 2
                || ri.cells[1].can_break
                || row_flat_width(ri) <= avail
        };
        for i in 0..rows.len() {
            if i > 0 && shares_line(i) {
                return i;
            }
            measure_row(i, info);
            if info[i].broken || shares_line(i) {
                return i.max(1);
            }
            let mut grew = false;
            if rows[i].raw.is_none() {
                for (c, w) in row_col_widths(docs.row_cells(&rows[i]), &info[i]) {
                    if c >= col_max.len() {
                        grew = true;
                        col_max.push(w);
                    } else if w > col_max[c] {
                        grew = true;
                        col_max[c] = w;
                    }
                }
            }
            if !row_fits(i, col_max, info) {
                return i.max(1);
            }
            if grew && (0..i).any(|j| !row_fits(j, col_max, info)) {
                return i;
            }
        }
        rows.len()
    }

    fn newline(&mut self, indent: usize) {
        self.out.push('\n');
        self.out.push_str(self.cfg.prefix);
        for _ in 0..indent {
            self.out.push_str(self.cfg.indent);
        }
        self.col = self.prefix_width + indent * self.cfg.indent_width;
        self.last_indent = indent;
    }
}

fn row_col_widths<'a>(
    cells: &'a [Doc],
    ri: &'a RowInfo,
) -> impl Iterator<Item = (usize, usize)> + 'a {
    let last = cells.iter().rposition(Option::is_some);
    ri.cells.iter().enumerate().map(move |(c, ci)| {
        let w = if last.is_none_or(|l| c >= l) {
            0
        } else {
            ci.width
        };
        (c, w)
    })
}

fn row_flat_width(ri: &RowInfo) -> usize {
    let mut w = 0;
    for (c, ci) in ri.cells.iter().enumerate() {
        if !(c < 2 || ci.can_break) {
            continue;
        }
        if c > 0 {
            w += 1;
        }
        w += ci.width;
    }
    w
}

/// Go's `measureDoc`: flat width, whether a hard break occurs, and whether it could break.
/// `stack` is scratch space.
fn measure(
    docs: &Docs,
    d: Doc,
    start: Mode,
    budget: usize,
    stack: &mut Vec<(Doc, Walk)>,
) -> (usize, bool, bool) {
    if d.is_none() {
        return (0, false, false);
    }
    let mut width = 0usize;
    let mut can_break = false;
    stack.clear();
    stack.push((
        d,
        Walk {
            mode: start,
            inf: false,
            noop: false,
        },
    ));
    while let Some((mut doc, mut w)) = stack.pop() {
        if budget > 0 && width > budget {
            return (usize::MAX, false, can_break);
        }
        // As in `render_in_mode`, single children continue in place (width only grows at
        // leaves, which end the inner loop, so the budget check above is not skipped).
        while let Some(id) = doc {
            match docs.get(id) {
                D::Str(t) => {
                    width += t.width as usize;
                    break;
                }
                D::Soft(t) => {
                    width += t.width as usize;
                    if !w.inf {
                        can_break = true;
                    }
                    break;
                }
                D::Hard | D::Bare => return (0, true, true),
                D::Cat(l, r) => {
                    stack.push((Some(r), w));
                    doc = Some(l);
                }
                D::Nest(c) => doc = Some(c),
                D::Group(c) => {
                    if w.group_runs_fit_test() {
                        w.mode = Mode::Flat;
                    }
                    doc = Some(c);
                }
                D::NextGroupNoop(c) => {
                    w.enter_noop();
                    doc = Some(c);
                }
                D::Infinite(c) => {
                    w.inf = true;
                    doc = Some(c);
                }
                D::Finite(c) => {
                    w.enter_finite();
                    doc = Some(c);
                }
                D::Switch { broken, flat } => {
                    if !w.inf {
                        can_break = true;
                    }
                    doc = w.branch(broken, flat);
                }
                D::Table { start, len } => {
                    if !w.inf {
                        can_break = true;
                    }
                    for (i, row) in docs.rows(start, len).iter().enumerate() {
                        if row.has_comment || row.doc_comment.is_some() {
                            return (0, true, true);
                        }
                        if i > 0 && row.sep.is_some() {
                            stack.push((row.sep, w));
                        }
                        if row.raw.is_none() {
                            let cells = docs.row_cells(row);
                            for j in (0..cells.len()).rev() {
                                stack.push((cells[j], w));
                                if j > 0 {
                                    stack.push((Some(SPACE), w));
                                }
                            }
                        } else {
                            stack.push((row.raw, w));
                        }
                    }
                    break;
                }
                D::BodyShape { body, .. } => {
                    if !w.inf {
                        can_break = true;
                    }
                    doc = Some(body);
                }
            }
        }
    }
    (width, false, can_break)
}

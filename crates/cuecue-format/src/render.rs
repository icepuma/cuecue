//! Renders a [`Doc`] to text: a port of Go's `internal/pretty/render.go`.

use crate::doc::{D, Doc, DocId, Docs, HARD, SPACE, StoredRow};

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

#[derive(Clone, Default)]
struct RowInfo {
    broken: bool,
    cells: Vec<CellInfo>,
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
            let Some(id) = f.doc else { continue };
            match self.docs.get(id) {
                D::Str(t) => {
                    self.out.push_str(self.docs.str(t));
                    self.col += t.width as usize;
                }
                D::Soft(t) => {
                    if f.w.mode == Mode::Flat {
                        self.out.push_str(self.docs.str(t));
                        self.col += t.width as usize;
                    } else {
                        self.newline(f.indent);
                    }
                }
                D::Hard => self.newline(f.indent),
                D::Bare => {
                    self.out.push('\n');
                    self.col = 0;
                }
                D::Cat(l, r) => {
                    self.stack.push(Frame { doc: Some(r), ..f });
                    self.stack.push(Frame { doc: Some(l), ..f });
                }
                D::Nest(c) => {
                    f.indent += 1;
                    f.doc = Some(c);
                    self.stack.push(f);
                }
                D::Group(c) => {
                    if f.w.group_runs_fit_test() && (f.w.inf || self.cfg.width > self.col) {
                        let remaining = if f.w.inf {
                            0
                        } else {
                            self.cfg.width - self.col
                        };
                        let (w, broken, _) = measure(self.docs, Some(c), Mode::Flat, remaining);
                        if !broken && (f.w.inf || w <= remaining) {
                            f.w.mode = Mode::Flat;
                        }
                    }
                    f.doc = Some(c);
                    self.stack.push(f);
                }
                D::NextGroupNoop(c) => {
                    f.w.enter_noop();
                    f.doc = Some(c);
                    self.stack.push(f);
                }
                D::Infinite(c) => {
                    f.w.inf = true;
                    f.doc = Some(c);
                    self.stack.push(f);
                }
                D::Finite(c) => {
                    f.w.enter_finite();
                    f.doc = Some(c);
                    self.stack.push(f);
                }
                D::Switch { broken, flat } => {
                    f.doc = f.w.branch(broken, flat);
                    self.stack.push(f);
                }
                D::Table { start, len } => self.render_table(f, start, len),
                D::BodyShape { body, trailing } => self.render_body_shape(f, body, trailing),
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
        let (w, broken, _) = measure(self.docs, Some(body), Mode::Flat, avail);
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
        let mut info: Vec<RowInfo> = Vec::new();
        while !rows.is_empty() {
            info.clear();
            info.resize(rows.len(), RowInfo::default());
            let n = self.longest_aligned_prefix(rows, avail, f.w.inf, first, &mut info);
            self.render_segment(f.indent, f.w.inf, &rows[..n], &info, !first);
            first = false;
            rows = &rows[n..];
        }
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
        let mut col_count = vec![0usize; num_cols];
        let mut col_max = vec![0usize; num_cols];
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
    }

    fn longest_aligned_prefix(
        &self,
        rows: &[StoredRow],
        avail: usize,
        inf: bool,
        first: bool,
        info: &mut [RowInfo],
    ) -> usize {
        let docs = self.docs;
        if rows.is_empty() {
            return 0;
        }
        let shares_line = |i: usize| (i > 0 || !first) && !docs.can_break(rows[i].sep);
        let measure_row = |i: usize, info: &mut [RowInfo]| {
            let row = &rows[i];
            let mut cs = std::mem::take(&mut info[i].cells);
            cs.clear();
            if row.raw.is_some() {
                let (w, broken, cb) = measure(docs, row.raw, Mode::Break, 0);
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
                let (w, rb, cb) = measure(docs, d, Mode::Break, 0);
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
        let mut col_max: Vec<usize> = Vec::new();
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
            if !row_fits(i, &col_max, info) {
                return i.max(1);
            }
            if grew && (0..i).any(|j| !row_fits(j, &col_max, info)) {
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
pub(crate) fn measure(docs: &Docs, d: Doc, start: Mode, budget: usize) -> (usize, bool, bool) {
    if d.is_none() {
        return (0, false, false);
    }
    let mut width = 0usize;
    let mut can_break = false;
    let mut stack: Vec<(Doc, Walk)> = Vec::with_capacity(32);
    stack.push((
        d,
        Walk {
            mode: start,
            inf: false,
            noop: false,
        },
    ));
    while let Some((doc, mut w)) = stack.pop() {
        if budget > 0 && width > budget {
            return (usize::MAX, false, can_break);
        }
        let Some(id) = doc else { continue };
        match docs.get(id) {
            D::Str(t) => width += t.width as usize,
            D::Soft(t) => {
                width += t.width as usize;
                if !w.inf {
                    can_break = true;
                }
            }
            D::Hard | D::Bare => return (0, true, true),
            D::Cat(l, r) => {
                stack.push((Some(r), w));
                stack.push((Some(l), w));
            }
            D::Nest(c) => stack.push((Some(c), w)),
            D::Group(c) => {
                if w.group_runs_fit_test() {
                    w.mode = Mode::Flat;
                }
                stack.push((Some(c), w));
            }
            D::NextGroupNoop(c) => {
                w.enter_noop();
                stack.push((Some(c), w));
            }
            D::Infinite(c) => {
                w.inf = true;
                stack.push((Some(c), w));
            }
            D::Finite(c) => {
                w.enter_finite();
                stack.push((Some(c), w));
            }
            D::Switch { broken, flat } => {
                if !w.inf {
                    can_break = true;
                }
                stack.push((w.branch(broken, flat), w));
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
            }
            D::BodyShape { body, .. } => {
                if !w.inf {
                    can_break = true;
                }
                stack.push((Some(body), w));
            }
        }
    }
    (width, false, can_break)
}

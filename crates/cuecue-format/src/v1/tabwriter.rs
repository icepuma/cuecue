//! Go's `text/tabwriter` as the pre-v2 formatter configures it:
//! `NewWriter(buf, 0, tabWidth, 1, ' ', StripEscape|TabIndent|DiscardEmptyColumns)`.

/// Go's `tabwriter.Escape`.
pub(super) const ESCAPE: u8 = 0xFF;

const PADDING: usize = 1;

#[derive(Clone, Copy, Default)]
struct Cell {
    size: usize,
    width: usize,
    htab: bool,
}

struct Writer {
    tab_width: usize,
    out: Vec<u8>,
    buf: Vec<u8>,
    pos: usize,
    cell: Cell,
    in_escape: bool,
    lines: Vec<Vec<Cell>>,
    widths: Vec<usize>,
}

/// Writes `text` through the tab writer and flushes it.
pub(super) fn write(text: &[u8], tab_width: usize) -> String {
    let mut w = Writer {
        tab_width,
        out: Vec::with_capacity(text.len()),
        buf: Vec::new(),
        pos: 0,
        cell: Cell::default(),
        in_escape: false,
        lines: vec![Vec::new()],
        widths: Vec::new(),
    };
    w.write(text);
    w.flush();
    String::from_utf8(w.out).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned())
}

impl Writer {
    fn reset(&mut self) {
        self.buf.clear();
        self.pos = 0;
        self.cell = Cell::default();
        self.in_escape = false;
        self.lines.clear();
        self.lines.push(Vec::new());
        self.widths.clear();
    }

    fn write_padding(&mut self, textw: usize, cellw: usize, use_tabs: bool) {
        if use_tabs {
            if self.tab_width == 0 {
                return;
            }
            let cellw = cellw.div_ceil(self.tab_width) * self.tab_width;
            let n = cellw - textw;
            let tabs = n.div_ceil(self.tab_width);
            self.out.extend(std::iter::repeat_n(b'\t', tabs));
            return;
        }
        self.out.extend(std::iter::repeat_n(b' ', cellw - textw));
    }

    fn write_lines(&mut self, mut pos: usize, line0: usize, line1: usize) -> usize {
        for i in line0..line1 {
            // TabIndent: leading empty cells are tabs.
            let mut use_tabs = true;
            for j in 0..self.lines[i].len() {
                let c = self.lines[i][j];
                if c.size == 0 {
                    if let Some(&w) = self.widths.get(j) {
                        self.write_padding(c.width, w, use_tabs);
                    }
                } else {
                    use_tabs = false;
                    self.out.extend_from_slice(&self.buf[pos..pos + c.size]);
                    pos += c.size;
                    if let Some(&w) = self.widths.get(j) {
                        self.write_padding(c.width, w, false);
                    }
                }
            }
            if i + 1 == self.lines.len() {
                self.out
                    .extend_from_slice(&self.buf[pos..pos + self.cell.size]);
                pos += self.cell.size;
            } else {
                self.out.push(b'\n');
            }
        }
        pos
    }

    fn format(&mut self, mut pos: usize, mut line0: usize, line1: usize) -> usize {
        let column = self.widths.len();
        let mut this = line0;
        while this < line1 {
            if column + 1 >= self.lines[this].len() {
                this += 1;
                continue;
            }
            pos = self.write_lines(pos, line0, this);
            line0 = this;
            let mut width = 0;
            let mut discardable = true;
            while this < line1 && column + 1 < self.lines[this].len() {
                let c = self.lines[this][column];
                width = width.max(c.width + PADDING);
                if c.width > 0 || c.htab {
                    discardable = false;
                }
                this += 1;
            }
            // DiscardEmptyColumns.
            if discardable {
                width = 0;
            }
            self.widths.push(width);
            pos = crate::grow(|| self.format(pos, line0, this));
            self.widths.pop();
            line0 = this;
        }
        self.write_lines(pos, line0, line1)
    }

    fn append(&mut self, text: &[u8]) {
        self.buf.extend_from_slice(text);
        self.cell.size += text.len();
    }

    fn update_width(&mut self) {
        self.cell.width += String::from_utf8_lossy(&self.buf[self.pos..])
            .chars()
            .count();
        self.pos = self.buf.len();
    }

    /// Go's `endEscape` with `StripEscape`: the escaped text counts in full.
    fn end_escape(&mut self) {
        self.update_width();
        self.pos = self.buf.len();
        self.in_escape = false;
    }

    fn terminate_cell(&mut self, htab: bool) -> usize {
        self.cell.htab = htab;
        let line = self.lines.last_mut().map_or(0, |l| {
            l.push(self.cell);
            l.len()
        });
        self.cell = Cell::default();
        line
    }

    fn flush(&mut self) {
        if self.cell.size > 0 {
            if self.in_escape {
                self.end_escape();
            }
            self.terminate_cell(false);
        }
        let n = self.lines.len();
        self.format(0, 0, n);
        self.reset();
    }

    fn write(&mut self, buf: &[u8]) {
        let mut n = 0;
        for (i, &ch) in buf.iter().enumerate() {
            if !self.in_escape {
                match ch {
                    b'\t' | 0x0B | b'\n' | 0x0C => {
                        self.append(&buf[n..i]);
                        self.update_width();
                        n = i + 1;
                        let ncells = self.terminate_cell(ch == b'\t');
                        if ch == b'\n' || ch == 0x0C {
                            self.lines.push(Vec::new());
                            if ch == 0x0C || ncells == 1 {
                                self.flush();
                            }
                        }
                    }
                    ESCAPE => {
                        self.append(&buf[n..i]);
                        self.update_width();
                        // StripEscape.
                        n = i + 1;
                        self.in_escape = true;
                    }
                    _ => {}
                }
            } else if ch == ESCAPE {
                // StripEscape: the closing Escape is dropped too.
                self.append(&buf[n..i]);
                n = i + 1;
                self.end_escape();
            }
        }
        self.append(&buf[n..]);
    }
}

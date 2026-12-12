//! Go's `text/tabwriter`, for text written in a single `Write` followed by `Flush`.
//! `FilterHTML` and `Debug` are not ported: go/printer uses neither.

/// `tabwriter.Escape`.
pub(crate) const ESCAPE: u8 = 0xff;

/// `tabwriter.StripEscape`.
pub(crate) const STRIP_ESCAPE: u32 = 2;
/// `tabwriter.AlignRight`.
pub(crate) const ALIGN_RIGHT: u32 = 4;
/// `tabwriter.DiscardEmptyColumns`.
pub(crate) const DISCARD_EMPTY_COLUMNS: u32 = 8;
/// `tabwriter.TabIndent`.
pub(crate) const TAB_INDENT: u32 = 16;

#[derive(Clone, Copy, Default)]
struct Cell {
    size: usize,
    width: usize,
    htab: bool,
}

/// `tabwriter.Writer`.
pub(crate) struct Writer {
    output: Vec<u8>,
    minwidth: usize,
    tabwidth: usize,
    padding: usize,
    padchar: u8,
    flags: u32,
    buf: Vec<u8>,
    pos: usize,
    cell: Cell,
    end_char: u8,
    lines: Vec<Vec<Cell>>,
    widths: Vec<usize>,
}

/// `utf8.RuneCount`: invalid bytes count as one rune each.
fn rune_count(b: &[u8]) -> usize {
    let mut n = 0;
    let mut i = 0;
    while i < b.len() {
        let (_, w) = super::scanner::decode_rune(&b[i..]);
        i += w.max(1);
        n += 1;
    }
    n
}

impl Writer {
    /// `tabwriter.NewWriter`.
    pub(crate) fn new(
        minwidth: usize,
        tabwidth: usize,
        padding: usize,
        padchar: u8,
        flags: u32,
    ) -> Writer {
        let mut flags = flags;
        if padchar == b'\t' {
            flags &= !ALIGN_RIGHT;
        }
        let mut w = Writer {
            output: Vec::new(),
            minwidth,
            tabwidth,
            padding,
            padchar,
            flags,
            buf: Vec::new(),
            pos: 0,
            cell: Cell::default(),
            end_char: 0,
            lines: Vec::new(),
            widths: Vec::new(),
        };
        w.reset();
        w
    }

    fn add_line(&mut self) {
        self.lines.push(Vec::new());
    }

    fn reset(&mut self) {
        self.buf.clear();
        self.pos = 0;
        self.cell = Cell::default();
        self.end_char = 0;
        self.lines.clear();
        self.widths.clear();
        self.add_line();
    }

    fn write_n(&mut self, src: &[u8], n: usize) {
        let mut n = n;
        while n > src.len() {
            self.output.extend_from_slice(src);
            n -= src.len();
        }
        self.output.extend_from_slice(&src[..n]);
    }

    fn write_padding(&mut self, textw: usize, cellw: usize, use_tabs: bool) {
        if self.padchar == b'\t' || use_tabs {
            if self.tabwidth == 0 {
                return;
            }
            let cellw = cellw.div_ceil(self.tabwidth) * self.tabwidth;
            let n = cellw - textw;
            self.write_n(b"\t\t\t\t\t\t\t\t", n.div_ceil(self.tabwidth));
            return;
        }
        let pad = [self.padchar; 8];
        self.write_n(&pad, cellw - textw);
    }

    fn write_lines(&mut self, pos0: usize, line0: usize, line1: usize) -> usize {
        let mut pos = pos0;
        for i in line0..line1 {
            let line = self.lines[i].clone();
            let mut use_tabs = self.flags & TAB_INDENT != 0;
            for (j, c) in line.iter().enumerate() {
                if c.size == 0 {
                    if j < self.widths.len() {
                        self.write_padding(c.width, self.widths[j], use_tabs);
                    }
                } else {
                    use_tabs = false;
                    if self.flags & ALIGN_RIGHT == 0 {
                        let text = self.buf[pos..pos + c.size].to_vec();
                        self.output.extend_from_slice(&text);
                        pos += c.size;
                        if j < self.widths.len() {
                            self.write_padding(c.width, self.widths[j], false);
                        }
                    } else {
                        if j < self.widths.len() {
                            self.write_padding(c.width, self.widths[j], false);
                        }
                        let text = self.buf[pos..pos + c.size].to_vec();
                        self.output.extend_from_slice(&text);
                        pos += c.size;
                    }
                }
            }
            if i + 1 == self.lines.len() {
                let text = self.buf[pos..pos + self.cell.size].to_vec();
                self.output.extend_from_slice(&text);
                pos += self.cell.size;
            } else {
                self.output.push(b'\n');
            }
        }
        pos
    }

    fn format(&mut self, pos0: usize, line0: usize, line1: usize) -> usize {
        let mut pos = pos0;
        let mut line0 = line0;
        let column = self.widths.len();
        let mut this = line0;
        while this < line1 {
            if column + 1 >= self.lines[this].len() {
                this += 1;
                continue;
            }
            pos = self.write_lines(pos, line0, this);
            line0 = this;
            let mut width = self.minwidth;
            let mut discardable = true;
            while this < line1 {
                let line = &self.lines[this];
                if column + 1 >= line.len() {
                    break;
                }
                let c = line[column];
                let w = c.width + self.padding;
                if w > width {
                    width = w;
                }
                if c.width > 0 || c.htab {
                    discardable = false;
                }
                this += 1;
            }
            if discardable && self.flags & DISCARD_EMPTY_COLUMNS != 0 {
                width = 0;
            }
            self.widths.push(width);
            pos = self.format(pos, line0, this);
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
        self.cell.width += rune_count(&self.buf[self.pos..]);
        self.pos = self.buf.len();
    }

    fn end_escape(&mut self) {
        if self.end_char == ESCAPE {
            self.update_width();
            if self.flags & STRIP_ESCAPE == 0 {
                self.cell.width -= 2;
            }
        }
        self.pos = self.buf.len();
        self.end_char = 0;
    }

    fn terminate_cell(&mut self, htab: bool) -> usize {
        self.cell.htab = htab;
        let cell = std::mem::take(&mut self.cell);
        let line = self.lines.last_mut().expect("a line");
        line.push(cell);
        line.len()
    }

    fn flush_no_defers(&mut self) {
        if self.cell.size > 0 {
            if self.end_char != 0 {
                self.end_escape();
            }
            self.terminate_cell(false);
        }
        let n = self.lines.len();
        self.format(0, 0, n);
        self.reset();
    }

    /// `Writer.Write`.
    pub(crate) fn write(&mut self, buf: &[u8]) {
        let mut n = 0;
        for (i, &ch) in buf.iter().enumerate() {
            if self.end_char == 0 {
                match ch {
                    b'\t' | 0x0b | b'\n' | 0x0c => {
                        self.append(&buf[n..i]);
                        self.update_width();
                        n = i + 1;
                        let ncells = self.terminate_cell(ch == b'\t');
                        if ch == b'\n' || ch == 0x0c {
                            self.add_line();
                            if ch == 0x0c || ncells == 1 {
                                self.flush_no_defers();
                            }
                        }
                    }
                    ESCAPE => {
                        self.append(&buf[n..i]);
                        self.update_width();
                        n = i;
                        if self.flags & STRIP_ESCAPE != 0 {
                            n += 1;
                        }
                        self.end_char = ESCAPE;
                    }
                    _ => {}
                }
            } else if ch == self.end_char {
                let mut j = i + 1;
                if ch == ESCAPE && self.flags & STRIP_ESCAPE != 0 {
                    j = i;
                }
                self.append(&buf[n..j]);
                n = i + 1;
                self.end_escape();
            }
        }
        self.append(&buf[n..]);
    }

    /// `Writer.Flush`, returning everything written.
    pub(crate) fn flush(mut self) -> Vec<u8> {
        self.flush_no_defers();
        self.output
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn aligns_like_go() {
        let mut w = super::Writer::new(
            0,
            8,
            1,
            b' ',
            super::DISCARD_EMPTY_COLUMNS | super::TAB_INDENT,
        );
        w.write(b"\ta\x0bint\n\tlong\x0bstring\n\n");
        assert_eq!(
            String::from_utf8(w.flush()).expect("utf8"),
            "\ta    int\n\tlong string\n\n"
        );
    }
}

//! CUE package `text/tabwriter`: Go's `tabwriter.NewWriter(w, 0, 4, 1, ' ', 0)`.

/// `tabwriter.Write(data)` for a string or bytes value.
pub fn write(text: &[u8]) -> String {
    let mut w = Writer::default();
    w.write(text);
    w.flush();
    String::from_utf8_lossy(&w.out).into_owned()
}

/// `tabwriter.Write(data)` for a list: each element is followed by a newline.
pub fn write_lines<T: AsRef<[u8]>>(lines: &[T]) -> String {
    let mut w = Writer::default();
    for l in lines {
        w.write(l.as_ref());
        w.write(b"\n");
    }
    w.flush();
    String::from_utf8_lossy(&w.out).into_owned()
}

const PADDING: usize = 1;
const ESCAPE: u8 = 0xFF;

#[derive(Debug, Clone, Copy, Default)]
struct Cell {
    size: usize,
    width: usize,
    htab: bool,
}

#[derive(Debug)]
struct Writer {
    out: Vec<u8>,
    buf: Vec<u8>,
    pos: usize,
    cell: Cell,
    in_escape: bool,
    lines: Vec<Vec<Cell>>,
    widths: Vec<usize>,
}

impl Default for Writer {
    fn default() -> Self {
        Writer {
            out: Vec::new(),
            buf: Vec::new(),
            pos: 0,
            cell: Cell::default(),
            in_escape: false,
            lines: vec![Vec::new()],
            widths: Vec::new(),
        }
    }
}

fn rune_count(b: &[u8]) -> usize {
    let mut n = 0;
    let mut i = 0;
    while i < b.len() {
        i += crate::template::decode_rune(&b[i..]).1;
        n += 1;
    }
    n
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

    fn write_lines(&mut self, mut pos: usize, line0: usize, line1: usize) -> usize {
        for i in line0..line1 {
            for (j, c) in self.lines[i].iter().enumerate() {
                if c.size > 0 {
                    self.out.extend_from_slice(&self.buf[pos..pos + c.size]);
                    pos += c.size;
                }
                if let Some(&w) = self.widths.get(j) {
                    self.out.resize(self.out.len() + (w - c.width), b' ');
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
            while this < line1 && column + 1 < self.lines[this].len() {
                width = width.max(self.lines[this][column].width + PADDING);
                this += 1;
            }
            self.widths.push(width);
            pos = crate::template::stack::grow(|| self.format(pos, line0, this));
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
        self.update_width();
        self.cell.width -= 2;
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
                                self.flush_lines();
                            }
                        }
                    }
                    ESCAPE => {
                        self.append(&buf[n..i]);
                        self.update_width();
                        n = i;
                        self.in_escape = true;
                    }
                    _ => {}
                }
            } else if ch == ESCAPE {
                self.append(&buf[n..=i]);
                n = i + 1;
                self.end_escape();
            }
        }
        self.append(&buf[n..]);
    }

    /// `flushNoDefers` from inside `Write`.
    fn flush_lines(&mut self) {
        self.flush();
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn upstream_gen() {
        let want = "a   b  c\naaa bb vv";
        assert_eq!(super::write(b"a\tb\tc\naaa\tbb\tvv"), want);
        assert_eq!(
            super::write_lines(&["a\tb\tc", "aaa\tbb\tvv"]),
            format!("{want}\n")
        );
    }
}

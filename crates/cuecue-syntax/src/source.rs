//! Source positions: file ids, byte spans, line/column lookup and relative positions.

/// Identifies a source file. Chosen by the caller; carried by diagnostics.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FileId(pub u32);

/// A byte range `start..end` in a source file.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Span {
    pub start: u32,
    pub end: u32,
}

impl Span {
    pub const fn new(start: u32, end: u32) -> Self {
        Self { start, end }
    }

    /// The text this span covers. Returns `""` if the span is out of bounds.
    pub fn text(self, src: &str) -> &str {
        src.get(self.start as usize..self.end as usize)
            .unwrap_or("")
    }

    /// The smallest span covering both.
    #[must_use]
    pub fn to(self, other: Span) -> Span {
        Span::new(self.start.min(other.start), self.end.max(other.end))
    }

    pub const fn is_empty(self) -> bool {
        self.start >= self.end
    }
}

/// 1-based line and column (column counted in bytes, like `cue`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LineCol {
    pub line: u32,
    pub col: u32,
}

/// Maps byte offsets to line/column positions.
#[derive(Clone, Debug)]
pub struct SourceMap {
    line_starts: Vec<u32>,
}

impl SourceMap {
    pub fn new(src: &str) -> Self {
        Self::from_bytes(src.as_bytes())
    }

    /// Map byte offsets to positions even when the file contains invalid UTF-8.
    pub fn from_bytes(src: &[u8]) -> Self {
        let mut line_starts = vec![0];
        // Go's token.File does not add a line starting at EOF.
        line_starts.extend(
            src.strip_suffix(b"\n")
                .unwrap_or(src)
                .iter()
                .copied()
                .enumerate()
                .filter(|&(_, b)| b == b'\n')
                .map(|(i, _)| u32::try_from(i + 1).unwrap_or(u32::MAX)),
        );
        Self { line_starts }
    }

    pub fn line_col(&self, offset: u32) -> LineCol {
        let line = self.line_starts.partition_point(|&s| s <= offset) - 1;
        LineCol {
            line: u32::try_from(line + 1).unwrap_or(u32::MAX),
            col: offset - self.line_starts[line] + 1,
        }
    }
}

/// Whitespace before a token, like Go's `token.RelPos`: what a formatter needs to preserve
/// blank lines and line breaks without a lossless syntax tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RelPos {
    /// Directly after the previous token.
    NoSpace,
    /// After spaces or tabs on the same line.
    Blank,
    /// On the next line.
    Newline,
    /// After at least one empty line.
    NewSection,
}

impl RelPos {
    /// The relative position of the token starting at `offset`: the whitespace between it and
    /// the end of the previous token or comment.
    pub fn of(src: &str, offset: u32) -> RelPos {
        let before = src.as_bytes().get(..offset as usize).unwrap_or_default();
        let mut lines = 0;
        let mut spaces = false;
        for &b in before.iter().rev() {
            match b {
                b'\n' => lines += 1,
                b' ' | b'\t' => spaces = true,
                b'\r' => {}
                _ => break,
            }
        }
        match lines {
            0 if spaces => RelPos::Blank,
            0 => RelPos::NoSpace,
            1 => RelPos::Newline,
            _ => RelPos::NewSection,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rel_pos() {
        let src = "a b\nc\n\n  d//x\ne";
        assert_eq!(RelPos::of(src, 0), RelPos::NoSpace);
        assert_eq!(RelPos::of(src, 2), RelPos::Blank);
        assert_eq!(RelPos::of(src, 4), RelPos::Newline);
        assert_eq!(RelPos::of(src, 9), RelPos::NewSection);
        assert_eq!(RelPos::of(src, 10), RelPos::NoSpace);
        assert_eq!(RelPos::of(src, 14), RelPos::Newline);
    }

    #[test]
    fn source_map() {
        assert_eq!(
            SourceMap::new("a\n").line_col(2),
            LineCol { line: 1, col: 3 }
        );
        assert_eq!(
            SourceMap::new("a\n\n").line_col(3),
            LineCol { line: 2, col: 2 }
        );
        let m = SourceMap::new("ab\ncd\n\ne");
        assert_eq!(m.line_col(0), LineCol { line: 1, col: 1 });
        assert_eq!(m.line_col(2), LineCol { line: 1, col: 3 });
        assert_eq!(m.line_col(3), LineCol { line: 2, col: 1 });
        assert_eq!(m.line_col(7), LineCol { line: 4, col: 1 });
        assert_eq!(m.line_col(8), LineCol { line: 4, col: 2 });
    }
}

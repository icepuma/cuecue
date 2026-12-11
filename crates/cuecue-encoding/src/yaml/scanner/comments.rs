//! go-yaml's comment collection (`yaml_parser_scan_comments` and friends in `scannerc.go`).
//!
//! Each comment is a head (of what follows), line (after a token on its line) or foot (of what
//! precedes) comment, tied to the token after which the parser picks it up. The text keeps the
//! `#` of every line, lines joined by `\n`.

use super::{Mark, Scanner, Tok};

#[derive(Clone, Debug, Default)]
pub(crate) struct Comment {
    /// Where scanning for this comment started.
    pub(crate) scan_mark: Mark,
    /// The parser takes the comment once it peeks a token at or after this mark.
    pub(crate) token_mark: Mark,
    /// The first `#`.
    pub(crate) start_mark: Mark,
    pub(crate) end_mark: Mark,
    pub(crate) head: String,
    pub(crate) line: String,
    pub(crate) foot: String,
}

fn mark(index: usize, line: usize, column: usize) -> Mark {
    Mark {
        byte: 0,
        index,
        line,
        column,
    }
}

impl Scanner<'_> {
    /// `yaml_parser_scan_line_comment`: a comment after a token on the same line.
    pub(super) fn scan_line_comment(&mut self, token_mark: Mark) {
        if self.newlines > 0 {
            return;
        }
        let mut peek = 0;
        while peek < 512 && self.is_blank(peek) {
            peek += 1;
        }
        if peek >= 512 || self.at(peek) != b'#' {
            return;
        }
        for _ in 0..peek {
            self.skip();
        }
        let start_mark = self.mark;
        let mut text = String::new();
        while !self.is_breakz(0) {
            self.read(&mut text);
        }
        self.comments.push(Comment {
            token_mark,
            start_mark,
            line: text,
            ..Comment::default()
        });
    }

    /// The part of `yaml_parser_scan_to_next_token` that turns a line comment after a lone
    /// `-` into a head comment of what follows:
    ///
    /// ```yaml
    /// - # The comment
    ///   - Some data
    /// ```
    pub(super) fn seq_entry_comment_to_head(&mut self) {
        let n = self.tokens.len();
        if n < 2 || self.is_break(0) {
            return;
        }
        if self.tokens[n - 2].tok != Tok::BlockSequenceStart
            || self.tokens[n - 1].tok != Tok::BlockEntry
        {
            return;
        }
        let m = self.mark;
        let Some(c) = self.comments.last_mut() else {
            return;
        };
        if c.line.is_empty() {
            return;
        }
        c.head = std::mem::take(&mut c.line);
        if c.start_mark.line + 1 == m.line {
            c.token_mark = m;
        }
    }

    /// `yaml_parser_scan_comments`: whole-line comments, split into a foot of the prior
    /// token and a head of the following one.
    #[allow(clippy::too_many_lines, clippy::cast_possible_wrap)] // a direct port
    pub(super) fn scan_comments(&mut self, scan_mark: Mark) {
        let n = self.tokens.len();
        let Some(mut token) = self.tokens.last().map(|t| (t.tok == Tok::Value, t.start)) else {
            return;
        };
        if n > 1 && self.tokens[n - 1].tok == Tok::FlowEntry {
            let t = &self.tokens[n - 2];
            token = (t.tok == Tok::Value, t.start);
        }
        let (token_is_value, mut token_mark) = token;
        let mut scan_mark = scan_mark;
        let mut start_mark = Mark::default();
        let mut next_indent = self.indent.max(0);
        let mut recent_empty = false;
        let mut first_empty = self.newlines <= 1;
        let mut line = self.mark.line;
        let mut column = self.mark.column;
        let mut text = String::new();

        // The line on which a comment must start to still be a foot of the prior content.
        let mut foot_line: isize = -1;
        if scan_mark.line > 0 {
            foot_line = self.mark.line as isize - self.newlines as isize + 1;
            if self.newlines == 0 && self.mark.column > 1 {
                foot_line += 1;
            }
        }

        let mut peek = 0;
        while peek < 512 {
            column += 1;
            if self.is_blank(peek) {
                peek += 1;
                continue;
            }
            let c = self.at(peek);
            let close_flow = self.flow_level > 0 && (c == b']' || c == b'}');
            if close_flow || self.is_breakz(peek) {
                if close_flow || !recent_empty {
                    let dedented = (start_mark.column as isize - 1) < next_indent;
                    if close_flow
                        || first_empty
                            && ((start_mark.line as isize == foot_line && !token_is_value)
                                || dedented)
                    {
                        // The first part of the comment is a foot of the prior token.
                        if !text.is_empty() {
                            if dedented {
                                token_mark = start_mark;
                            }
                            let end = mark(self.mark.index + peek, line, column);
                            self.comments.push(Comment {
                                scan_mark,
                                token_mark,
                                start_mark,
                                end_mark: end,
                                foot: std::mem::take(&mut text),
                                ..Comment::default()
                            });
                            scan_mark = end;
                            token_mark = end;
                        }
                    } else if !text.is_empty() && c != 0 {
                        text.push('\n');
                    }
                }
                if !self.is_break(peek) {
                    break;
                }
                first_empty = false;
                recent_empty = true;
                column = 0;
                line += 1;
                peek += 1;
                continue;
            }

            if !text.is_empty()
                && (close_flow
                    || (column as isize - 1) < next_indent && column != start_mark.column)
            {
                // A comment at another indentation is a foot of the preceding data.
                let end = mark(self.mark.index + peek, line, column);
                self.comments.push(Comment {
                    scan_mark,
                    token_mark,
                    start_mark,
                    end_mark: end,
                    foot: std::mem::take(&mut text),
                    ..Comment::default()
                });
                scan_mark = end;
                token_mark = end;
            }

            if c != b'#' {
                break;
            }
            if text.is_empty() {
                start_mark = mark(self.mark.index + peek, line, column);
            } else {
                text.push('\n');
            }
            recent_empty = false;

            // Consume up to the end of the comment line.
            let seen = self.mark.index + peek;
            loop {
                if self.is_breakz(0) {
                    if self.mark.index >= seen {
                        break;
                    }
                    self.skip_line();
                } else if self.mark.index >= seen {
                    self.read(&mut text);
                } else {
                    self.skip();
                }
            }

            // go-yaml resets `peek` to 0 and its loop then increments it.
            peek = 1;
            column = 0;
            line = self.mark.line;
            next_indent = self.indent.max(0);
        }

        if !text.is_empty() {
            self.comments.push(Comment {
                scan_mark,
                token_mark: start_mark,
                start_mark,
                end_mark: mark((self.mark.index + peek).wrapping_sub(1), line, column),
                head: text,
                ..Comment::default()
            });
        }
    }
}

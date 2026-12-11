//! go-yaml's hand-over of scanned comments to events (`yaml_parser_unfold_comments`,
//! `yaml_parser_set_event_comments` and `yaml_parser_split_stem_comment` in `parserc.go`).

use super::super::scanner::{Comment, Tok};
use super::{Parser, R};

/// go-yaml's `head_comment`, `line_comment` and `foot_comment` of an event.
#[derive(Clone, Debug, Default)]
pub(crate) struct EventComments {
    pub(crate) head: String,
    pub(crate) line: String,
    pub(crate) foot: String,
}

fn join(dst: &mut String, s: &str) {
    if s.is_empty() {
        return;
    }
    if !dst.is_empty() {
        dst.push('\n');
    }
    dst.push_str(s);
}

impl Parser<'_> {
    /// `yaml_parser_unfold_comments`: takes the comments that precede the next token.
    pub(super) fn unfold(&mut self) {
        let Ok(t) = self.s.peek() else {
            return;
        };
        let (at, block_end) = (t.start.index, t.tok == Tok::BlockEnd);
        while let Some(c) = self.s.comments.get_mut(self.s.comments_head) {
            if at < c.token_mark.index {
                break;
            }
            if !c.head.is_empty() {
                if block_end {
                    // No heads on ends: keep it for a follow-up token.
                    break;
                }
                join(&mut self.head_comment, &c.head);
            }
            join(&mut self.foot_comment, &c.foot);
            join(&mut self.line_comment, &c.line);
            *c = Comment::default();
            self.s.comments_head += 1;
        }
    }

    /// `yaml_parser_set_event_comments`.
    pub(super) fn set_event_comments(&mut self) {
        self.comments = EventComments {
            head: std::mem::take(&mut self.head_comment),
            line: std::mem::take(&mut self.line_comment),
            foot: std::mem::take(&mut self.foot_comment),
        };
        self.stem_comment = None;
    }

    /// `yaml_parser_split_stem_comment`: a head comment before a collection under a sequence
    /// entry belongs to the collection.
    pub(super) fn split_stem_comment(&mut self, stem_len: usize) -> R<()> {
        if stem_len == 0 {
            return Ok(());
        }
        if !matches!(
            self.peek()?.tok,
            Tok::BlockSequenceStart | Tok::BlockMappingStart
        ) {
            return Ok(());
        }
        let rest = self.head_comment.split_off(stem_len);
        self.stem_comment = Some(std::mem::take(&mut self.head_comment));
        rest.get(1..)
            .unwrap_or_default()
            .clone_into(&mut self.head_comment);
        Ok(())
    }
}

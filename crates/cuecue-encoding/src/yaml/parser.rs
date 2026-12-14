//! A port of the libyaml parser state machine from `go.yaml.in/yaml/v3` (`parserc.go`).

use std::borrow::Cow;

use super::scanner::{ErrorKind, Mark, ScalarStyle, Scanner, Tok, Token, YamlError};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Ev<'a> {
    StreamStart,
    StreamEnd,
    DocumentStart,
    DocumentEnd,
    Alias(Cow<'a, str>),
    Scalar {
        anchor: Option<Cow<'a, str>>,
        tag: Option<String>,
        value: Cow<'a, str>,
        style: ScalarStyle,
    },
    SequenceStart {
        anchor: Option<Cow<'a, str>>,
        tag: Option<String>,
        flow: bool,
    },
    SequenceEnd,
    MappingStart {
        anchor: Option<Cow<'a, str>>,
        tag: Option<String>,
        flow: bool,
    },
    MappingEnd,
}

#[derive(Clone, Debug)]
pub(crate) struct Event<'a> {
    pub(crate) ev: Ev<'a>,
    pub(crate) start: Mark,
    pub(crate) end: Mark,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    StreamStart,
    ImplicitDocumentStart,
    DocumentStart,
    DocumentContent,
    DocumentEnd,
    BlockNode,
    BlockSequenceFirstEntry,
    BlockSequenceEntry,
    IndentlessSequenceEntry,
    BlockMappingFirstKey,
    BlockMappingKey,
    BlockMappingValue,
    FlowSequenceFirstEntry,
    FlowSequenceEntry,
    FlowSequenceEntryMappingKey,
    FlowSequenceEntryMappingValue,
    FlowSequenceEntryMappingEnd,
    FlowMappingFirstKey,
    FlowMappingKey,
    FlowMappingValue,
    FlowMappingEmptyValue,
    End,
}

mod comments;

pub(crate) use comments::EventComments;

type R<T> = Result<T, YamlError>;

pub(crate) struct Parser<'a> {
    s: Scanner<'a>,
    state: State,
    states: Vec<State>,
    marks: Vec<Mark>,
    tag_directives: Vec<(String, String)>,
    pub(crate) stream_end_produced: bool,
    error: Option<YamlError>,
    /// Comments unfolded from the scanner, not yet given to an event.
    head_comment: String,
    line_comment: String,
    foot_comment: String,
    stem_comment: Option<String>,
    /// The comments of the event last returned by [`Parser::next`].
    pub(crate) comments: EventComments,
}

impl<'a> Parser<'a> {
    pub(crate) fn new(src: &'a str) -> Self {
        Self {
            s: Scanner::new(src),
            state: State::StreamStart,
            states: Vec::new(),
            marks: Vec::new(),
            tag_directives: Vec::new(),
            stream_end_produced: false,
            error: None,
            head_comment: String::new(),
            line_comment: String::new(),
            foot_comment: String::new(),
            stem_comment: None,
            comments: EventComments::default(),
        }
    }

    pub(super) fn goccy(&self) -> bool {
        self.s.goccy()
    }

    /// Peeks and moves out the next token (see [`Scanner::take_peeked`]).
    fn take(&mut self) -> R<Token<'a>> {
        self.peek()?;
        self.s.take_peeked()
    }

    fn err<T>(&mut self, context: Option<Mark>, problem: &str, mark: Mark) -> R<T> {
        let e = YamlError {
            kind: if self.s.goccy() {
                ErrorKind::Goccy
            } else {
                ErrorKind::Parser
            },
            context_mark: context,
            problem: problem.into(),
            problem_mark: mark,
        };
        self.error = Some(e.clone());
        Err(e)
    }

    fn peek(&mut self) -> R<&Token<'a>> {
        self.s.peek()?;
        self.unfold();
        self.s.peek()
    }

    fn pop_state(&mut self) {
        self.state = self.states.pop().unwrap_or(State::End);
    }

    /// The next event. After `StreamEnd` it keeps returning `StreamEnd`.
    pub(crate) fn next(&mut self) -> R<Event<'a>> {
        if let Some(e) = &self.error {
            return Err(e.clone());
        }
        self.comments = EventComments::default();
        if self.stream_end_produced || self.state == State::End {
            let m = Mark::default();
            return Ok(Event {
                ev: Ev::StreamEnd,
                start: m,
                end: m,
            });
        }
        let r = self.state_machine();
        if let Err(e) = &r {
            self.error = Some(e.clone());
        }
        if let Ok(Event {
            ev: Ev::StreamEnd, ..
        }) = &r
        {
            self.stream_end_produced = true;
        }
        r
    }

    fn state_machine(&mut self) -> R<Event<'a>> {
        match self.state {
            State::StreamStart => self.stream_start(),
            State::ImplicitDocumentStart => self.document_start(true),
            State::DocumentStart => self.document_start(false),
            State::DocumentContent => self.document_content(),
            State::DocumentEnd => self.document_end(),
            State::BlockNode => self.node(true, false),
            State::BlockSequenceFirstEntry => self.block_sequence_entry(true),
            State::BlockSequenceEntry => self.block_sequence_entry(false),
            State::IndentlessSequenceEntry => self.indentless_sequence_entry(),
            State::BlockMappingFirstKey => self.block_mapping_key(true),
            State::BlockMappingKey => self.block_mapping_key(false),
            State::BlockMappingValue => self.block_mapping_value(),
            State::FlowSequenceFirstEntry => self.flow_sequence_entry(true),
            State::FlowSequenceEntry => self.flow_sequence_entry(false),
            State::FlowSequenceEntryMappingKey => self.flow_sequence_entry_mapping_key(),
            State::FlowSequenceEntryMappingValue => self.flow_sequence_entry_mapping_value(),
            State::FlowSequenceEntryMappingEnd => self.flow_sequence_entry_mapping_end(),
            State::FlowMappingFirstKey => self.flow_mapping_key(true),
            State::FlowMappingKey => self.flow_mapping_key(false),
            State::FlowMappingValue => self.flow_mapping_value(false),
            State::FlowMappingEmptyValue => self.flow_mapping_value(true),
            State::End => {
                let m = Mark::default();
                Ok(Event {
                    ev: Ev::StreamEnd,
                    start: m,
                    end: m,
                })
            }
        }
    }

    fn stream_start(&mut self) -> R<Event<'a>> {
        let t = self.peek()?.clone();
        if t.tok != Tok::StreamStart {
            return self.err(None, "did not find expected <stream-start>", t.start);
        }
        self.state = State::ImplicitDocumentStart;
        self.s.skip_token();
        Ok(Event {
            ev: Ev::StreamStart,
            start: t.start,
            end: t.end,
        })
    }

    fn document_start(&mut self, implicit: bool) -> R<Event<'a>> {
        let mut t = self.peek()?.clone();
        if !implicit {
            while t.tok == Tok::DocumentEnd {
                self.s.skip_token();
                t = self.peek()?.clone();
            }
        }
        let is_directive = |t: &Tok<'_>| {
            matches!(
                t,
                Tok::ReservedDirective | Tok::VersionDirective(..) | Tok::TagDirective(..)
            )
        };
        if implicit
            && !is_directive(&t.tok)
            && t.tok != Tok::DocumentStart
            && t.tok != Tok::StreamEnd
        {
            self.process_directives()?;
            self.states.push(State::DocumentEnd);
            self.state = State::BlockNode;
            // The head comment up to its last empty line is the document's.
            let h = &self.head_comment;
            let split = h
                .char_indices()
                .rev()
                .take_while(|&(i, _)| i > 0)
                .find_map(|(i, c)| {
                    if c != '\n' {
                        None
                    } else if i == h.len() - 1 {
                        Some((i, i + 1))
                    } else if h.as_bytes()[i - 1] == b'\n' {
                        Some((i - 1, i + 1))
                    } else {
                        None
                    }
                });
            if let Some((end, rest)) = split {
                self.comments.head = h[..end].to_owned();
                self.head_comment = h[rest..].to_owned();
            }
            Ok(Event {
                ev: Ev::DocumentStart,
                start: t.start,
                end: t.end,
            })
        } else if t.tok != Tok::StreamEnd {
            let start = t.start;
            let directive = is_directive(&t.tok);
            self.process_directives()?;
            let t = self.peek()?.clone();
            if t.tok != Tok::DocumentStart {
                if self.goccy() {
                    if directive {
                        return self.err(
                            None,
                            "unexpected directive value. document not started",
                            start,
                        );
                    }
                    return self.err(None, "value is not allowed in this context", t.start);
                }
                return self.err(None, "did not find expected <document start>", t.start);
            }
            self.states.push(State::DocumentEnd);
            self.state = State::DocumentContent;
            self.marks.push(t.start);
            self.s.skip_token();
            Ok(Event {
                ev: Ev::DocumentStart,
                start,
                end: t.end,
            })
        } else {
            self.state = State::End;
            self.s.skip_token();
            Ok(Event {
                ev: Ev::StreamEnd,
                start: t.start,
                end: t.end,
            })
        }
    }

    fn document_content(&mut self) -> R<Event<'a>> {
        let t = self.peek()?.clone();
        let separator = self.marks.pop().expect("explicit document separator");
        if matches!(
            t.tok,
            Tok::ReservedDirective
                | Tok::VersionDirective(..)
                | Tok::TagDirective(..)
                | Tok::DocumentStart
                | Tok::DocumentEnd
                | Tok::StreamEnd
        ) {
            self.pop_state();
            // goccy locates an empty document at its opening separator.
            return Ok(empty_scalar(if self.goccy() { separator } else { t.start }));
        }
        self.node(true, false)
    }

    fn document_end(&mut self) -> R<Event<'a>> {
        let t = self.peek()?.clone();
        let mut end = t.start;
        if t.tok == Tok::DocumentEnd {
            end = t.end;
            self.s.skip_token();
        }
        self.tag_directives.clear();
        self.state = if self.goccy() && t.tok == Tok::DocumentEnd {
            State::ImplicitDocumentStart
        } else {
            State::DocumentStart
        };
        self.set_event_comments();
        if self.comments.foot.is_empty() {
            self.comments.foot = std::mem::take(&mut self.comments.head);
        }
        Ok(Event {
            ev: Ev::DocumentEnd,
            start: t.start,
            end,
        })
    }

    #[allow(clippy::too_many_lines)] // a direct port
    fn node(&mut self, block: bool, indentless_sequence: bool) -> R<Event<'a>> {
        let mut t = self.take()?;
        if let Tok::Alias(name) = t.tok {
            self.set_event_comments();
            self.pop_state();
            self.s.skip_token();
            return Ok(Event {
                ev: Ev::Alias(name),
                start: t.start,
                end: t.end,
            });
        }
        let mut start = t.start;
        let mut end = t.start;
        let mut tag_tok: Option<(String, String)> = None;
        let mut tag_mark = Mark::default();
        let mut anchor = None;
        if let Tok::Anchor(a) = t.tok {
            anchor = Some(a);
            start = t.start;
            end = t.end;
            self.s.skip_token();
            t = self.take()?;
            if let Tok::Tag(h, s) = t.tok {
                tag_tok = Some((h, s));
                tag_mark = t.start;
                end = t.end;
                self.s.skip_token();
                t = self.take()?;
            }
        } else if let Tok::Tag(h, s) = t.tok {
            tag_tok = Some((h, s));
            start = t.start;
            tag_mark = t.start;
            end = t.end;
            self.s.skip_token();
            t = self.take()?;
            if let Tok::Anchor(a) = t.tok {
                anchor = Some(a);
                end = t.end;
                self.s.skip_token();
                t = self.take()?;
            }
        }
        let mut tag = None;
        if let Some((handle, suffix)) = tag_tok {
            if handle.is_empty() {
                tag = Some(suffix);
            } else {
                let found = self
                    .tag_directives
                    .iter()
                    .find(|(h, _)| *h == handle)
                    .map(|(_, p)| format!("{p}{suffix}"));
                match found {
                    Some(f) if !f.is_empty() => tag = Some(f),
                    _ => {
                        return self.err(Some(start), "found undefined tag handle", tag_mark);
                    }
                }
            }
        }
        if self.goccy()
            && matches!(t.tok, Tok::Alias(_))
            && let Some(tag) = &tag
        {
            let tag = super::resolve::short_tag(tag);
            return self.err(
                None,
                &format!("cannot unmarshal tag {tag:?} on alias node"),
                tag_mark,
            );
        }
        if indentless_sequence && t.tok == Tok::BlockEntry {
            self.state = State::IndentlessSequenceEntry;
            self.s.restore_peeked(t.clone());
            return Ok(Event {
                ev: Ev::SequenceStart {
                    anchor,
                    tag,
                    flow: false,
                },
                start,
                end: t.end,
            });
        }
        match t.tok {
            Tok::Scalar(value, style) => {
                self.set_event_comments();
                self.pop_state();
                self.s.skip_token();
                Ok(Event {
                    ev: Ev::Scalar {
                        anchor,
                        tag,
                        value,
                        style,
                    },
                    start,
                    end: t.end,
                })
            }
            Tok::FlowSequenceStart => {
                self.set_event_comments();
                self.state = State::FlowSequenceFirstEntry;
                self.s.restore_peeked(Token {
                    tok: Tok::FlowSequenceStart,
                    start: t.start,
                    end: t.end,
                });
                Ok(Event {
                    ev: Ev::SequenceStart {
                        anchor,
                        tag,
                        flow: true,
                    },
                    start,
                    end: t.end,
                })
            }
            Tok::FlowMappingStart => {
                self.set_event_comments();
                self.state = State::FlowMappingFirstKey;
                self.s.restore_peeked(Token {
                    tok: Tok::FlowMappingStart,
                    start: t.start,
                    end: t.end,
                });
                Ok(Event {
                    ev: Ev::MappingStart {
                        anchor,
                        tag,
                        flow: true,
                    },
                    start,
                    end: t.end,
                })
            }
            Tok::BlockSequenceStart if block => {
                if let Some(stem) = self.stem_comment.take() {
                    self.comments.head = stem;
                }
                self.state = State::BlockSequenceFirstEntry;
                self.s.restore_peeked(Token {
                    tok: Tok::BlockSequenceStart,
                    start: t.start,
                    end: t.end,
                });
                Ok(Event {
                    ev: Ev::SequenceStart {
                        anchor,
                        tag,
                        flow: false,
                    },
                    start,
                    end: t.end,
                })
            }
            Tok::BlockMappingStart if block => {
                if let Some(stem) = self.stem_comment.take() {
                    self.comments.head = stem;
                }
                self.state = State::BlockMappingFirstKey;
                self.s.restore_peeked(Token {
                    tok: Tok::BlockMappingStart,
                    start: t.start,
                    end: t.end,
                });
                Ok(Event {
                    ev: Ev::MappingStart {
                        anchor,
                        tag,
                        flow: false,
                    },
                    start,
                    end: t.end,
                })
            }
            tok => {
                let tstart = t.start;
                self.s.restore_peeked(Token {
                    tok,
                    start: t.start,
                    end: t.end,
                });
                if anchor.is_some() || tag.is_some() {
                    self.pop_state();
                    return Ok(Event {
                        ev: Ev::Scalar {
                            anchor,
                            tag,
                            value: Cow::Borrowed(""),
                            style: ScalarStyle::Plain,
                        },
                        start,
                        end,
                    });
                }
                let ctx = if block {
                    "while parsing a block node"
                } else {
                    "while parsing a flow node"
                };
                let _ = ctx;
                self.err(Some(start), "did not find expected node content", tstart)
            }
        }
    }

    fn block_sequence_entry(&mut self, first: bool) -> R<Event<'a>> {
        if first {
            let m = self.peek()?.start;
            self.marks.push(m);
            self.s.skip_token();
        }
        let t = self.peek()?.clone();
        if t.tok == Tok::BlockEntry {
            let mark = t.end;
            let prior = self.head_comment.len();
            self.s.skip_token();
            self.split_stem_comment(prior)?;
            let t = self.peek()?;
            if t.tok != Tok::BlockEntry && t.tok != Tok::BlockEnd {
                self.states.push(State::BlockSequenceEntry);
                return self.node(true, false);
            }
            self.state = State::BlockSequenceEntry;
            return Ok(empty_scalar(mark));
        }
        if t.tok == Tok::BlockEnd {
            self.pop_state();
            self.marks.pop();
            self.s.skip_token();
            return Ok(Event {
                ev: Ev::SequenceEnd,
                start: t.start,
                end: t.end,
            });
        }
        let ctx = self.marks.pop();
        self.err(ctx, "did not find expected '-' indicator", t.start)
    }

    fn indentless_sequence_entry(&mut self) -> R<Event<'a>> {
        let t = self.peek()?.clone();
        if t.tok == Tok::BlockEntry {
            let mark = t.end;
            let prior = self.head_comment.len();
            self.s.skip_token();
            self.split_stem_comment(prior)?;
            let t = self.peek()?;
            if !matches!(
                t.tok,
                Tok::BlockEntry | Tok::Key | Tok::Value | Tok::BlockEnd
            ) {
                self.states.push(State::IndentlessSequenceEntry);
                return self.node(true, false);
            }
            self.state = State::IndentlessSequenceEntry;
            return Ok(empty_scalar(mark));
        }
        self.pop_state();
        Ok(Event {
            ev: Ev::SequenceEnd,
            start: t.start,
            end: t.start,
        })
    }

    fn block_mapping_key(&mut self, first: bool) -> R<Event<'a>> {
        if first {
            let m = self.peek()?.start;
            self.marks.push(m);
            self.s.skip_token();
        }
        let t = self.peek()?.clone();
        if t.tok == Tok::Key {
            let mark = t.end;
            self.s.skip_token();
            let t = self.peek()?;
            if !matches!(t.tok, Tok::Key | Tok::Value | Tok::BlockEnd) {
                self.states.push(State::BlockMappingValue);
                return self.node(true, true);
            }
            self.state = State::BlockMappingValue;
            return Ok(empty_scalar(mark));
        }
        if t.tok == Tok::BlockEnd {
            self.pop_state();
            self.marks.pop();
            self.s.skip_token();
            self.set_event_comments();
            return Ok(Event {
                ev: Ev::MappingEnd,
                start: t.start,
                end: t.end,
            });
        }
        let ctx = self.marks.pop();
        if self.goccy() {
            let message = if t.tok == Tok::Value {
                if t.start.index == 0 {
                    "unexpected key name"
                } else {
                    "found an invalid key for this map"
                }
            } else {
                "value is not allowed in this context"
            };
            return self.err(ctx, message, t.start);
        }
        self.err(ctx, "did not find expected key", t.start)
    }

    fn block_mapping_value(&mut self) -> R<Event<'a>> {
        let t = self.peek()?.clone();
        if t.tok == Tok::Value {
            let mark = t.end;
            self.s.skip_token();
            let t = self.peek()?;
            if !matches!(t.tok, Tok::Key | Tok::Value | Tok::BlockEnd) {
                self.states.push(State::BlockMappingKey);
                return self.node(true, true);
            }
            self.state = State::BlockMappingKey;
            return Ok(empty_scalar(mark));
        }
        self.state = State::BlockMappingKey;
        Ok(empty_scalar(t.start))
    }

    // Consume the opening delimiter or the comma before the next flow entry.
    fn flow_entry(&mut self, first: bool, end: &Tok<'a>) -> R<Token<'a>> {
        if first {
            let m = self.peek()?.start;
            self.marks.push(m);
            self.s.skip_token();
        }
        let mut t = self.peek()?.clone();
        let sequence = *end == Tok::FlowSequenceEnd;
        let comma = !first && t.tok == Tok::FlowEntry;
        if comma {
            self.s.skip_token();
            t = self.peek()?.clone();
        }
        if t.tok == *end {
            return Ok(t);
        }
        if self.s.goccy()
            && matches!(
                t.tok,
                Tok::StreamEnd | Tok::FlowMappingEnd | Tok::FlowSequenceEnd
            )
        {
            let start = self.marks.last().copied().unwrap_or(t.start);
            let msg = if sequence {
                "sequence end token ']' not found"
            } else if comma {
                "could not find flow map content"
            } else {
                "could not find flow mapping end token '}'"
            };
            return self.err(None, msg, start);
        }
        if self.s.goccy() && t.tok == Tok::FlowEntry {
            return self.err(None, "unexpected scalar value type", t.start);
        }
        if !first && !comma {
            let ctx = self.marks.pop();
            let msg = match (self.s.goccy(), sequence) {
                (true, true) => "',' or ']' must be specified",
                (true, false) => "',' or '}' must be specified",
                (false, true) => "did not find expected ',' or ']'",
                (false, false) => "did not find expected ',' or '}'",
            };
            return self.err(ctx, msg, t.start);
        }
        Ok(t)
    }

    fn flow_sequence_entry(&mut self, first: bool) -> R<Event<'a>> {
        let t = self.flow_entry(first, &Tok::FlowSequenceEnd)?;
        if t.tok != Tok::FlowSequenceEnd {
            if t.tok == Tok::Key {
                self.marks.push(t.start);
                self.state = State::FlowSequenceEntryMappingKey;
                self.s.skip_token();
                return Ok(Event {
                    ev: Ev::MappingStart {
                        anchor: None,
                        tag: None,
                        flow: true,
                    },
                    start: t.start,
                    end: t.end,
                });
            }
            self.states.push(State::FlowSequenceEntry);
            return self.node(false, false);
        }
        self.pop_state();
        self.marks.pop();
        self.s.skip_token();
        self.set_event_comments();
        Ok(Event {
            ev: Ev::SequenceEnd,
            start: t.start,
            end: t.end,
        })
    }

    fn flow_sequence_entry_mapping_key(&mut self) -> R<Event<'a>> {
        let t = self.peek()?.clone();
        if !matches!(t.tok, Tok::Value | Tok::FlowEntry | Tok::FlowSequenceEnd) {
            self.states.push(State::FlowSequenceEntryMappingValue);
            return self.node(false, false);
        }
        let mark = t.end;
        self.s.skip_token();
        self.state = State::FlowSequenceEntryMappingValue;
        Ok(empty_scalar(mark))
    }

    fn flow_sequence_entry_mapping_value(&mut self) -> R<Event<'a>> {
        let key = self.marks.pop().expect("flow sequence key");
        let mut t = self.peek()?.clone();
        if t.tok == Tok::Value {
            self.s.skip_token();
            t = self.peek()?.clone();
            // A dedented value starts the next node. Leave it for the
            // sequence parser to check the required comma.
            if !(matches!(t.tok, Tok::FlowEntry | Tok::FlowSequenceEnd)
                || self.goccy() && t.start.column < key.column)
            {
                self.states.push(State::FlowSequenceEntryMappingEnd);
                return self.node(false, false);
            }
        }
        self.state = State::FlowSequenceEntryMappingEnd;
        Ok(empty_scalar(t.start))
    }

    fn flow_sequence_entry_mapping_end(&mut self) -> R<Event<'a>> {
        let t = self.peek()?.clone();
        self.state = State::FlowSequenceEntry;
        Ok(Event {
            ev: Ev::MappingEnd,
            start: t.start,
            end: t.start,
        })
    }

    fn flow_mapping_key(&mut self, first: bool) -> R<Event<'a>> {
        let t = self.flow_entry(first, &Tok::FlowMappingEnd)?;
        if t.tok != Tok::FlowMappingEnd {
            if t.tok == Tok::Key {
                self.s.skip_token();
                let t = self.peek()?.clone();
                if !matches!(t.tok, Tok::Value | Tok::FlowEntry | Tok::FlowMappingEnd) {
                    self.states.push(State::FlowMappingValue);
                    return self.node(false, false);
                }
                self.state = State::FlowMappingValue;
                return Ok(empty_scalar(t.start));
            }
            if self.goccy() && matches!(t.tok, Tok::FlowMappingStart | Tok::FlowSequenceStart) {
                return self.err(None, "could not find flow map content", t.start);
            }
            self.states.push(State::FlowMappingEmptyValue);
            return self.node(false, false);
        }
        self.pop_state();
        self.marks.pop();
        self.s.skip_token();
        self.set_event_comments();
        Ok(Event {
            ev: Ev::MappingEnd,
            start: t.start,
            end: t.end,
        })
    }

    fn flow_mapping_value(&mut self, empty: bool) -> R<Event<'a>> {
        let mut t = self.peek()?.clone();
        if empty {
            self.state = State::FlowMappingKey;
            return Ok(empty_scalar(t.start));
        }
        if t.tok == Tok::Value {
            let colon = t.start;
            self.s.skip_token();
            t = self.peek()?.clone();
            if self.s.goccy() && t.tok == Tok::StreamEnd {
                return self.err(None, "could not find map value", colon);
            }
            if !matches!(t.tok, Tok::FlowEntry | Tok::FlowMappingEnd) {
                self.states.push(State::FlowMappingKey);
                return self.node(false, false);
            }
        }
        self.state = State::FlowMappingKey;
        Ok(empty_scalar(t.start))
    }

    fn process_directives(&mut self) -> R<()> {
        let mut version_seen = false;
        loop {
            let t = self.peek()?.clone();
            match t.tok {
                Tok::ReservedDirective => {}
                Tok::VersionDirective(major, minor) => {
                    if self.goccy() {
                        if major != 1 || minor > 3 {
                            return self.err(
                                None,
                                &format!("unknown YAML version \"{major}.{minor}\""),
                                t.start,
                            );
                        }
                        if version_seen {
                            return self.err(
                                None,
                                "YAML version has already been specified",
                                t.start,
                            );
                        }
                    } else if version_seen {
                        return self.err(None, "found duplicate %YAML directive", t.start);
                    } else if major != 1 || minor != 1 {
                        return self.err(None, "found incompatible YAML document", t.start);
                    }
                    version_seen = true;
                }
                Tok::TagDirective(h, p) => {
                    if self.tag_directives.iter().any(|(x, _)| *x == h) {
                        return self.err(None, "found duplicate %TAG directive", t.start);
                    }
                    self.tag_directives.push((h, p));
                }
                _ => break,
            }
            self.s.skip_token();
        }
        for (h, p) in [("!", "!"), ("!!", "tag:yaml.org,2002:")] {
            if !self.tag_directives.iter().any(|(x, _)| x == h) {
                self.tag_directives.push((h.into(), p.into()));
            }
        }
        Ok(())
    }
}

fn empty_scalar(mark: Mark) -> Event<'static> {
    Event {
        ev: Ev::Scalar {
            anchor: None,
            tag: None,
            value: Cow::Borrowed(""),
            style: ScalarStyle::Plain,
        },
        start: mark,
        end: mark,
    }
}

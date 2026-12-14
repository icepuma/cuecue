//! Interned strings and field labels.
//!
//! A [`Label`] packs a kind (list index, regular, definition, hidden, hidden definition) and an
//! index into a `u32`. String-like labels index the [`Interner`]. Hidden labels are scoped to a
//! package: `_x` in package `a` and `_x` in package `b` are different labels, so the interned
//! text is `_x` + `\0` + package path.

use std::sync::Arc;

use crate::hash::FxMap;

/// An interned string.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Sym(pub u32);

/// String interner. Owned by an evaluation runtime.
#[derive(Debug, Clone)]
pub struct Interner {
    map: FxMap<Arc<str>, Sym>,
    strs: Vec<Arc<str>>,
    // A byte literal can name a field even if it is not valid UTF-8.
    // Those fields have an exact byte identity and a separate display name.
    byte_ids: FxMap<Arc<[u8]>, Sym>,
    byte_names: FxMap<Sym, Arc<[u8]>>,
}

impl Default for Interner {
    fn default() -> Self {
        let mut table = Self {
            map: FxMap::default(),
            strs: Vec::new(),
            byte_ids: FxMap::default(),
            byte_names: FxMap::default(),
        };
        // Go's runtime reserves symbol zero for the top identifier.
        table.intern("_");
        table
    }
}

impl Interner {
    pub fn intern(&mut self, s: &str) -> Sym {
        if let Some(&id) = self.map.get(s) {
            return id;
        }
        let id = Sym(u32::try_from(self.strs.len()).unwrap_or(u32::MAX));
        let a: Arc<str> = Arc::from(s);
        self.strs.push(a.clone());
        self.map.insert(a, id);
        id
    }

    fn intern_invalid_utf8(&mut self, bytes: &[u8]) -> Sym {
        if let Some(&id) = self.byte_ids.get(bytes) {
            return id;
        }
        // Go's range over a string produces one replacement rune per
        // malformed byte, including each byte of a truncated sequence.
        let mut display = String::new();
        for chunk in bytes.utf8_chunks() {
            display.push_str(chunk.valid());
            display.extend(chunk.invalid().iter().map(|_| char::REPLACEMENT_CHARACTER));
        }
        let id = Sym(u32::try_from(self.strs.len()).unwrap_or(u32::MAX));
        self.strs.push(Arc::from(display));
        let raw: Arc<[u8]> = Arc::from(bytes);
        self.byte_ids.insert(raw.clone(), id);
        self.byte_names.insert(id, raw);
        id
    }

    pub(crate) fn import(&mut self, source: &Self, id: Sym) -> Sym {
        match source.byte_names.get(&id) {
            Some(bytes) => self.intern_invalid_utf8(bytes),
            None => self.intern(source.str(id)),
        }
    }

    pub fn get(&self, s: &str) -> Option<Sym> {
        self.map.get(s).copied()
    }

    pub fn str(&self, id: Sym) -> &str {
        self.strs.get(id.0 as usize).map_or("", |s| s)
    }

    pub fn arc(&self, id: Sym) -> Arc<str> {
        self.strs
            .get(id.0 as usize)
            .cloned()
            .unwrap_or_else(|| Arc::from(""))
    }
}

/// The kind of a [`Label`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LabelKind {
    /// A list index.
    Int,
    /// A regular field (identifier or string label).
    Regular,
    /// `#x`
    Definition,
    /// `_x`, package scoped.
    Hidden,
    /// `_#x`, package scoped.
    HiddenDefinition,
    /// Wildcards used by path lookup, distinct from a literal "*" field.
    AnyString,
    AnyIndex,
}

/// A lookup can ask about one label or all labels of a given kind.
#[derive(Clone, Copy)]
pub(crate) enum Feature {
    Field(Label),
    Index(u32),
    AnyIndex,
    AnyString,
}

/// A field label (Go's `adt.Feature`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Label(u32);

const KIND_BITS: u32 = 3;

impl Label {
    pub(crate) const ANY_STRING: Self = Self::new(Sym(0), LabelKind::AnyString);
    pub(crate) const ANY_INDEX: Self = Self::new(Sym(0), LabelKind::AnyIndex);

    pub fn index(i: u32) -> Label {
        Label(i << KIND_BITS)
    }

    pub fn regular(s: Sym) -> Label {
        Label((s.0 << KIND_BITS) | 1)
    }

    pub(crate) const fn new(s: Sym, k: LabelKind) -> Label {
        let tag = match k {
            LabelKind::Int => 0,
            LabelKind::Regular => 1,
            LabelKind::Definition => 2,
            LabelKind::Hidden => 3,
            LabelKind::HiddenDefinition => 4,
            LabelKind::AnyString => 5,
            LabelKind::AnyIndex => 6,
        };
        Label((s.0 << KIND_BITS) | tag)
    }

    /// The label for an identifier as written in source. `pkg` scopes hidden labels.
    pub fn ident(int: &mut Interner, name: &str, pkg: &str) -> Label {
        if name.starts_with("_#") {
            Label::new(
                int.intern(&format!("{name}\0{pkg}")),
                LabelKind::HiddenDefinition,
            )
        } else if name.starts_with('#') {
            Label::new(int.intern(name), LabelKind::Definition)
        } else if name.starts_with('_') {
            Label::new(int.intern(&format!("{name}\0{pkg}")), LabelKind::Hidden)
        } else {
            Label::regular(int.intern(name))
        }
    }

    /// The label for a string label (`"a-b": 1`) or a dynamic field: always regular.
    pub fn string(int: &mut Interner, s: &str) -> Label {
        Label::regular(int.intern(s))
    }

    /// Go's compile.label applies NFC only to literal labels and quoted
    /// selectors. Invalid UTF-8 bytes separate runs of Unicode text.
    pub(crate) fn literal(int: &mut Interner, bytes: &[u8]) -> Label {
        use cuecue_stdlib::text::nfc;
        if let Ok(text) = std::str::from_utf8(bytes) {
            return Self::string(int, &nfc(text));
        }
        let mut raw = Vec::with_capacity(bytes.len());
        for chunk in bytes.utf8_chunks() {
            raw.extend_from_slice(nfc(chunk.valid()).as_bytes());
            raw.extend_from_slice(chunk.invalid());
        }
        Self::regular(int.intern_invalid_utf8(&raw))
    }

    pub fn kind(self) -> LabelKind {
        match self.0 & ((1 << KIND_BITS) - 1) {
            0 => LabelKind::Int,
            1 => LabelKind::Regular,
            2 => LabelKind::Definition,
            3 => LabelKind::Hidden,
            4 => LabelKind::HiddenDefinition,
            5 => LabelKind::AnyString,
            6 => LabelKind::AnyIndex,
            _ => unreachable!("invalid label tag"),
        }
    }

    pub fn sym(self) -> Sym {
        Sym(self.0 >> KIND_BITS)
    }

    pub fn as_index(self) -> Option<u32> {
        (self.kind() == LabelKind::Int).then_some(self.0 >> KIND_BITS)
    }

    pub fn is_regular(self) -> bool {
        self.kind() == LabelKind::Regular
    }

    pub fn is_def(self) -> bool {
        matches!(
            self.kind(),
            LabelKind::Definition | LabelKind::HiddenDefinition
        )
    }

    pub fn is_hidden(self) -> bool {
        matches!(self.kind(), LabelKind::Hidden | LabelKind::HiddenDefinition)
    }

    /// Regular fields and list elements: the labels that are exported and checked for
    /// closedness.
    pub fn is_data(self) -> bool {
        matches!(self.kind(), LabelKind::Regular | LabelKind::Int)
    }

    pub(crate) fn path_selector(self, int: &Interner) -> crate::Selector<'_> {
        use crate::Selector;
        match self.kind() {
            LabelKind::AnyIndex => Selector::AnyIndex,
            LabelKind::AnyString => Selector::AnyString,
            LabelKind::Int => Selector::Index(self.0 >> KIND_BITS),
            LabelKind::Regular => Selector::Field(int.str(self.sym())),
            LabelKind::Definition => Selector::Definition(int.str(self.sym())),
            LabelKind::Hidden | LabelKind::HiddenDefinition => {
                let (name, scope) = int
                    .str(self.sym())
                    .split_once('\0')
                    .expect("scoped hidden label");
                Selector::Hidden(name, scope)
            }
        }
    }

    /// The source text of the label (`a`, `#a`, `_a`, `3`), without the package scope.
    pub fn name(self, int: &Interner) -> String {
        if matches!(self, Self::ANY_STRING | Self::ANY_INDEX) {
            "[_]".to_owned()
        } else if self.kind() == LabelKind::Int {
            (self.0 >> KIND_BITS).to_string()
        } else if self.is_hidden() {
            // Hidden labels are interned as `name\0package`.
            let s = int.str(self.sym());
            s.split('\0').next().unwrap_or(s).to_owned()
        } else {
            int.str(self.sym()).to_owned()
        }
    }

    /// The label as it appears in a CUE path: identifiers bare, other strings quoted.
    pub fn selector(self, int: &Interner) -> String {
        let n = self.name(int);
        if self.kind() != LabelKind::Regular || is_identifier(&n) {
            n
        } else {
            quote(&n)
        }
    }
}

/// Whether `s` is a valid CUE identifier that refers to a regular field.
pub(crate) fn is_identifier(s: &str) -> bool {
    !cuecue_syntax::literal::label_needs_quoting(s)
}

/// Quotes a string like Go's `strconv.Quote`, as used in CUE paths and messages.
pub(crate) use cuecue_syntax::literal::go_quote as quote;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn label_kinds() {
        let mut i = Interner::default();
        let a = Label::ident(&mut i, "a", "p");
        let d = Label::ident(&mut i, "#a", "p");
        let h = Label::ident(&mut i, "_a", "p");
        let h2 = Label::ident(&mut i, "_a", "q");
        assert!(a.is_regular() && d.is_def() && h.is_hidden());
        assert_ne!(h, h2);
        assert_eq!(h.name(&i), "_a");
        assert_eq!(Label::index(3).as_index(), Some(3));
        assert_eq!(Label::string(&mut i, "a-b").selector(&i), "\"a-b\"");
        assert_eq!(Label::string(&mut i, "a"), a);
    }
}

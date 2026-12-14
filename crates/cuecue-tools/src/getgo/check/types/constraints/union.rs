//! Check Go union terms in source order. Resolve each type before checking
//! the union so name errors precede errors about overlapping terms.
use super::{Checker, Expr, Term, Token};

impl<'a> Checker<'a, '_> {
    pub(in super::super) fn union(&mut self, mut t: &'a Expr) {
        // Match go/types' limit on the quadratic overlap check.
        const MAX_TERMS: usize = 100;
        let element = t;
        let start = self.errors.len();
        // The parser builds a left-associated chain of binary expressions.
        let mut terms = Vec::new();
        while let Expr::Binary {
            op: Token::Or,
            x,
            y,
            ..
        } = t
        {
            terms.push(y.as_ref());
            t = x;
        }
        terms.push(t);
        terms.reverse();

        let mut resolved = Vec::new();
        for (i, &term) in terms.iter().enumerate() {
            let (x, tilde) = match term {
                Expr::Unary {
                    op: Token::Tilde,
                    x,
                    ..
                } => (x.as_ref(), true),
                Expr::Unary { .. } | Expr::Binary { .. } => {
                    self.error(
                        term.pos(),
                        format!("expected type, found {}", self.file.text(term)),
                    );
                    continue;
                }
                _ => (term, false),
            };
            let before = self.errors.len();
            self.typ(x);
            if self.parameter(x) {
                if tilde {
                    self.error(
                        x.pos(),
                        format!(
                            "type in term {} cannot be a type parameter",
                            self.file.operand_text(term)
                        ),
                    );
                } else {
                    self.error(x.pos(), "term cannot be a type parameter");
                }
            }
            if i == MAX_TERMS {
                self.error(term.pos(), format!("cannot handle more than {MAX_TERMS} union terms (implementation limitation)"));
            }
            if before == self.errors.len() && (tilde || terms.len() > 1) {
                resolved.push((term.pos(), x, tilde));
            }
        }
        if terms.len() > MAX_TERMS {
            return;
        }

        if !resolved.is_empty() {
            self.defer(super::Check::Union(resolved));
        }
        if self.errors.len() == start && self.file.go_minor(self.pkg).is_some_and(|v| v < 18) {
            self.defer(super::Check::Embedding(element));
        }
    }
}
impl super::Context<'_> {
    pub(super) fn embedding(&mut self, element: &Expr) {
        let ty = self.ty(element);
        let kind = if matches!(ty.x, Expr::Binary { .. } | Expr::Unary { .. }) {
            "interface element"
        } else if !ty.underlying().interface() {
            "non-interface type"
        } else if ty.imported_constraint() {
            "constraint interface"
        } else {
            return;
        };
        self.error(
            element.pos(),
            format!("embedding {kind} {} requires go1.18 or later", ty.text()),
        );
    }

    pub(super) fn validate_union(&mut self, resolved: Vec<(super::token::Pos, &Expr, bool)>) {
        let mut previous = Vec::new();
        let mut diagnostics = Vec::new();
        for (pos, x, tilde) in resolved {
            let term = Term {
                ty: self.ty(x),
                tilde,
            };
            if let Some(message) = term.union_error(&previous) {
                diagnostics.push((pos, message));
            }
            if !term.ty.underlying().interface() {
                previous.push(term);
            }
        }
        for (pos, message) in diagnostics {
            self.error(pos, message);
        }
    }
}

impl Term<'_> {
    fn union_error(&self, previous: &[Self]) -> Option<String> {
        let u = self.ty.underlying();
        if u.interface() {
            if self.tilde {
                return Some(format!(
                    "invalid use of ~ ({} is an interface)",
                    self.ty.text()
                ));
            }
            let set = self.ty.set();
            let reason = if !set.methods.is_empty() {
                "contains methods"
            } else if set.comparable {
                if self.ty.named().is_none()
                    && matches!(self.ty.x, Expr::Ident(n) if n.name == "comparable")
                {
                    return Some("cannot use comparable in union".into());
                }
                "embeds comparable"
            } else {
                return None;
            };
            let name = self.text();
            return Some(format!("cannot use {name} in union ({name} {reason})"));
        }
        if self.tilde && u.key() != self.ty.key() {
            return Some(format!(
                "invalid use of ~ (underlying type of {} is {})",
                self.ty.text(),
                u.text()
            ));
        }
        let other = previous.iter().find(|other| other.overlaps(self))?;
        Some(format!(
            "overlapping terms {} and {}",
            self.text(),
            other.text()
        ))
    }
}

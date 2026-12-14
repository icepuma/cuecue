//! Go's go/types/labels.go. A label name belongs to one function, but a
//! goto can reach it only from its own block or a nested block.
use crate::getgo::File;
use crate::go::{
    ast::{BlockStmt, Decl, Ident, Stmt},
    token::{Pos, Token},
};
use std::collections::{BTreeMap, btree_map::Entry};

pub(super) fn check(file: &File, body: &BlockStmt, errors: &mut Vec<String>) {
    let mut labels = Labels {
        file,
        errors,
        all: BTreeMap::new(),
        visible: Vec::new(),
        enclosing: Vec::new(),
    };
    for jump in labels.block(&body.list) {
        let name = &jump.name;
        let pos = file.positions.position(jump.pos());
        let msg = if let Some(target) = labels.all.get_mut(name.as_str()) {
            target.used = true;
            format!("goto {name} jumps into block")
        } else {
            format!("label {name} not declared")
        };
        labels.errors.push(format!("{pos}: {msg}"));
    }
    let mut unused: Vec<_> = labels.all.into_iter().filter(|(_, l)| !l.used).collect();
    unused.sort_by_key(|(_, l)| l.pos);
    for (name, label) in unused {
        let pos = file.positions.position(label.pos);
        errors.push(format!("{pos}: label {name} declared and not used"));
    }
}

struct Label {
    pos: Pos,
    used: bool,
}

struct Labels<'a, 'e> {
    file: &'a File,
    errors: &'e mut Vec<String>,
    all: BTreeMap<&'a str, Label>,
    visible: Vec<&'a str>,
    enclosing: Vec<(&'a str, &'a Stmt)>,
}

impl<'a> Labels<'a, '_> {
    // A forward jump that leaves this block may cross a local declaration.
    // Only check for skipped declarations in the block containing its target.
    fn block(&mut self, list: &'a [Stmt]) -> Vec<&'a Ident> {
        let start = self.visible.len();
        let mut forward: Vec<&Ident> = Vec::new();
        let mut last_var = None;
        let positions = &self.file.positions;
        for mut stmt in list {
            let outer = self.enclosing.len();
            while let Stmt::Labeled {
                label, stmt: inner, ..
            } = stmt
            {
                stmt = inner;
                let name = label.name.as_str();
                if name == "_" {
                    continue;
                }
                let pos = label.pos();
                let mut target = Label { pos, used: false };
                let target = match self.all.entry(name) {
                    Entry::Vacant(entry) => {
                        self.visible.push(name);
                        entry.insert(target)
                    }
                    Entry::Occupied(entry) => {
                        let old = positions.position(entry.get().pos);
                        let pos = positions.position(pos);
                        self.errors.push(format!(
                            "{pos}: label {name} already declared\n{old}: \tother declaration of {name}"
                        ));
                        &mut target
                    }
                };
                forward.retain(|jump| {
                    if jump.name != name {
                        return true;
                    }
                    target.used = true;
                    if let Some(decl) = last_var.filter(|&p| jump.pos() < p) {
                        let pos = positions.position(jump.pos());
                        let line = positions.position(decl).line;
                        self.errors.push(format!(
                            "{pos}: goto {name} jumps over variable declaration at line {line}"
                        ));
                    }
                    false
                });
                self.enclosing.truncate(outer);
                self.enclosing.push((name, stmt));
            }
            match stmt {
                Stmt::Decl(d)
                    if matches!(
                        **d,
                        Decl::Gen {
                            tok: Token::Var,
                            ..
                        }
                    ) =>
                {
                    last_var = Some(stmt.pos());
                }
                Stmt::Assign {
                    tok: Token::Define, ..
                } => last_var = Some(stmt.pos()),
                Stmt::Branch {
                    tok,
                    label: Some(label),
                    ..
                } => {
                    self.branch(*tok, label, &mut forward);
                }
                Stmt::CaseClause { body, .. } | Stmt::CommClause { body, .. } => {
                    forward.extend(self.block(body));
                }
                Stmt::If { body, els, .. } => {
                    forward.extend(self.block(&body.list));
                    if let Some(other) = els {
                        forward.extend(self.block(std::slice::from_ref(other.as_ref())));
                    }
                }
                Stmt::Block(body)
                | Stmt::Switch { body, .. }
                | Stmt::TypeSwitch { body, .. }
                | Stmt::Select { body, .. }
                | Stmt::For { body, .. }
                | Stmt::Range { body, .. } => forward.extend(self.block(&body.list)),
                _ => {}
            }
            self.enclosing.truncate(outer);
        }
        self.visible.truncate(start);
        forward
    }

    fn branch(&mut self, tok: Token, label: &'a Ident, forward: &mut Vec<&'a Ident>) {
        let name = label.name.as_str();
        if tok == Token::Goto {
            if !self.visible.contains(&name) {
                forward.push(label);
                return;
            }
        } else {
            let target = self.enclosing.iter().rev().find(|(n, _)| *n == name);
            let valid = match target {
                Some((_, Stmt::For { .. } | Stmt::Range { .. })) => true,
                Some((_, Stmt::Switch { .. } | Stmt::TypeSwitch { .. } | Stmt::Select { .. })) => {
                    tok == Token::Break
                }
                _ => false,
            };
            if !valid {
                let pos = self.file.positions.position(label.pos());
                self.errors
                    .push(format!("{pos}: invalid {} label {name}", tok.as_str()));
                return;
            }
        }
        if let Some(target) = self.all.get_mut(name) {
            target.used = true;
        }
    }
}

//! Each occurrence of a generic function has its own parameters. Equal
//! parameters share a slot so a later argument can determine both types.
use super::{BTreeMap, BTreeSet, Expr, FieldList, Inference, Rc, Ty, parameters, token};
use crate::go::ast;

pub(super) fn explicit_arguments<'a>(
    caller: &Ty<'a>,
    list: &'a FieldList,
    args: &'a [Expr],
) -> Rc<BTreeMap<&'a str, Ty<'a>>> {
    Rc::new(
        parameters(list)
            .zip(args)
            .map(|((n, _), x)| (n, caller.at(x)))
            .collect(),
    )
}

impl<'a> Inference<'a> {
    pub(super) fn register(&mut self, owner: &mut Ty<'a>, list: &'a FieldList, scope: usize) {
        owner.scope = Some(scope);
        let bounds = Rc::make_mut(&mut owner.bounds);
        for (n, t) in parameters(list) {
            let slot = self.slots.len();
            self.slots.insert((scope, n), slot);
            bounds.insert(n, (owner.pkg, owner.file, t));
            if let Some(arg) = owner.args.get(n) {
                self.bound.insert(slot, arg.clone());
            }
        }
    }

    pub(super) fn slot(&self, ty: &Ty<'a>) -> Option<usize> {
        let Expr::Ident(id) = ty.x else { return None };
        if id.name_pos == token::NO_POS || ty.signature.is_some() {
            return None;
        }
        self.slots.get(&(ty.scope?, id.name.as_str())).copied()
    }

    pub(super) fn bind(&mut self, slot: usize, ty: &Ty<'a>) -> bool {
        if let Some(other) = self.slot(ty) {
            if slot == other {
                return true;
            }
            if let (Some(a), Some(b)) = (self.bound.get(&slot), self.bound.get(&other)) {
                return self.unify(&a.clone(), &b.clone());
            }
            if let Some(value) = self.bound.remove(&other) {
                self.bound.insert(slot, value);
            }
            for index in self.slots.values_mut() {
                if *index == other {
                    *index = slot;
                }
            }
            return true;
        }
        if let Some(prev) = self.bound.get(&slot).cloned() {
            // Two occurrences of []T can refer to independent parameters.
            if prev.uses_parameters() || ty.uses_parameters() {
                return self.unify(&prev, ty);
            }
            return prev.key() == ty.key();
        }
        self.bound.insert(slot, ty.clone());
        true
    }

    // A solution such as S = []E is complete only after E is known.
    fn resolve(&self, slot: usize, cache: &mut BTreeMap<usize, Option<Ty<'a>>>) -> Option<Ty<'a>> {
        if let Some(solution) = cache.get(&slot) {
            return solution.clone();
        }
        let mut ty = self.bound.get(&slot)?.clone();
        if let Some(scope) = ty.scope {
            // A second visit before completion means this type contains itself.
            cache.insert(slot, None);
            for name in ty.free_names() {
                let id = *self.slots.get(&(scope, name))?;
                let value = self.resolve(id, cache)?;
                Rc::make_mut(&mut ty.args).insert(name, value);
            }
            ty.scope = None;
            cache.insert(slot, Some(ty.clone()));
        }
        Some(ty)
    }

    // A unification error reports the types known at that point, even
    // when a later cycle check would reject the tentative solution.
    pub(super) fn partial(&self, scope: usize) -> Rc<BTreeMap<&'a str, Ty<'a>>> {
        Rc::new(
            self.slots
                .iter()
                .filter(|((i, _), _)| *i == scope)
                .filter_map(|(&(_, n), id)| Some((n, self.bound.get(id)?.clone())))
                .collect(),
        )
    }

    pub(super) fn bindings(&self, scope: usize) -> Rc<BTreeMap<&'a str, Ty<'a>>> {
        let mut cache = BTreeMap::new();
        Rc::new(
            self.slots
                .iter()
                .filter(|((i, _), _)| *i == scope)
                .filter_map(|(&(_, n), &id)| Some((n, self.resolve(id, &mut cache)?)))
                .collect(),
        )
    }

    pub(super) fn finish(&self, owner: &mut Ty<'a>, list: &'a FieldList) -> Result<(), String> {
        let Some(scope) = owner.scope.take() else {
            return Ok(());
        };
        owner.args = self.bindings(scope);
        for id in list.list.iter().flat_map(|f| &f.names) {
            if !owner.args.contains_key(id.name.as_str()) {
                return Err(format!(
                    "cannot infer {} (declared at {})",
                    id.name,
                    owner.file.positions.position(id.pos())
                ));
            }
        }
        Ok(())
    }
}

impl<'a> Ty<'a> {
    fn free_names(&self) -> BTreeSet<&'a str> {
        let mut names = BTreeSet::new();
        let mut visit = |x: &'a Expr| {
            ast::inspect_exprs(x, &mut |e| {
                if let Expr::Ident(n) = e
                    && n.name_pos != token::NO_POS
                    && self.bounds.contains_key(n.name.as_str())
                    && !self.args.contains_key(n.name.as_str())
                {
                    names.insert(n.name.as_str());
                }
                !matches!(e, Expr::Selector { .. })
            });
        };
        if let Some(sig) = self.signature {
            for list in std::iter::once(&sig.params).chain(&sig.results) {
                ast::field_list_exprs(list, &mut visit);
            }
        } else {
            visit(self.x);
        }
        names
    }
    pub(super) fn uses_parameters(&self) -> bool {
        self.scope.is_some() && !self.free_names().is_empty()
    }
}

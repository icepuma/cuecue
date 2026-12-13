//! Editor signatures from the standard library's authored CUE definitions.
use cuecue_syntax::{
    ExprId, FileId,
    ast::{Ast, BinaryOp, Decl, ExprKind, Label},
};
use std::collections::BTreeMap;

// A validator has both a constraint form and an ordinary function form.
// Go's builtinSig renders the entire disjunction if either side is a function.
fn signature(ast: &Ast, expr: ExprId) -> bool {
    match ast[expr].kind {
        ExprKind::Func(_) => true,
        ExprKind::Paren(x) => signature(ast, x),
        ExprKind::Binary {
            op: BinaryOp::Or,
            x,
            y,
        } => signature(ast, x) || signature(ast, y),
        _ => false,
    }
}

pub(super) fn members(path: &str) -> BTreeMap<String, String> {
    let mut members = BTreeMap::new();
    let Some(src) = cuecue::builtin_source(path) else {
        return members;
    };
    let ast = cuecue_syntax::parse_file(src, FileId(0)).ast;
    for decl in &ast[ast.file.decls] {
        let Decl::Field(field) = decl else { continue };
        let Label::Ident(id) = field.label else {
            continue;
        };
        let name = ast.name(id.name);
        let detail = members.entry(name.to_owned()).or_default();
        if signature(&ast, field.value) {
            *detail = cuecue_format::format_expr(&ast, src, field.value);
        }
    }
    members
}

#[cfg(test)]
mod tests {
    use super::members;

    #[test]
    fn editor_signatures_include_validator_forms() {
        let strings = members("strings");
        assert_eq!(strings.len(), 34);
        assert_eq!(strings["Compare"], "func(a: string, b: string) -> int");
        assert_eq!(
            strings["MinRunes"],
            "(func(min: int) -> validator(string)) | (func(s: string, min: int) -> bool)"
        );
        let net = members("net");
        assert_eq!(net["IP"], "validator(#IP) | (func(ip: #IP) -> bool)");
        assert_eq!(net["#IP"], "");
        assert_eq!(net["IPv4len"], "");
        assert_eq!(members("tool")["Command"], "");
        assert_eq!(members("encoding/openapi")["#Info"], "");
    }
}

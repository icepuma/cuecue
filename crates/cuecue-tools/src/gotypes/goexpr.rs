//! The Go type expressions of `@go(,type=...)`: Go's `parseTypeExpr`, which scans the
//! attribute with `go/scanner`, replaces a quoted import path before a `.` by its package
//! name and parses the result with `go/parser`, then prints it with `go/format.Node`.

use std::collections::BTreeMap;

use crate::go::{ast, format, parser, scanner, strconv, token};

/// A parsed `@go` type expression, and the file its positions are printed against.
pub(crate) struct TypeExpr {
    expr: ast::Expr,
    file: token::File,
}

/// Go's `parseTypeExpr`: the expression and the import paths by package name. The error
/// is go/parser's error list text.
pub(crate) fn parse_type_expr(src: &str) -> Result<(TypeExpr, BTreeMap<String, String>), String> {
    let mut go_src = String::new();
    let mut by_name = BTreeMap::new();
    let mut scan = scanner::Scanner::new(token::File::new("", src.len()), src.as_bytes(), 0);
    let mut last_string_lit = String::new();
    loop {
        let (_, tok, lit) = scan.scan();
        if tok == token::Token::Eof {
            break;
        }
        if !last_string_lit.is_empty() {
            if tok == token::Token::Period {
                let imp = strconv::unquote(last_string_lit.as_bytes())
                    .and_then(|b| String::from_utf8(b).ok())
                    .unwrap_or_default();
                let name = imp.rsplit_once('/').map_or(imp.as_str(), |(_, n)| n);
                go_src.push_str(name);
                by_name.insert(name.to_owned(), imp.clone());
            } else {
                go_src.push_str(&last_string_lit);
            }
            last_string_lit.clear();
        }
        match tok {
            token::Token::String => last_string_lit = lit,
            token::Token::Ident
            | token::Token::Int
            | token::Token::Float
            | token::Token::Imag
            | token::Token::Char => go_src.push_str(&lit),
            token::Token::Semicolon if lit == "\n" => {}
            _ => go_src.push_str(tok.as_str()),
        }
    }
    let expr = parser::parse_expr(&go_src).map_err(|e| e.to_string())?;
    Ok((
        TypeExpr {
            expr,
            file: scan.file,
        },
        by_name,
    ))
}

impl TypeExpr {
    /// The package names of selectors on an identifier, as `goastutil.Apply` finds them.
    pub(crate) fn packages(&self, out: &mut Vec<String>) {
        ast::inspect_exprs(&self.expr, &mut |x| {
            if let ast::Expr::Selector { x, .. } = x
                && let ast::Expr::Ident(id) = &**x
            {
                out.push(id.name.clone());
            }
            true
        });
    }

    /// `go/format.Node` of the expression.
    pub(crate) fn print(&self) -> String {
        String::from_utf8_lossy(&format::node_expr(&self.file, &self.expr)).into_owned()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn import_paths_become_package_names() {
        let (e, imp) = super::parse_type_expr(r#"*[]*"go/constant".Kind"#).expect("parses");
        assert_eq!(e.print(), "*[]*constant.Kind");
        assert_eq!(imp.get("constant").map(String::as_str), Some("go/constant"));
        let (e, _) = super::parse_type_expr("func(a int)(b string, err error)").expect("parses");
        assert_eq!(e.print(), "func(aint) (bstring, errerror)");
    }
}

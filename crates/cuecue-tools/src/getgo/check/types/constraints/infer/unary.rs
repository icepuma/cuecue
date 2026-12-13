//! go/types.unary and the pointer indirection case of go/types.expr.
use super::binary;
use super::{Context, Expr, Mode, Token};

impl Context<'_> {
    pub(in super::super) fn unary(&mut self, expr: &Expr) -> bool {
        let (op, x, usage) = match expr {
            Expr::Star { x, .. } => (Token::Mul, x, "value or type"),
            Expr::Unary { op, x, .. } => (*op, x, "value"),
            _ => unreachable!("expected unary expression"),
        };
        let arg = match self.checked_operand(x, usage) {
            Ok(Some(arg)) => arg,
            Ok(None) => return false,
            Err(msg) => {
                self.errors.push(msg);
                return false;
            }
        };
        if arg.ty.invalid_type() {
            return false;
        }
        let u = arg.ty.underlying();
        let kind = match u.x {
            Expr::Ident(n) => n.name.as_str(),
            _ => "",
        };
        let integer = binary::integer(kind);
        let reason = match op {
            Token::And => {
                if arg.mode == Mode::Variable || matches!(x.unparen(), Expr::CompositeLit { .. }) {
                    return true;
                }
                "cannot take address of".to_owned()
            }
            Token::Mul => {
                if matches!(u.x, Expr::Star { .. }) {
                    return true;
                }
                "cannot indirect".into()
            }
            Token::Arrow => {
                let cause = match u.x {
                    Expr::ChanType { dir, .. } if *dir == crate::go::ast::SEND => {
                        "send-only channel"
                    }
                    Expr::ChanType { .. } => return true,
                    _ => "non-channel",
                };
                format!("cannot receive from {cause} {}", arg.type_name())
            }
            Token::Tilde => {
                let hint = if integer {
                    " (use ^ for bitwise complement)"
                } else {
                    ""
                };
                self.error(
                    expr.pos(),
                    format!("cannot use ~ outside of interface or type constraint{hint}"),
                );
                return integer;
            }
            Token::Not if kind == "bool" => return true,
            Token::Xor if integer => return true,
            Token::Add | Token::Sub if binary::number(kind) => {
                return true;
            }
            _ => format!("operator {} not defined on", op.as_str()),
        };
        let operand = arg.operand(&self.ty(expr));
        self.error(x.pos(), format!("invalid operation: {reason} {operand}"));
        false
    }
}

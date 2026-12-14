//! go/types.unary and the pointer indirection case of go/types.expr.
use super::binary;
use super::{Actual, Context, Expr, Mode, Token, Ty};

impl<'a> Actual<'a> {
    // All pointer terms must have identical base types, even when the
    // pointers themselves have different defined types.
    pub(super) fn pointer_base(&self, site: &Ty<'_>) -> Result<Ty<'a>, String> {
        let mut base: Option<Ty<'a>> = None;
        for u in self.ty.underlying_types() {
            let Expr::Star { x, .. } = u.x else {
                return Err(format!("cannot indirect {}", self.operand(site)));
            };
            let next = u.at(x);
            if base.as_ref().is_some_and(|prev| prev.key() != next.key()) {
                return Err(format!(
                    "pointers of {} must have identical base types",
                    self.operand(site)
                ));
            }
            base = Some(next);
        }
        Ok(base.expect("underlying types always includes at least one type"))
    }

    pub(super) fn channel_element(&self, site: &Ty<'_>, direction: u8) -> Result<Ty<'a>, String> {
        let action = if direction == crate::go::ast::SEND {
            "send to"
        } else {
            "receive from"
        };
        let generic = self.ty.bound().is_some();
        let channel = self
            .ty
            .common_under(|pair| {
                let Some((t, u)) = pair else {
                    return Err("no specific channel type".into());
                };
                let cause = match u.x {
                    Expr::ChanType { dir, .. } if *dir & direction == 0 => {
                        if direction == crate::go::ast::SEND {
                            "receive-only channel"
                        } else {
                            "send-only channel"
                        }
                    }
                    Expr::ChanType { .. } => return Ok(()),
                    _ => "non-channel",
                };
                let name = if generic { t.text() } else { self.type_name() };
                Err(format!("{cause} {name}"))
            })
            .map_err(|cause| {
                let operand = self.operand(site);
                if generic {
                    format!("cannot {action} {operand}: {cause}")
                } else {
                    format!("cannot {action} {cause} {operand}")
                }
            })?;
        let Expr::ChanType { value, .. } = channel.x else {
            unreachable!("checked channel term")
        };
        Ok(channel.at(value))
    }
}

impl Context<'_> {
    pub(in super::super) fn unary(&mut self, expr: &Expr) -> bool {
        let (op, x, usage) = match expr {
            Expr::Star { x, .. } => (Token::Mul, x, "value or type"),
            Expr::Unary { op, x, .. } => (*op, x, "value"),
            _ => unreachable!("expected unary expression"),
        };
        let arg = match self.standalone_operand(x, usage) {
            Ok(Some(arg)) => arg,
            Ok(None) => return false,
            Err(msg) => {
                self.errors.push(msg);
                return false;
            }
        };
        if arg.ty.invalid_underlying() || arg.ty.invalid_type() {
            return false;
        }
        let site = self.ty(expr);
        let reason = match op {
            Token::And => {
                if arg.mode == Mode::Variable || matches!(x.unparen(), Expr::CompositeLit { .. }) {
                    return true;
                }
                format!("cannot take address of {}", arg.operand(&site))
            }
            Token::Mul | Token::Arrow => {
                let elem = if op == Token::Mul {
                    arg.pointer_base(&site)
                } else {
                    arg.channel_element(&site, crate::go::ast::RECV)
                };
                let Err(reason) = elem else { return true };
                reason
            }
            Token::Tilde => {
                let integer = arg.ty.all_integer();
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
            Token::Not if arg.ty.all_basic(|k| k == "bool") => return true,
            Token::Xor if arg.ty.all_integer() => return true,
            Token::Add | Token::Sub if arg.ty.all_basic(binary::number) => {
                return true;
            }
            _ => format!(
                "operator {} not defined on {}",
                op.as_str(),
                arg.operand(&site)
            ),
        };
        self.error(x.pos(), format!("invalid operation: {reason}"));
        false
    }
}

//! Argument counts and diagnostics from go/types.arguments and typesSummary.
use super::{Actual, Expr, Ty, token};

pub(super) fn check(
    call: &Ty<'_>,
    formals: &[Ty<'_>],
    actual: &[Actual<'_>],
) -> Result<(), (token::Pos, String)> {
    let Expr::Call {
        fun,
        args,
        ellipsis,
        rparen,
        ..
    } = call.x
    else {
        unreachable!("arity check requires a call");
    };
    let variadic = matches!(formals.last().map(|t| t.x), Some(Expr::Ellipsis { .. }));
    let spread = *ellipsis != token::NO_POS;
    let count = actual.len();
    if spread {
        if !variadic {
            return Err((
                *ellipsis,
                format!(
                    "cannot use ... in call to non-variadic {}",
                    call.file.operand_text(fun)
                ),
            ));
        }
        if args.len() == 1 && count > 1 {
            return Err((
                *ellipsis,
                format!(
                    "cannot use ... with {count}-valued {}",
                    call.file.operand_text(&args[0])
                ),
            ));
        }
    }

    // Without a spread, the final variadic parameter accepts zero or more arguments.
    let open = variadic && !spread;
    let required = formals.len() - usize::from(open);
    let (pos, reason) = if count < required {
        (*rparen, "not enough")
    } else if count > required && !open {
        (actual[required].x.pos(), "too many")
    } else {
        return Ok(());
    };

    let mut have = summary(actual);
    if spread && count > 0 {
        have.push_str("...");
    }
    let want = formals
        .iter()
        .map(|t| match t.x {
            Expr::Ellipsis { elt: Some(x), .. } => format!("...{}", t.at(x).text()),
            _ => t.text(),
        })
        .collect::<Vec<_>>()
        .join(", ");
    let name = call.file.operand_text(fun);
    Err((
        pos,
        format!("{reason} arguments in call to {name}\n\thave ({have})\n\twant ({want})"),
    ))
}

pub(super) fn summary(actual: &[Actual<'_>]) -> String {
    actual
        .iter()
        .map(|arg| match arg.untyped {
            Some("int" | "rune" | "float" | "complex") => "number".to_owned(),
            Some(name) => name.to_owned(),
            None => arg.diagnostic_type(),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

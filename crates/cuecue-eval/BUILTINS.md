# Adding a builtin package

Builtins live behind `cuecue_eval::builtin`. A builtin is a plain function:

```rust
pub type BuiltinFn = fn(&mut Call<'_>) -> Result<Val, CallError>;
```

It sees evaluated arguments through `Call`, returns a `Val` (a value) or a `CallError`
(which becomes `_|_`). It must not do I/O: the evaluator is pure. Hosts that need I/O
(`tool/*`) register their own packages the same way, from outside the evaluator.

## 1. Write the functions

```rust
use cuecue_eval::builtin::{Call, CallError, Val};

fn repeat(c: &mut Call<'_>) -> Result<Val, CallError> {
    let s = c.string(0)?;          // typed extraction of argument 0
    let n = c.int(1)?;             // i64; errors name the argument and its type
    if n < 0 {
        return Err(CallError::new("negative count"));
    }
    Ok(Val::string(s.repeat(n as usize)))
}
```

Argument accessors (by index): `string`, `bytes`, `bool`, `int`, `num` (`cuecue_num::Num`),
`list` (`Vec<Val>`), `fields` (`Vec<(String, Val)>`, regular fields in order), `strings`.
The same conversions exist on any `Val` as `as_string`, `as_int`, … (for list elements).
`arg(i)` gives the raw `Val`; `kind_of`, `is_concrete` inspect it.

Results: `Val::{null, bool, int, num, string, bytes, top, kind}`, and
`Call::{make_list, make_struct, unify, disjunction, close}` for composite values.

Errors:
- `CallError::new(msg)` → `error in call to strings.Repeat: msg`
- `CallError::raw(msg)` → `msg` verbatim
- `CallError::incomplete(msg)` → incomplete error (may resolve once arguments get concrete)
- `children`: further errors reported with it, each prefixed the same way (`Call::check_final`
  returns every error it finds this way)

## 2. Register the package

```rust
use cuecue_eval::builtin::{Const, Package, Registry};
use cuecue_eval::Kind;

pub fn strings() -> Package {
    Package::new("strings")
        .func("Repeat", &[Kind::STRING, Kind::INT], Kind::STRING, repeat)
        .validator("MinRunes", &[Kind::STRING, Kind::INT], min_runes)
        .constant("MaxRunes", Const::Int(1 << 20))
        .cue("#Pair: {a: string, b: string}") // optional CUE-defined members
}

let mut reg = Registry::with_core();
reg.register(strings());
let rt = cuecue_eval::Runtime::new(reg);
```

- `func`: arguments are checked as Go checks them: the kind must fit the parameter's
  (`cannot use 1 (type int) as string in argument 1 to strings.ToUpper`), a disjunction must
  be resolved, and a scalar must be concrete (`non-concrete value string`, incomplete). Lists
  and structs are passed as they are; the builtin judges their contents (`check_final` for
  Go's `Validate(Final, Concrete)`, `check_final_partial` for `Validate(Final)`). A parameter of
  kind `TOP` reports `non-concrete argument i`, as Go's `cue.Value` arguments do.
  `.choices(&[...])` restricts the last parameter to some strings (`path`'s `os`).
- `raw_func`: arguments are passed unchecked, possibly non-concrete (`len`, `close`, `and`).
- `validator`: a `bool` function whose first parameter is the validated value.
  `strings.MinRunes(3)` (one argument short) is a constraint; unifying it with `"ab"` calls
  `MinRunes("ab", 3)` and `false` yields `invalid value "ab" (does not satisfy
  strings.MinRunes(3))`. One-parameter validators work without a call (`net.IPv4`).
- `constant`: `Const::{Int, Number(text, is_float), Str, Bool}`.
- Registering the same path twice replaces the earlier package (hosts can override).

## 3. Test it

Unit-test the plain Rust logic beside it. For end-to-end behaviour, evaluate a CUE snippet
through `Runtime` (see `crates/cuecue-eval/tests/eval.rs`) and compare against `cue` v0.18.0.

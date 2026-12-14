//! Typed selector, optional flag and value from Go CUE's field iterator.
use cuecue::SelectorType as T;
use cuecue::{CompileOptions, Context, Error, FieldOption, Path, Selector};

#[test]
fn field_selectors_round_trip_without_parsing_the_label() -> Result<(), Error> {
    let mut ctx = Context::new();
    let pkg = "m.test/data:p";
    let root = ctx.compile_str_with(
        "fields.cue",
        r##"package p
a?: 1
b!: 2
#D?: 3
_hidden!: 4
_#D?: 5
"#D": 6
"_hidden": 7
"0": 8
"##,
        CompileOptions {
            import_path: pkg,
            ..CompileOptions::default()
        },
    )?;
    let fields = ctx
        .fields_with(root, &[FieldOption::All])
        .map_err(|e| ctx.task_error(&e))?;
    let expected = [
        (Selector::Optional("a"), true),
        (Selector::Required("b"), false),
        (Selector::OptionalDefinition("#D"), true),
        (Selector::RequiredHidden("_hidden", pkg), false),
        (Selector::OptionalHidden("_#D", pkg), true),
        (Selector::Field("#D"), false),
        (Selector::Field("_hidden"), false),
        (Selector::Field("0"), false),
    ];
    assert_eq!(fields.len(), expected.len());
    assert_eq!(
        fields[4].field_type(&ctx),
        T::HIDDEN_DEFINITION | T::OPTIONAL
    );
    assert_eq!(fields[5].field_type(&ctx), T::STRING);
    for (field, (selector, optional)) in fields.iter().zip(expected) {
        assert_eq!(field.selector(&ctx), selector);
        assert_eq!(field.is_optional(), optional);
        let path = Path::from_selectors([field.selector(&ctx)]).expect("field selector");
        let v = ctx.lookup_path(root, &path.selectors()).expect("field");
        assert_eq!(ctx.int64(v)?, ctx.int64(field.value())?);
    }
    Ok(())
}

#[test]
fn pattern_and_list_entries_keep_their_selector_kinds() -> Result<(), Error> {
    let mut ctx = Context::new();
    let list = ctx.compile_str("list.cue", "[1,...int]")?;
    let fields = ctx
        .fields_with(list, &[FieldOption::Patterns(true)])
        .map_err(|e| ctx.task_error(&e))?;
    assert_eq!(fields.len(), 2);
    assert_eq!(fields[0].field_type(&ctx), T::INDEX | T::PATTERN);
    assert!(
        matches!(fields[0].selector(&ctx), Selector::Filter(p) if p.is_index && p.expression == ">=1")
    );
    assert_eq!(ctx.incomplete_kind(fields[0].value()), cuecue::Kind::INT);
    assert_eq!(fields[1].selector(&ctx), Selector::Index(0));
    assert_eq!(ctx.int64(fields[1].value())?, 1);
    assert!(fields.iter().all(|field| !field.is_optional()));
    Ok(())
}

#[test]
fn selector_flags_follow_the_label_and_last_constraint() {
    for (selector, label, constraint, text) in [
        (
            Selector::Definition("_#D"),
            T::DEFINITION,
            T::INVALID,
            "DefinitionLabel",
        ),
        (
            Selector::Hidden("_#D", "p").required(),
            T::HIDDEN_DEFINITION,
            T::REQUIRED,
            "HiddenDefinitionLabel|RequiredConstraint",
        ),
        (
            Selector::AnyString,
            T::STRING,
            T::PATTERN,
            "StringLabel|PatternConstraint",
        ),
        (
            Selector::AnyString.required().optional(),
            T::STRING,
            T::OPTIONAL,
            "StringLabel|OptionalConstraint",
        ),
        (
            Selector::Index(u32::MAX),
            T::INVALID,
            T::INVALID,
            "NoLabels",
        ),
    ] {
        let flags = selector.selector_type();
        assert_eq!(flags.label_type(), label);
        assert_eq!(flags.constraint_type(), constraint);
        assert_eq!(flags.to_string(), text);
        assert_eq!(flags.is_hidden(), !selector.package_path().is_empty());
    }
}

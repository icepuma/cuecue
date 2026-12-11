use cuecue_codegen::CueSchema;

struct External;

#[derive(CueSchema)]
struct S {
    a: External,
}

fn main() {}
